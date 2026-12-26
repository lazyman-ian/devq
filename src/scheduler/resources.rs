use super::{
    locks::{flock, open_lock, read_existing},
    Slot,
};
use crate::{check_cancel, host, monotonic};
use anyhow::{ensure, Result};
use serde_json::{json, Value as V};
use std::{fs::File, io, os::unix::fs::FileExt, path::Path};

pub(super) type Ticks = [u32; 4];
pub(super) type Point = (f64, Ticks);

fn baselines(gate: &File, now: f64) -> Vec<Point> {
    let mut buf = [0; 1024];
    let mut points: Vec<Point> = gate
        .read_at(&mut buf, 0)
        .ok()
        .and_then(|n| serde_json::from_slice(&buf[..n]).ok())
        .unwrap_or_default();
    points.retain(|(stamp, _)| (0.0..=2.0).contains(&(now - stamp)));
    points
}

// Called only while owning the admission gate. Reuse recent tick counters,
// never another job's CPU, thermal, or memory decision.
pub(super) fn admission_sample(gate: &File, previous: Option<Point>) -> Result<(Option<Ticks>, V)> {
    let now = monotonic();
    let mut points = baselines(gate, now);
    let baseline = points
        .iter()
        .rev()
        .find(|(stamp, _)| now - stamp >= 0.25)
        .copied()
        .or_else(|| previous.filter(|p| (0.25..=3.0).contains(&(now - p.0))))
        .or_else(|| points.first().copied())
        .or_else(|| previous.filter(|p| (0.0..=2.0).contains(&(now - p.0))))
        .or_else(|| host::cpu_ticks().map(|t| (now, t)));
    // Keep the original timestamp. A caller joining a 200ms-old window
    // only needs the missing 50ms. Never trust stale pressure or CPU%.
    if let Some((stamp, ticks)) = baseline {
        if points.is_empty() {
            points.push((stamp, ticks));
        }
        let remaining = stamp + 0.25 - monotonic();
        if remaining > 0.0 && !cfg!(feature = "fixtures") {
            super::pause(remaining)?;
        }
    }
    let (after, metrics) = host::sample(baseline.map(|p| p.1));
    check_cancel()?;
    if let Some(ticks) = after {
        let stamp = monotonic();
        if points.last().is_none_or(|p| stamp - p.0 >= 0.1) {
            points.push((stamp, ticks));
        }
        // A read-only gate still coordinates admission. Skip the optional cache.
        if let Ok(mut bytes) = serde_json::to_vec(&points[points.len().saturating_sub(8)..]) {
            bytes.resize(1024, b' ');
            let _ = gate.write_all_at(&bytes, 0);
        }
    }
    Ok((after, metrics))
}

pub(super) fn projected_cpu(cpu: f64, cores: f64) -> f64 {
    // SAFETY: sysconf reads a single integer with no pointer arguments.
    let cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1);
    cpu + 100.0 * cores / cpus as f64
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Budget {
    pub target: usize,
    pub cap: usize,
    pub why: &'static str,
}

pub(super) fn budget(
    policy: &V,
    normal: usize,
    workers: usize,
    metrics: &V,
    active: usize,
    cool_for: f64,
    recovering: bool,
) -> Budget {
    let cpu = metrics["cpu_pct"].as_f64();
    let mem = metrics["memory"].as_str();
    let heat = metrics["thermal"].as_str();
    let (target, cap, why) = if matches!(mem, Some("warning" | "critical"))
        || matches!(heat, Some("serious" | "critical"))
    {
        (1, 1, "pressure")
    } else if cpu.is_some_and(|x| x >= policy["busy_at"].as_f64().unwrap()) {
        (1, 1, "busy")
    } else if recovering {
        (1, workers.min(2), "cooldown")
    } else if heat == Some("fair")
        || cpu.is_some_and(|x| x >= policy["reduce_at"].as_f64().unwrap())
    {
        (normal, workers.min(2), "warm")
    } else if cpu.is_none() || mem.is_none() || heat.is_none() {
        (normal, workers, "partial")
    } else if active == normal
        && cpu.is_some_and(|x| x < policy["expand_below"].as_f64().unwrap())
        && cool_for >= policy["stable_seconds"].as_f64().unwrap()
    {
        (
            policy["max_heavy"].as_u64().unwrap() as usize,
            workers.min(2),
            "spare",
        )
    } else {
        (normal, workers, "normal")
    };
    Budget { target, cap, why }
}

pub(super) fn forecast(policy: &V, metrics: &V, mut current: Budget, prediction: &V) -> Budget {
    if matches!(current.why, "pressure" | "busy" | "cooldown") {
        return current;
    }
    if let (Some(cpu), Some(cores)) = (
        metrics["cpu_pct"].as_f64(),
        prediction["cpu_cores"].as_f64(),
    ) {
        if cores > 0.0 {
            let projected = projected_cpu(cpu, cores);
            if projected >= policy["busy_at"].as_f64().unwrap() {
                return Budget {
                    target: 1,
                    cap: 1,
                    why: "predicted-cpu",
                };
            }
            if projected >= policy["reduce_at"].as_f64().unwrap() {
                current.target = current
                    .target
                    .min(policy["max_heavy"].as_u64().unwrap() as usize - 1);
                current.cap = current.cap.min(2);
                current.why = "predicted-warm";
            }
        }
    }
    current
}

fn swap_hold(gate: &File, total: u64, now: f64, cfg: &V) -> io::Result<bool> {
    let seconds = cfg["swap_hold_seconds"].as_f64().unwrap();
    let total = total as f64;
    let (mut since, mut baseline, mut until) = (now, total, 0.0);
    let mut buf = [0; 128];
    let n = gate.read_at(&mut buf, 0)?;
    if let Ok(text) = std::str::from_utf8(&buf[..n]) {
        let nums = text
            .split_whitespace()
            .map(str::parse::<f64>)
            .collect::<Result<Vec<_>, _>>();
        if let Ok(nums) = nums {
            if let [time, prev, end] = nums.as_slice() {
                if (0.0..=30.0).contains(&(now - time)) && (0.0..=total).contains(prev) {
                    since = *time;
                    baseline = *prev;
                }
                if *end > now && end - now <= seconds {
                    until = *end;
                }
            }
        }
    }
    if total - baseline >= cfg["swap_burst_mib"].as_f64().unwrap() {
        until = now + seconds;
        since = now;
        baseline = total;
    } else if now - since >= 10.0 {
        since = now;
        baseline = total;
    }
    let line = format!("{since} {baseline} {until}");
    gate.write_all_at(format!("{line:<128}").as_bytes(), 0)?;
    Ok(until > now)
}

fn memory_budget(
    protected: u64,
    level: Option<&str>,
    available: Option<u64>,
    reserved: u64,
    active: bool,
    need: u64,
    cap: usize,
) -> (usize, &'static str) {
    if level == Some("critical") {
        return (0, "memory-critical");
    }
    if level == Some("warning") && active {
        return (0, "memory-warning");
    }
    let Some(available) = available else {
        return (usize::from(!active), "memory-unknown");
    };
    let room = available.saturating_sub(protected).saturating_sub(reserved);
    if room < need {
        (0, "memory-wait")
    } else if level == Some("warning") || room < need.saturating_mul(2) {
        (1, "memory-tight")
    } else {
        (cap, "fit")
    }
}

fn reserved_memory(base: &Path, plan: &V) -> Result<(u64, bool)> {
    let mut reserved = 0u64;
    let mut active = false;
    for lane in ["heavy", "light"] {
        for i in 1..=plan["slots"][lane].as_u64().unwrap() {
            let path = base.with_file_name(format!("dev-limit-reserve-{lane}-{i}"));
            let file = match read_existing(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if !flock(&file, false)? {
                active = true;
                let mut buf = [0; 32];
                let n = file.read_at(&mut buf, 0)?;
                let value = std::str::from_utf8(&buf[..n])
                    .ok()
                    .filter(|raw| raw.as_bytes().iter().all(u8::is_ascii_digit))
                    .and_then(|raw| raw.parse::<u64>().ok())
                    .unwrap_or_else(|| plan["cfg"][format!("cold_{lane}_mib")].as_u64().unwrap());
                reserved = reserved.saturating_add(value);
            }
        }
    }
    Ok((reserved, active))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Normal,
    Borrow,
    Move,
}

// Keep the pressure reading used by the CPU budget but re-read available RAM
// and cumulative swapouts only inside the cross-lane critical section.
#[derive(Clone, Copy)]
pub(super) struct Memory {
    pub level: Option<&'static str>,
    pub snapshot: fn() -> Option<(u64, u64)>,
}

impl Memory {
    pub(super) fn live(level: Option<&'static str>) -> Self {
        Self {
            level,
            snapshot: host::vm_snapshot,
        }
    }
}

// Always acquire the slot first. The memory lock protects the scan and claim
// across both lanes, while the reservation lock lasts for the entire job.
// A speculative lane change must not wait while holding unrelated capacity.
pub(super) fn reserve(
    base: &Path,
    lane: &str,
    mut slot: Slot,
    plan: &V,
    details: &mut V,
    memory: Memory,
    mode: Mode,
) -> Result<Option<Slot>> {
    let gate = open_lock(&base.with_file_name("dev-limit-memory.lock"), true)?;
    if !flock(&gate, mode == Mode::Normal)? {
        return Ok(None);
    }
    let (reserved, active) = reserved_memory(base, plan)?;
    let cfg = &plan["cfg"];
    let mut need = plan["need"].as_u64().unwrap();
    let mut protected = cfg["reserve_mib"].as_u64().unwrap();
    if mode == Mode::Borrow {
        let cold = cfg["cold_heavy_mib"].as_u64().unwrap();
        need = need.max(cold);
        protected = protected.saturating_add(cold);
    }
    let level = memory.level;
    let vm = (memory.snapshot)();
    let available = vm.map(|(avail, _)| avail);
    let hold = match vm {
        Some((_, total)) => swap_hold(&gate, total, monotonic(), cfg)?,
        None => false,
    };
    let (workers, decision) = if hold {
        (0, "recent-swapout")
    } else {
        memory_budget(
            protected,
            level,
            available,
            reserved,
            active,
            need,
            slot.workers,
        )
    };
    details["available_mib"] = json!(available);
    details["reserved_mib"] = json!(reserved);
    details["memory_decision"] = json!(decision);
    details["memory"] = json!(level);
    if workers == 0 || (mode == Mode::Borrow && decision != "fit") {
        return Ok(None);
    }
    let path = base.with_file_name(format!("dev-limit-reserve-{lane}-{}", slot.number));
    let file = open_lock(&path, true)?;
    ensure!(flock(&file, false)?, "reservation unexpectedly in use");
    file.set_len(0)?;
    file.write_all_at(need.to_string().as_bytes(), 0)?;
    slot.reservation = Some(file);
    slot.workers = workers;
    details["request_mib"] = json!(need);
    Ok(Some(slot))
}

#[cfg(test)]
mod tests {
    use super::super::locks::try_lock;
    use super::*;

    fn cfg() -> V {
        json!({"swap_hold_seconds":10, "swap_burst_mib":128, "reserve_mib":8192,
               "cold_light_mib":768, "cold_heavy_mib":4096})
    }

    #[test]
    fn compatible_gate_data_expiry_and_swap_burst() -> Result<()> {
        let gate = tempfile::tempfile()?;
        gate.write_all_at(b"[[1.2,[1,2,3,4]],[3.1,[4,3,2,1]],[5,[0,0,0,0]]]  ", 0)?;
        assert_eq!(baselines(&gate, 4.0), vec![(3.1, [4, 3, 2, 1])]);
        gate.write_all_at(
            b"99.0 26000.0 0.0                                                          ",
            0,
        )?;
        assert!(swap_hold(&gate, 26130, 101., &cfg())?);
        assert!(swap_hold(&gate, 26130, 110., &cfg())?);
        assert!(!swap_hold(&gate, 26130, 111., &cfg())?);
        assert!(!swap_hold(&gate, 27000, 200., &cfg())?);
        Ok(())
    }

    #[test]
    fn pressure_precedes_spare_capacity_and_predictions() {
        let policy = json!({"max_heavy":3,"expand_below":55,"reduce_at":70,"busy_at":85,"stable_seconds":12});
        let metrics = json!({"cpu_pct":42,"thermal":"nominal","memory":"normal"});
        let b = budget(&policy, 2, 3, &metrics, 2, 12.0, false);
        assert_eq!(
            b,
            Budget {
                target: 3,
                cap: 2,
                why: "spare"
            }
        );
        assert_eq!(
            forecast(&policy, &metrics, b, &json!({"cpu_cores":4096})).why,
            "predicted-cpu"
        );
        let mut p = metrics.clone();
        p["memory"] = json!("warning");
        assert_eq!(budget(&policy, 2, 3, &p, 2, 15.0, false).why, "pressure");
        assert_eq!(
            budget(&policy, 2, 3, &metrics, 2, 15.0, true).why,
            "cooldown"
        );
        p["memory"] = V::Null;
        assert_eq!(budget(&policy, 2, 3, &p, 2, 15.0, false).why, "partial");
    }

    #[test]
    fn reservation_prevents_cross_lane_overcommit_and_drops_with_slot() -> Result<()> {
        let root = tempfile::tempdir()?;
        let base = root.path().join("legacy");
        let plan = json!({"cfg":cfg(), "slots":{"heavy":3,"light":2}, "need":4096});
        let mut info = json!({});
        let heavy = Slot::new(try_lock(&base)?.unwrap(), 1, 3);
        let memory = Memory {
            level: Some("normal"),
            snapshot: || Some((12500, 0)),
        };
        let heavy = reserve(
            &base,
            "heavy",
            heavy,
            &plan,
            &mut info,
            memory,
            Mode::Normal,
        )?
        .unwrap();
        assert_eq!(heavy.workers, 1);
        let light = || {
            Slot::new(
                try_lock(&base.with_file_name("light")).unwrap().unwrap(),
                1,
                1,
            )
        };
        let mut other = plan.clone();
        other["need"] = json!(768);
        assert!(reserve(
            &base,
            "light",
            light(),
            &other,
            &mut info,
            memory,
            Mode::Move,
        )?
        .is_none());
        assert_eq!(info["reserved_mib"], 4096);
        drop(heavy);
        assert!(reserve(
            &base,
            "light",
            light(),
            &other,
            &mut info,
            memory,
            Mode::Move,
        )?
        .is_some());
        assert_eq!(info["reserved_mib"], 0);
        Ok(())
    }

    #[test]
    fn backfill_never_waits_on_memory_gate_and_preserves_headroom() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("legacy");
        let plan = json!({"cfg":cfg(),"slots":{"heavy":3,"light":2},"need":128});
        let mut info = json!({});
        let gate = try_lock(&base.with_file_name("dev-limit-memory.lock"))?.unwrap();
        let offer = |info: &mut V, sensor: fn() -> Option<(u64, u64)>| {
            let slot = Slot::new(try_lock(&base)?.unwrap(), 1, 1);
            reserve(
                &base,
                "heavy",
                slot,
                &plan,
                info,
                Memory {
                    level: Some("normal"),
                    snapshot: sensor,
                },
                Mode::Borrow,
            )
        };
        assert!(offer(&mut info, || Some((32000, 0)))?.is_none());
        drop(gate);
        assert!(offer(&mut info, || Some((18000, 0)))?.is_none());
        assert!(offer(&mut info, || Some((32000, 0)))?.is_some());
        assert_eq!(info["request_mib"], 4096);
        Ok(())
    }
}
