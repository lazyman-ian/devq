//! On-demand status, independent of the daily snapshot. Bound I/O and skip
//! decoding traces. A truncated window is explicitly marked.
use super::review::wait_summary;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

#[derive(Deserialize)]
struct Timing<'a> {
    lane: &'a str,
    queued_at: f64,
    run_ms: Option<u64>,
    wait_ms: u64,
    exclusive_ms: Option<u64>,
    pressure_ms: Option<u64>,
    fairness_ms: Option<u64>,
    quiet_ms: Option<u64>,
    backfill: Option<bool>,
    busy_empty_checks: Option<u64>,
}
pub fn recent(paths: &[PathBuf], now: f64) -> Value {
    let mut waits = Vec::new();
    let (mut lock, mut pressure, mut fair, mut quiet, mut passes, mut busy, mut left) =
        (0u64, 0u64, 0u64, 0, 0, 0, 0);
    let mut limited = false;
    const TAIL: u64 = 256 * 1024;
    let mut data = Vec::new();
    for path in paths {
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(err) => {
                limited |= err.kind() != std::io::ErrorKind::NotFound;
                continue;
            }
        };
        let Some(n) = file
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
        else {
            limited = true;
            continue;
        };
        data.clear();
        if file.seek(SeekFrom::Start(n.saturating_sub(TAIL))).is_err()
            || file.take(TAIL).read_to_end(&mut data).is_err()
        {
            limited = true;
            continue;
        }
        let mut earliest = now;
        for line in data.split(|b| *b == b'\n').skip(usize::from(n > TAIL)) {
            let Ok(r) = serde_json::from_slice::<Timing>(line) else {
                continue;
            };
            if r.lane != "pool" {
                continue;
            }
            let end =
                r.queued_at + (r.wait_ms as f64 + r.run_ms.unwrap_or_default() as f64) / 1000.;
            earliest = earliest.min(end);
            if !(now - 3600. ..=now + 1.).contains(&end) {
                continue;
            }
            if r.run_ms.is_none() {
                left += 1;
                continue;
            }
            waits.push(json!(r.wait_ms));
            lock = lock.saturating_add(r.exclusive_ms.unwrap_or_default());
            pressure = pressure.saturating_add(r.pressure_ms.unwrap_or_default());
            fair = fair.saturating_add(r.fairness_ms.unwrap_or_default());
            quiet += i32::from(r.quiet_ms.unwrap_or_default() >= 30000);
            passes += i32::from(r.backfill == Some(true));
            busy += i32::from(r.busy_empty_checks.unwrap_or_default() > 0);
        }
        limited |= n > TAIL && earliest > now - 3600.;
    }
    let max = waits.iter().filter_map(Value::as_u64).max();
    json!({"started":wait_summary(waits),"max_ms":max,"unstarted":left,"quiet_jobs":quiet,
      "pressure_ms":pressure,"lock_ms":lock,"fairness_ms":fair,"backfills":passes,
      "busy_empty_jobs":busy,"limited":limited,"as_of":now})
}
