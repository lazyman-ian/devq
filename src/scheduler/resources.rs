use crate::{check_cancel, host, monotonic};
use anyhow::Result;
use serde_json::Value as V;
use std::{fs::File, io, os::unix::fs::FileExt};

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

fn store(gate: &File, points: &[Point]) {
    // A read-only gate still coordinates admission. The cache is optional.
    if let Ok(mut bytes) = serde_json::to_vec(&points[points.len().saturating_sub(8)..]) {
        bytes.resize(1024, b' ');
        let _ = gate.write_all_at(&bytes, 0);
    }
}

// Leave a fresh tick baseline for the next command in a serial pipeline.
// No timer or background sampler. Never hold up an exiting job for the gate.
pub(super) fn cache_exit(gate: &File) {
    let now = monotonic();
    let mut points = baselines(gate, now);
    if points.last().is_some_and(|p| now - p.0 < 0.1) {
        return;
    }
    if let Some(ticks) = host::cpu_ticks() {
        points.push((now, ticks));
        store(gate, &points);
    }
}

fn interval(cores: usize) -> f64 {
    // Keep a longer interval on small hosts with fewer ticks per sample.
    if cores >= 8 {
        0.05
    } else {
        0.1
    }
}

// Called only while owning the admission gate. Reuse recent tick counters,
// never another job's CPU, thermal, or memory decision.
pub(super) fn admission_sample(
    gate: &File,
    previous: Option<Point>,
    cores: usize,
) -> Result<(Option<Ticks>, V)> {
    let now = monotonic();
    let mut points = baselines(gate, now);
    let window = interval(cores);
    let baseline = points
        .iter()
        .rev()
        .find(|(stamp, _)| now - stamp >= window)
        .copied()
        .or_else(|| previous.filter(|p| (window..=2.0).contains(&(now - p.0))))
        .or_else(|| points.first().copied())
        .or_else(|| previous.filter(|p| (0.0..=2.0).contains(&(now - p.0))))
        .or_else(|| host::cpu_ticks().map(|t| (now, t)));
    // Reuse raw ticks and wait only for the remaining sample interval.
    if let Some((stamp, ticks)) = baseline {
        if points.is_empty() {
            points.push((stamp, ticks));
        }
        let remaining = stamp + window - monotonic();
        if remaining > 0.0
            && !(cfg!(feature = "fixtures") && std::env::var_os("DEVQ_FIXTURE_HOST").is_some())
        {
            super::pause(remaining)?;
        }
    }
    let (after, metrics) = host::sample(baseline.map(|p| p.1));
    check_cancel()?;
    if let Some(ticks) = after {
        let stamp = monotonic();
        if points.last().is_none_or(|p| stamp - p.0 >= window) {
            points.push((stamp, ticks));
            store(gate, &points);
        }
    }
    Ok((after, metrics))
}

pub(super) fn swap_hold(gate: &File, total: u64, now: f64, cfg: &V) -> io::Result<bool> {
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

pub(super) fn memory_budget(
    room: Option<u64>,
    ram: u64,
    pool: usize,
    level: Option<&str>,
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
    let Some(room) = room.filter(|_| ram > 0) else {
        return (usize::from(!active), "memory-unknown");
    };
    if room < need {
        (0, "memory-wait")
    } else if level == Some("warning")
        || room < need.saturating_mul(2)
        || level.is_none() && room < ram / 8
    {
        (1, "memory-tight")
    } else {
        // The RSS estimate is for the entire job. Scale parallelism by the
        // share of physical RAM still free after reserves, not RSS per worker.
        let slots = (room / ram.div_ceil(pool as u64)).max(1) as usize;
        if slots < cap {
            (slots, "memory-share")
        } else {
            (cap, "fit")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn cfg() -> V {
        json!({"swap_hold_seconds":10, "swap_burst_mib":128})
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
    fn fresh_exit_counters_expire_without_a_sampler() -> Result<()> {
        let gate = tempfile::tempfile()?;
        assert_eq!(interval(4), 0.1);
        assert_eq!(interval(18), 0.05);
        cache_exit(&gate);
        let now = monotonic();
        let points = baselines(&gate, now);
        assert_eq!(points.len(), 1);
        cache_exit(&gate);
        assert_eq!(baselines(&gate, monotonic()), points);
        assert!(baselines(&gate, now + 2.1).is_empty());
        Ok(())
    }

    #[test]
    fn memory_and_pressure_limit_new_work() {
        let budget = |level, room, active| memory_budget(room, 8192, 8, level, active, 1024, 8);
        assert_eq!(budget(Some("critical"), Some(8192), false).0, 0);
        assert_eq!(budget(Some("warning"), Some(8192), true).0, 0);
        assert_eq!(budget(Some("warning"), Some(8192), false).0, 1);
        assert_eq!(
            memory_budget(Some(3072), 32768, 32, None, true, 1024, 12),
            (1, "memory-tight")
        );
        assert_eq!(budget(None, None, false).0, 1);
        assert_eq!(budget(None, None, true).0, 0);
        assert_eq!(budget(None, Some(1023), true).0, 0);
        assert_eq!(budget(None, Some(1024), true).0, 1);
        assert_eq!(budget(None, Some(3072), true), (3, "memory-share"));
        assert_eq!(budget(None, Some(8192), true), (8, "fit"));
        assert_eq!(memory_budget(Some(8192), 0, 8, None, false, 1024, 8).0, 1);
    }
}
