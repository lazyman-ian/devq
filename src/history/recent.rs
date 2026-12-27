//! On-demand status, independent of the daily snapshot. Bound I/O and skip
//! decoding traces. A truncated window is explicitly marked.
use super::{
    logs,
    waits::{Counts, Observation},
};
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

pub fn recent(paths: &[PathBuf], now: f64) -> Value {
    let mut counts = Counts::hourly(now);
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
                counts.limited |= err.kind() != std::io::ErrorKind::NotFound;
                continue;
            }
        };
        let Some(n) = file
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
        else {
            counts.limited = true;
            continue;
        };
        data.clear();
        if file.seek(SeekFrom::Start(n.saturating_sub(TAIL))).is_err()
            || file.take(TAIL).read_to_end(&mut data).is_err()
        {
            counts.limited = true;
            continue;
        }
        let mut covered = n <= TAIL;
        for line in data.split(|b| *b == b'\n').skip(usize::from(n > TAIL)) {
            if line.trim_ascii().is_empty() {
                continue;
            }
            if matches!(counts.observe(logs::parse(line)), Observation::Before) {
                covered = true;
            }
        }
        counts.limited |= !covered;
    }
    counts.finish()
}
