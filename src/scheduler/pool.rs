//! One CPU and memory budget. The admission lock serializes sampling and
//! publication. The kernel releases each claim when its owner exits.
use super::{
    locks::{acquire, open_lock, read_existing},
    resources::{memory_budget, swap_hold, Point},
    *,
};
use std::{io, os::unix::fs::FileExt, path::PathBuf};

#[derive(Default, Debug, PartialEq)]
pub struct Usage {
    pub active: usize,
    pub quarters: usize,
    pub mib: u64,
    starting: usize,
}

impl Usage {
    pub fn reserved_cores(&self) -> V {
        if self.quarters.is_multiple_of(4) {
            json!(self.quarters / 4)
        } else {
            json!(self.quarters as f64 / 4.)
        }
    }
}

fn scan(paths: &[PathBuf]) -> Result<(Usage, Option<usize>)> {
    let mut used = Usage::default();
    let mut free = None;
    for (i, path) in paths.iter().enumerate() {
        let file = match read_existing(path) {
            Ok(f) => Some(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(f) = file {
            if !acquire(&f, libc::LOCK_SH, false)? {
                let mut bytes = [0; 128];
                let n = f.read_at(&mut bytes, 0)?;
                let (cpu, ram, start): (usize, u64, f64) =
                    serde_json::from_slice(&bytes[..n.min(64)])?;
                // A previous owner's extension may remain after a whole-core
                // writer reuses the slot. Trust it only for this generation.
                let quarters = serde_json::from_slice::<(f64, usize)>(&bytes[64..n.max(64)])
                    .ok()
                    .filter(|&(stamp, q)| stamp == start && q > 0 && q.div_ceil(4) == cpu)
                    .map_or_else(|| cpu.saturating_mul(4), |(_, q)| q);
                // A burst may share the same 2-second CPU sample. Reserve
                // new starts until an entire baseline can reflect them.
                if monotonic() - start < RECHECK {
                    used.starting = used.starting.saturating_add(cpu);
                }
                used.active += 1;
                used.quarters = used.quarters.saturating_add(quarters);
                used.mib = used.mib.saturating_add(ram);
                continue;
            }
        }
        free.get_or_insert(i + 1);
    }
    Ok((used, free))
}

pub fn usage(base: &Path, cores: usize) -> Option<Usage> {
    let gate = match read_existing(&base.with_file_name("dev-limit-admission.lock")) {
        Ok(g) => g,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(Usage::default()),
        Err(_) => return None,
    };
    if !acquire(&gate, libc::LOCK_SH, false).ok()? {
        return None;
    }
    Some(scan(&slot_paths(base, cores)).ok()?.0)
}

// Count running reservations against the machine ceiling and live CPU
// against the headroom for the next job. Host CPU already includes our jobs.
fn cpu_budget(
    policy: &V,
    metrics: &V,
    used: &Usage,
    workers: usize,
    forecast: &V,
) -> (usize, usize, &'static str) {
    let cores = policy["cores"].as_u64().unwrap() as usize;
    let busy = policy["busy_at"].as_f64().unwrap();
    let cpu = metrics["cpu_pct"].as_f64();
    let heat = metrics["thermal"].as_str();
    if heat == Some("critical") || cpu.is_some_and(|x| x >= busy) {
        return (0, 0, "busy");
    }
    let limit = policy["pool_cores"].as_u64().unwrap() as usize;
    let live = ((busy - cpu.unwrap_or(0.)) * cores as f64 / 100.).floor() as usize;
    let room = limit.saturating_sub(used.quarters.div_ceil(4)).min(
        live.saturating_sub(used.starting)
            .max(usize::from(used.active == 0)),
    );
    let demand = (forecast["cpu_cores"]
        .as_f64()
        .unwrap_or(0.)
        .max(forecast["demand_cores"].as_f64().unwrap_or_default())
        .ceil() as usize)
        .max(1);
    if room == 0 || demand > room && used.active > 0 {
        return (0, 0, "cpu-wait");
    }
    let (cap, why) = if heat == Some("serious") || heat.is_none() || cpu.is_none() {
        (usize::from(used.active == 0), "pressure")
    } else if demand > room {
        (1, "predicted-cpu")
    } else if heat == Some("fair")
        || cpu.is_some_and(|x| x >= policy["reduce_at"].as_f64().unwrap())
    {
        (2, "warm")
    } else {
        (workers, "balanced")
    };
    (workers.min(cap).min(room), demand.min(limit), why)
}

fn attempt(
    job: &mut Request,
    paths: &[PathBuf],
    previous: &mut Option<Point>,
) -> Result<Option<Slot>> {
    let start = monotonic();
    let gate = admission_gate(job.base)?;
    if !flock(&gate, false)? {
        eprintln!("devq: waiting behind another admission");
        flock(&gate, true)?;
    }
    elapsed_ms(job.details, "gate_ms", start);
    let start = monotonic();
    let (ticks, mut metrics) = admission_sample(&gate, *previous, paths.len())?;
    *previous = ticks.map(|t| (monotonic(), t));
    elapsed_ms(job.details, "sample_ms", start);
    let (used, free) = scan(paths)?;
    let (cap, demand, why) = cpu_budget(
        job.policy,
        &metrics,
        &used,
        job.workers,
        &job.plan["forecast"],
    );
    let cfg = &job.plan["cfg"];
    let need = job.plan["need"].as_u64().unwrap();
    let vm = host::vm_snapshot();
    let available = vm.map(|s| s.0);
    if metrics["memory"].is_null() && vm.is_some() {
        metrics["memory_source"] = json!("vm-swap");
    }
    let room = available.map(|mib| {
        mib.saturating_sub(cfg["reserve_mib"].as_u64().unwrap())
            .saturating_sub(used.mib)
    });
    let swap = if let Some((_, total)) = vm {
        let mem = open_lock(&job.base.with_file_name("dev-limit-memory.lock"), true)?;
        flock(&mem, true)?;
        swap_hold(&mem, total, monotonic(), cfg)?
    } else {
        false
    };
    let (workers, reason) = if swap {
        (0, "recent-swapout")
    } else {
        memory_budget(
            room,
            job.policy["ram_mib"].as_u64().unwrap(),
            job.policy["pool_cores"].as_u64().unwrap() as usize,
            metrics["memory"].as_str(),
            used.active > 0,
            need,
            cap,
        )
    };
    let details = &mut job.details;
    details
        .as_object_mut()
        .unwrap()
        .append(metrics.as_object_mut().unwrap());
    details["active"] = json!(used.active);
    details["reserved_cores"] = used.reserved_cores();
    details["reserved_mib"] = json!(used.mib);
    details["available_mib"] = json!(available);
    details["request_mib"] = json!(need);
    if let Some(rate) = job.plan["forecast"].get("demand_cores") {
        details["demand_cores"] = rate.clone();
    }
    details["decision"] = json!(if cap == 0 || reason == "fit" {
        why
    } else {
        reason
    });
    if cap == 0 || workers == 0 {
        return Ok(None);
    }
    // Fractional claims can exhaust physical slots before the CPU budget.
    let Some(number) = free else {
        details["decision"] = json!("cpu-wait");
        return Ok(None);
    };
    let file = open_lock(&paths[number - 1], true)?;
    flock(&file, true)?;
    let claim = demand.max(workers) * 4;
    let start = monotonic();
    publish(&file, (claim, need), start)?;
    details["request_cores"] = json!(claim / 4);
    Ok(Some(Slot {
        owner: file,
        base: job.base.to_owned(),
        start,
        original: (claim, need),
        current: (claim, need),
        number,
        workers,
    }))
}

// The first 64 bytes are a complete whole-core claim. Older queued
// readers round up safely. The optional second record refines that claim
// for new readers without a new lock, file or permission.
fn publish(file: &File, (quarters, mib): Claim, start: f64) -> io::Result<()> {
    let mut bytes = [b' '; 128];
    serde_json::to_writer(&mut bytes[..63], &(quarters.div_ceil(4), mib, start))?;
    bytes[63] = b'\n';
    if !quarters.is_multiple_of(4) {
        serde_json::to_writer(&mut bytes[64..], &(start, quarters))?;
    }
    file.write_all_at(&bytes, 0)
}

impl Admission {
    pub fn cache_exit(&self) {
        if monotonic() - self.claim.start < 1. {
            return;
        }
        if let Ok(gate) = admission_gate(&self.claim.base) {
            if flock(&gate, false).unwrap_or(false) {
                resources::cache_exit(&gate);
            }
        }
    }

    pub fn current(&self) -> Claim {
        self.claim.current
    }

    pub fn original(&self) -> Claim {
        self.claim.original
    }

    pub fn update(&mut self, target: Claim) -> Result<()> {
        let slot = &mut self.claim;
        if slot.current == target {
            return Ok(());
        }
        // A running child never waits for admission. Retry a busy gate on
        // the next sample. Its resource locks and worker count stay intact.
        let gate = admission_gate(&slot.base)?;
        if flock(&gate, false)? {
            publish(&slot.owner, target, slot.start)?;
            let previous = slot.current;
            slot.current = target;
            drop(gate);
            // A full CPU or sizable memory return may admit another job.
            // Ignore increases and small fluctuations to avoid wake storms.
            if previous.0.saturating_sub(target.0) >= 4
                || previous.1.saturating_sub(target.1) >= 512
            {
                notify_release(&slot.base, slot.number);
            }
        }
        Ok(())
    }
}

pub(super) fn admit(job: &mut Request, mut previous: Option<Point>) -> Result<Slot> {
    let paths = slot_paths(job.base, job.policy["cores"].as_u64().unwrap() as usize);
    let mut events: Option<ReleaseEvents> = None;
    let mut last = String::new();
    loop {
        if let Some(slot) = attempt(job, &paths, &mut previous)? {
            return Ok(slot);
        }
        let why = job.details["decision"].as_str().unwrap();
        if why != last {
            eprintln!(
                "devq: waiting ({why}), active={} reserved={} cores / {} MiB",
                job.details["active"], job.details["reserved_cores"], job.details["reserved_mib"]
            );
            last = why.to_owned();
        }
        let field = match why {
            "recent-swapout" | "memory-wait" | "memory-critical" | "memory-warning"
            | "memory-unknown" => "memory_ms",
            _ => "pressure_ms",
        };
        let Some(watch) = &mut events else {
            // Arm only on contention, then retry to close the release race.
            events = Some(ReleaseEvents::new(&paths));
            continue;
        };
        let start = monotonic();
        // Retry inside the two-second CPU baseline lifetime. Leave
        // scheduling slack so a timeout doesn't force a cold gate sample.
        watch.wait(RECHECK - 0.25, RECHECK - 0.25)?;
        elapsed_ms(job.details, field, start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_track_load_forecast_and_unobserved_starts() {
        let p = json!({"cores":16,"pool_cores":13,"busy_at":85,"reduce_at":70});
        let mut metrics = json!({"cpu_pct":10,"thermal":"nominal","memory":"normal"});
        let empty = Usage::default();
        let mut used = Usage {
            active: 2,
            quarters: 32,
            starting: 8,
            mib: 0,
        };
        let calc = |m: &V, u: &Usage, d: f64| cpu_budget(&p, m, u, 6, &json!({"cpu_cores":d}));
        assert_eq!(calc(&metrics, &empty, 0.), (6, 1, "balanced"));
        let retry = json!({"demand_cores":3.95});
        assert_eq!(
            cpu_budget(&p, &metrics, &used, 1, &retry),
            (1, 4, "balanced")
        );
        used.starting += 1;
        assert_eq!(
            cpu_budget(&p, &metrics, &used, 1, &retry),
            (0, 0, "cpu-wait")
        );
        used.starting -= 1;
        assert_eq!(calc(&metrics, &used, 1.1), (4, 2, "balanced"));
        assert_eq!(calc(&metrics, &used, 4.1), (0, 0, "cpu-wait"));
        used.starting = 0;
        assert_eq!(calc(&metrics, &used, 4.1), (5, 5, "balanced"));
        assert_eq!(calc(&metrics, &empty, 40.), (1, 13, "predicted-cpu"));
        metrics["cpu_pct"] = json!(70);
        assert_eq!(calc(&metrics, &empty, 1.), (2, 1, "warm"));
        metrics["cpu_pct"] = json!(84);
        assert_eq!(calc(&metrics, &empty, 1.).0, 1);
        assert_eq!(calc(&metrics, &used, 1.).0, 0);
        metrics["cpu_pct"] = json!(85);
        assert_eq!(calc(&metrics, &empty, 0.), (0, 0, "busy"));
        metrics["cpu_pct"] = V::Null;
        assert_eq!(calc(&metrics, &empty, 0.), (1, 1, "pressure"));
        assert_eq!(calc(&metrics, &used, 0.).0, 0);
        metrics["cpu_pct"] = json!(5);
        for (heat, cap) in [("fair", 2), ("serious", 1), ("critical", 0)] {
            metrics["thermal"] = json!(heat);
            assert_eq!(calc(&metrics, &empty, 0.).0, cap);
        }
    }

    #[test]
    fn adjustment_keeps_original_lock_and_skips_a_busy_gate() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("queue");
        let gate = admission_gate(&base)?;
        let paths = slot_paths(&base, 3);
        let owner = open_lock(&paths[0], true)?;
        flock(&owner, true)?;
        let start = monotonic() - 10.;
        publish(&owner, (12, 4096), start)?;
        let mut job = Admission {
            slot: 1,
            workers: 3,
            _exclusive: vec![],
            claim: Slot {
                owner,
                base: base.clone(),
                start,
                original: (12, 4096),
                current: (12, 4096),
                number: 1,
                workers: 3,
            },
        };
        flock(&gate, true)?;
        job.update((1, 128))?;
        assert_eq!(scan(&paths)?.0.quarters, 12);
        drop(gate);
        let mut events = ReleaseEvents::new(&paths);
        job.update((1, 128))?;
        assert!(events.wait(0.2, 0.2)?);
        job.update((1, 128))?;
        assert_eq!(job.original(), (12, 4096));
        assert_eq!(usage(&base, 3).unwrap().mib, 128);
        assert_eq!(usage(&base, 3).unwrap().reserved_cores(), json!(0.25));
        let mut old = [0; 64];
        job.claim.owner.read_exact_at(&mut old, 0)?;
        assert_eq!(
            serde_json::from_slice::<(usize, u64, f64)>(&old)?,
            (1, 128, start)
        );
        // An older process overwrites only the original record.
        let mut reused = [b' '; 64];
        serde_json::to_writer(&mut reused[..], &(1, 128, start + 1.))?;
        job.claim.owner.write_all_at(&reused, 0)?;
        assert_eq!(usage(&base, 3).unwrap().reserved_cores(), json!(1));
        assert_eq!(scan(&paths)?.1, Some(2));
        job.update((16, 1024))?;
        assert_eq!(usage(&base, 3).unwrap().quarters, 16);
        assert_eq!(job.workers, 3);
        drop(job);
        assert_eq!(usage(&base, 3).unwrap().active, 0);
        Ok(())
    }

    #[test]
    fn claims_require_live_owners_and_complete_data() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("queue");
        let paths = slot_paths(&base, 3);
        assert_eq!(usage(&base, 3), Some(Usage::default()));
        let gate = admission_gate(&base)?;
        assert!(flock(&gate, false)?);
        assert_eq!(usage(&base, 3), None);
        drop(gate);
        let slot = open_lock(&paths[1], true)?;
        flock(&slot, true)?;
        assert!(scan(&paths).is_err());
        slot.write_all_at(&serde_json::to_vec(&(3, 512, monotonic()))?, 0)?;
        assert_eq!(
            usage(&base, 3),
            Some(Usage {
                active: 1,
                quarters: 12,
                mib: 512,
                starting: 3
            })
        );
        assert_eq!(scan(&paths)?.1, Some(1));
        slot.set_len(0)?;
        slot.write_all_at(&serde_json::to_vec(&(3, 512, monotonic() - 5.))?, 0)?;
        assert_eq!(scan(&paths)?.0.starting, 0);
        drop(slot);
        assert_eq!(usage(&base, 3), Some(Usage::default()));
        std::os::unix::fs::symlink(&base, &paths[0])?;
        assert!(scan(&paths).is_err());
        let bad = dir.path().join("bad");
        std::fs::create_dir(&bad)?;
        std::os::unix::fs::symlink(&base, bad.join("dev-limit-admission.lock"))?;
        assert_eq!(usage(&bad.join("queue"), 3), None);
        Ok(())
    }
}
