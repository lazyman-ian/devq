use crate::{child, history, host, monotonic, scheduler, wall, Policy};
use anyhow::{ensure, Result};
use serde_json::{json, Value as V};
use std::{
    fs::{File, OpenOptions},
    io::{self, ErrorKind, IsTerminal, Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
    time::Duration,
};

enum State {
    Free,
    Held(File),
    Absent,
}

fn inspect(path: &Path) -> io::Result<(State, Option<File>)> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((State::Absent, None)),
        Err(e) => return Err(e),
    };
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
        Ok((State::Free, Some(file)))
    } else {
        let e = io::Error::last_os_error();
        if e.kind() != ErrorKind::WouldBlock {
            return Err(e);
        }
        Ok((State::Held(file), None))
    }
}

fn held(path: &Path) -> Option<bool> {
    inspect(path).ok().map(|(s, _)| matches!(s, State::Held(_)))
}

fn reserved(base: &Path, limits: [(&str, usize); 2]) -> Option<u64> {
    let gate = inspect(&base.with_file_name("dev-limit-memory.lock")).ok()?;
    // Keep the gate during all read-side reservation probes.
    match gate.0 {
        State::Absent => return Some(0),
        State::Held(_) => return None,
        State::Free => (),
    }
    let mut total = 0u64;
    for (lane, n) in limits {
        for slot in 1..=n {
            let path = base.with_file_name(format!("dev-limit-reserve-{lane}-{slot}"));
            if let State::Held(f) = inspect(&path).ok()?.0 {
                let mut text = String::new();
                f.take(32).read_to_string(&mut text).ok()?;
                total = total.checked_add(text.parse::<u64>().ok()?)?;
            }
        }
    }
    Some(total)
}

fn view(base: &Path, policy: &Policy, report: &V) -> V {
    let snap = host::vm_snapshot();
    let max = policy.adaptive["max_heavy"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or(policy.heavy);
    let mut v = json!({"workers":policy.workers,"available_mib":snap.map(|s|s.0),"swapout_mib_total":snap.map(|s|s.1),
        "memory":host::memory_level(),"thermal":host::thermal_level(),"latest_review":report,
        "admitting":held(&base.with_file_name("dev-limit-admission.lock")),"machine_lock":held(&base.with_file_name("dev-limit-shared.lock"))});
    for (scope, file) in crate::commands::mobile::SCOPES {
        v["mobile_locks"][scope] = json!(held(&base.with_file_name(file)));
    }
    for (lane, n, normal) in [
        ("light", policy.light, policy.light),
        ("heavy", max, policy.heavy),
    ] {
        let mut busy = 0;
        let mut unknown = 0;
        for path in scheduler::slot_paths(base, lane, n) {
            match held(&path) {
                Some(true) => busy += 1,
                None => unknown += 1,
                _ => (),
            }
        }
        v[lane] = json!({"busy":busy,"unknown":unknown,"normal":normal,"maximum":n});
    }
    let claimed = reserved(base, [("light", policy.light), ("heavy", max)]);
    v["reserved_mib"] = json!(claimed);
    if let Some(reserve) = policy.cfg["reserve_mib"].as_u64() {
        v["reserve_mib"] = json!(reserve);
        if let (Some(r), Some((available, _))) = (claimed, snap) {
            v["room_mib"] = json!(available.saturating_sub(reserve).saturating_sub(r));
        }
    }
    v
}
fn text(v: &V) -> String {
    match v {
        V::Null => "?".into(),
        V::String(s) => s.clone(),
        _ => v.to_string(),
    }
}
fn human(v: &V) -> String {
    let count = |lane: &str| {
        let r = &v[lane];
        let extra = if r["maximum"] != r["normal"] {
            format!(" (up to {})", r["maximum"])
        } else {
            String::new()
        };
        let used = if r["unknown"] == 0 {
            text(&r["busy"])
        } else {
            "?".into()
        };
        format!("{lane} {used}/{}{extra}", r["normal"])
    };
    let lock = |key: &str| match v[key].as_bool() {
        Some(true) => "busy",
        Some(false) => "free",
        _ => "unknown",
    };
    let machine = if v["machine_lock"] == false
        && crate::commands::mobile::SCOPES
            .iter()
            .any(|(scope, _)| v["mobile_locks"][scope] == true)
    {
        "shared"
    } else {
        lock("machine_lock")
    };
    let mut buf=format!("devq   {}   {}   workers ≤{}\nLocks  admission {}   machine {}\nHost   thermal {}   memory {}   reserved {} MiB   room {} MiB",
        count("light"),count("heavy"),v["workers"],lock("admitting"),machine,text(&v["thermal"]),text(&v["memory"]),text(&v["reserved_mib"]),text(&v["room_mib"]));
    for (scope, _) in crate::commands::mobile::SCOPES {
        if v["mobile_locks"][scope] == true {
            buf += &format!("\nMobile  {scope} busy");
        }
    }
    if let Some(stamp) = v["timestamp"].as_f64() {
        use chrono::TimeZone;
        let clock = chrono::Local
            .timestamp_opt(stamp as i64, 0)
            .unwrap()
            .format("%H:%M:%S");
        let val = |k: &str, s: &str| {
            if v[k].is_null() {
                "?".to_string()
            } else {
                format!("{}{s}", v[k])
            }
        };
        buf += &format!(
            "\n{clock}   CPU {}   swap out {}",
            val("cpu_pct", "%"),
            val("swapout_mib_s", " MiB/s")
        )
    }
    let report = &v["latest_review"];
    if let Some(last) = report["last_24h"].as_object() {
        let mut lines = vec![];
        for lane in ["light", "heavy"] {
            if let Some(r) = last.get(lane) {
                if let (Some(n @ 1..), Some(wait)) = (r["count"].as_u64(), r["p95_ms"].as_f64()) {
                    lines.push(format!("{lane} {}s (n={n})", wait / 1000.))
                }
            }
        }
        if lines.is_empty() {
            lines.push("no jobs".into())
        }
        buf += &format!(
            "\nReview {}   prior 24h wait P95   {}",
            text(&report["date"]),
            lines.join("   ")
        )
    }
    buf
}
struct Reading {
    time: f64,
    stamp: f64,
    cpu: Option<host::Ticks>,
    swap: Option<u64>,
}
impl Reading {
    fn rates(&self, prev: Option<&Self>) -> (Option<f64>, Option<f64>) {
        if let Some(prev) = prev {
            let dt = self.time - prev.time;
            if dt > 0. && dt <= 5. && (self.stamp - prev.stamp - dt).abs() < 1. {
                let swap = self
                    .swap
                    .zip(prev.swap)
                    .and_then(|(a, b)| a.checked_sub(b))
                    .map(|s| (s as f64 * 100. / dt).round_ties_even() / 100.);
                return (host::cpu_percent(prev.cpu, self.cpu), swap);
            }
        }
        (None, None)
    }
}
pub fn show(base: &Path, policy: &Policy, flags: &[String]) -> Result<i32> {
    let watch = flags.iter().any(|x| x == "--watch");
    let json = flags.iter().any(|x| x == "--json");
    ensure!(
        flags.len() == watch as usize + json as usize,
        "usage: devq status [--watch] [--json]"
    );
    if watch {
        child::install_handlers()?
    }
    let clear = watch
        && !json
        && io::stdout().is_terminal()
        && std::env::var("TERM").as_deref() != Ok("dumb");
    let mut last = None;
    let (mut deadline, mut review) = (0., V::Null);
    let mut stdout = io::stdout().lock();
    while child::received().is_none() {
        let start = monotonic();
        let stamp = wall();
        if last.is_none() || start >= deadline {
            review = history::latest_review(&history::log_paths(base));
            deadline = start + 30.;
        }
        let mut v = view(base, policy, &review);
        if watch {
            let reading = Reading {
                time: start,
                stamp,
                cpu: host::cpu_ticks(),
                swap: v["swapout_mib_total"].as_u64(),
            };
            let (cpu, swap) = reading.rates(last.as_ref());
            v["timestamp"] = json!(stamp);
            v["cpu_pct"] = json!(cpu);
            v["swapout_mib_s"] = json!(swap);
            last = Some(reading);
        }
        if clear {
            write!(stdout, "\x1b[H\x1b[J")?
        }
        writeln!(stdout, "{}", if json { v.to_string() } else { human(&v) })?;
        stdout.flush()?;
        if !watch {
            break;
        }
        // poll, unlike thread::sleep, exits immediately on our interrupt signals.
        let remain = Duration::from_secs_f64((start + 2. - monotonic()).clamp(0., 2.));
        if child::received().is_none() {
            unsafe {
                libc::poll(std::ptr::null_mut(), 0, remain.as_millis() as i32);
            }
        }
    }
    Ok(0)
}

pub fn decision(v: &V, human: bool) -> Result<i32> {
    if !human {
        return crate::emit(v);
    }
    let mut line = format!("{}   {}", text(&v["lane"]), text(&v["kind"]));
    if v["reason"] != v["kind"] {
        line += &format!("   {}", text(&v["reason"]))
    }
    if !v["worker_ceiling"].is_null() {
        line += &format!("   workers ≤{}", v["worker_ceiling"])
    }
    if let Some(names) = v["plugins"].as_array().filter(|names| !names.is_empty()) {
        line += &format!(
            "\nPlugins  {}",
            names.iter().map(text).collect::<Vec<_>>().join(", ")
        );
    }
    if let Some(locks) = v["locks"].as_array().filter(|l| !l.is_empty()) {
        line += &format!(
            "\nLocks  {}",
            locks.iter().map(text).collect::<Vec<_>>().join(" then ")
        );
    }
    if let Some(p) = v.get("prediction") {
        line += &format!(
            "\nMemory {} MiB requested   {} MiB protected\nHistory {} runs",
            v["request_mib"], v["reserve_mib"], p["samples"]
        );
        if p["samples"] != 0 {
            line += &format!(
                "   {} MiB peak   {} cores   {}s",
                p["peak_mib"], p["cpu_cores"], p["seconds"]
            )
        }
        if v["may_borrow"] == true {
            line +=
                "\nCan borrow one idle heavy slot if light slots are full and host load permits."
        }
    }
    writeln!(io::stdout().lock(), "{line}")?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_only_and_busy_reservations() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().join("heavy.lock");
        let limits = [("light", 2), ("heavy", 3)];
        assert_eq!(reserved(&base, limits), Some(0));
        assert_eq!(d.path().read_dir().unwrap().count(), 0);
        let gate = File::create(d.path().join("dev-limit-memory.lock")).unwrap();
        let mut f = File::create(d.path().join("dev-limit-reserve-light-1")).unwrap();
        f.write_all(b"738").unwrap();
        assert_eq!(reserved(&base, limits), Some(0));
        unsafe {
            libc::flock(f.as_raw_fd(), libc::LOCK_EX);
        }
        assert_eq!(reserved(&base, limits), Some(738));
        unsafe {
            libc::flock(gate.as_raw_fd(), libc::LOCK_EX);
        }
        assert_eq!(reserved(&base, limits), None);
    }
    #[test]
    fn watch_requires_fresh_samples() {
        let first = Reading {
            time: 1.,
            stamp: 100.,
            cpu: Some([0; 4]),
            swap: Some(2),
        };
        let mut r = Reading {
            time: 3.,
            stamp: 102.,
            cpu: Some([20, 0, 80, 0]),
            swap: Some(8),
        };
        assert_eq!(r.rates(None), (None, None));
        assert_eq!(r.rates(Some(&first)), (Some(20.), Some(3.)));
        r.stamp += 100.;
        assert_eq!(r.rates(Some(&first)), (None, None));
    }
}
