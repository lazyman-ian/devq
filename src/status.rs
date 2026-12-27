use crate::{child, history, host, monotonic, scheduler, wall, Policy};
use anyhow::{ensure, Result};
use serde_json::{json, Value as V};
use std::{
    fs::OpenOptions,
    io::{self, ErrorKind, IsTerminal, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
    time::Duration,
};

fn held(path: &Path) -> Option<bool> {
    conflicts(path, libc::LOCK_SH)
}
fn conflicts(path: &Path, mode: i32) -> Option<bool> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
    };
    if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } == 0 {
        Some(false)
    } else {
        (io::Error::last_os_error().kind() == ErrorKind::WouldBlock).then_some(true)
    }
}

fn view(base: &Path, policy: &Policy, report: &V) -> V {
    let snap = host::vm_snapshot();
    let mut v = json!({"workers":policy.workers,"available_mib":snap.map(|s|s.0),"swapout_mib_total":snap.map(|s|s.1),
        "memory":host::memory_level(),"thermal":host::thermal_level(),"latest_review":report,
        "admitting":held(&base.with_file_name("dev-limit-admission.lock")),"machine_lock":held(&base.with_file_name("dev-limit-shared.lock"))});
    if v["machine_lock"] == false {
        v["machine_shared"] = json!(conflicts(
            &base.with_file_name(crate::commands::MACHINE),
            libc::LOCK_EX
        ));
    }
    if v["memory"].is_null() && snap.is_some() {
        v["memory_source"] = json!("vm-swap");
    }
    for (scope, file) in crate::commands::mobile::SCOPES {
        v["mobile_locks"][scope] = json!(held(&base.with_file_name(file)));
    }

    let cores = policy.adaptive["cores"].as_u64().unwrap() as usize;
    let usage = scheduler::pool::usage(base, cores);
    v["pool"] = json!({"busy":usage.as_ref().map(|u|u.active),"cores":cores,"ram_mib":policy.adaptive["ram_mib"],
            "reserved_cores":usage.as_ref().map(|u|u.reserved_cores())});
    let claimed = usage.map(|u| u.mib);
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
    let lock = |key: &str| match v[key].as_bool() {
        Some(true) => "busy",
        Some(false) => "free",
        _ => "unknown",
    };
    let machine = if v["machine_lock"] == false
        && (v["machine_shared"] == true
            || crate::commands::mobile::SCOPES
                .iter()
                .any(|(scope, _)| v["mobile_locks"][scope] == true))
    {
        "shared"
    } else {
        lock("machine_lock")
    };
    let pool = &v["pool"];
    let queue = format!(
        "pool {} active   CPU {} of {} cores reserved   RAM {} MiB",
        text(&pool["busy"]),
        text(&pool["reserved_cores"]),
        pool["cores"],
        pool["ram_mib"]
    );
    let memory = v["memory"]
        .as_str()
        .or_else(|| v["memory_source"].as_str())
        .unwrap_or("?");
    let mut buf=format!("devq   {queue}   workers ≤{}\nLocks  admission {}   machine {}\nHost   thermal {}   memory {}   reserved {} MiB   room {} MiB",
        v["workers"],lock("admitting"),machine,text(&v["thermal"]),memory,text(&v["reserved_mib"]),text(&v["room_mib"]));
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
    let last = &report["last_24h"]["pool"];
    if let (Some(n), Some(wait)) = (last["count"].as_u64(), last["p95_ms"].as_f64()) {
        buf += &format!(
            "\nReview {}   prior 24h wait P95   pool {}s (n={n})",
            text(&report["date"]),
            wait / 1000.
        );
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
    if let Some(cores) = v.get("cores") {
        line += &format!("\nHost   {cores} cores   {} MiB RAM", v["ram_mib"]);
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
    }
    writeln!(io::stdout().lock(), "{line}")?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pooled_status_does_not_mix_prior_lane_percentiles() {
        let d = tempfile::tempdir().unwrap();
        let p = Policy::parse(json!({})).unwrap();
        let machine = d.path().join("dev-limit-shared.lock");
        std::os::unix::fs::symlink("missing", &machine).unwrap();
        let mut state = view(
            &d.path().join("queue"),
            &p,
            &json!({"last_24h":{"light":{"count":5,"p95_ms":200}}}),
        );
        assert_eq!(state["machine_lock"], V::Null);
        assert_eq!(state["pool"]["busy"], 0);
        assert_eq!(state["reserved_mib"], 0);
        assert!(!human(&state).contains("light"));
        state["memory"] = V::Null;
        state["memory_source"] = json!("vm-swap");
        assert!(human(&state).contains("memory vm-swap"));
        state["latest_review"]["last_24h"] = json!({"pool":{"count":2,"p95_ms":300}});
        assert!(human(&state).contains("pool 0.3s (n=2)"));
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
