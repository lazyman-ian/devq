use crate::{
    host::{self, Ticks},
    monotonic,
};
use anyhow::Result;
use serde_json::Value as V;
use std::{fs::File, io, os::unix::fs::FileExt};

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
    wait: super::Wait,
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
            super::pause(wait.bound(remaining))?;
            wait.check()?;
        }
    }
    wait.check()?;
    let (after, metrics) = host::sample(baseline.map(|p| p.1), || {
        super::pause(wait.bound(0.25))?;
        wait.check()
    })?;
    wait.check()?;
    if let Some(ticks) = after {
        let stamp = monotonic();
        if points.last().is_none_or(|p| stamp - p.0 >= window) {
            points.push((stamp, ticks));
            store(gate, &points);
        }
    }
    Ok((after, metrics))
}

pub(crate) type SwapWindow = (f64, f64, f64);

pub(crate) fn swap_window(
    previous: Option<SwapWindow>,
    total: u64,
    now: f64,
    seconds: f64,
    burst: f64,
) -> SwapWindow {
    let total = total as f64;
    let (mut since, mut baseline, mut until) = (now, total, 0.0);
    if let Some((time, prev, end)) = previous {
        if (0.0..=30.0).contains(&(now - time)) && (0.0..=total).contains(&prev) {
            since = time;
            baseline = prev;
        }
        if end > now && end - now <= seconds {
            until = end;
        }
    }
    if total - baseline >= burst {
        until = now + seconds;
        since = now;
        baseline = total;
    } else if now - since >= 10.0 {
        since = now;
        baseline = total;
    }
    (since, baseline, until)
}

pub(super) fn swap_hold(gate: &File, total: u64, now: f64, cfg: &V) -> io::Result<bool> {
    let mut buf = [0; 128];
    let n = gate.read_at(&mut buf, 0)?;
    let previous = std::str::from_utf8(&buf[..n]).ok().and_then(|text| {
        let mut fields = text.split_whitespace();
        let point = (
            fields.next()?.parse().ok()?,
            fields.next()?.parse().ok()?,
            fields.next()?.parse().ok()?,
        );
        fields.next().is_none().then_some(point)
    });
    let (since, baseline, until) = swap_window(
        previous,
        total,
        now,
        cfg["swap_hold_seconds"].as_f64().unwrap(),
        cfg["swap_burst_mib"].as_f64().unwrap(),
    );
    let line = format!("{since} {baseline} {until}");
    gate.write_all_at(format!("{line:<128}").as_bytes(), 0)?;
    Ok(until > now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn expired_admission_cannot_use_an_already_warm_cpu_sample() -> Result<()> {
        let gate = tempfile::tempfile()?;
        let now = monotonic();
        let wait = super::super::Wait::new(now - 1., Some(100));
        let result = admission_sample(&gate, Some((now - 0.2, [0; 4])), 8, wait);
        assert!(result.is_err_and(|e| e.is::<super::super::QueueTimeout>()));
        Ok(())
    }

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
}
