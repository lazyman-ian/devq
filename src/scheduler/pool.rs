//! One CPU and memory budget. The admission lock serializes sampling and
//! publication. The kernel releases each claim when its owner exits.
use super::{
    admission::{Capacity, Decision, Grant, Sample, Usage},
    locks::{acquire, open_lock, read_existing},
    resources::{swap_hold, Point},
    waiters::Reason,
    *,
};
use std::{io, os::unix::fs::FileExt, path::PathBuf};

impl Usage {
    pub fn reserved_cores(&self) -> V {
        cores(self.quarters)
    }

    pub fn room_cores(&self, metrics: &V, policy: &V) -> Option<usize> {
        metrics["cpu_pct"].as_f64()?;
        Some(Sample::new(metrics, false).cpu_room(&admission::Limits::from_policy(policy), self))
    }
}

fn cores(quarters: usize) -> V {
    if quarters.is_multiple_of(4) {
        json!(quarters / 4)
    } else {
        json!(quarters as f64 / 4.)
    }
}

fn scan(paths: &[PathBuf]) -> Result<(Usage, Option<usize>)> {
    scan_slots(paths, |_, _, _, _| {})
}

fn scan_slots(
    paths: &[PathBuf],
    mut visit: impl FnMut(&File, usize, f64, Claim),
) -> Result<(Usage, Option<usize>)> {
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
                visit(&f, i + 1, start, (quarters, ram));
                continue;
            }
        }
        free.get_or_insert(i + 1);
    }
    Ok((used, free))
}

#[cfg(test)]
fn usage(base: &Path, cores: usize) -> Option<Usage> {
    Some(snapshot(base, cores)?.0)
}

// Keep display data off the admission path. The timestamp ties the label to
// this particular claim even when the same slot is reused.
const LABEL_OFFSET: u64 = 128;
const LABEL_BYTES: usize = 192;

fn slot_status(file: &File, slot: usize, start: f64, (quarters, mib): Claim) -> V {
    let mut buf = [0; LABEL_BYTES];
    let label = file
        .read_exact_at(&mut buf, LABEL_OFFSET)
        .ok()
        .and_then(|_| serde_json::from_slice::<(f64, usize, &str)>(&buf).ok())
        .filter(|&(stamp, workers, command)| {
            stamp == start && workers > 0 && crate::commands::summary::valid(command)
        });
    json!({"slot":slot,"command":label.map(|l|l.2),"workers":label.map(|l|l.1),
        "elapsed_ms":((monotonic()-start)*1000.).round() as u64,
        "reserved_cores":cores(quarters),"reserved_mib":mib})
}

pub fn snapshot(base: &Path, cores: usize) -> Option<(Usage, V, Vec<V>)> {
    let gate = match read_existing(&base.with_file_name("dev-limit-admission.lock")) {
        Ok(g) => g,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Some((
                Usage::default(),
                waiters::Queue::default().status(monotonic()),
                vec![],
            ))
        }
        Err(_) => return None,
    };
    if !acquire(&gate, libc::LOCK_SH, false).ok()? {
        return None;
    }
    let mut jobs = Vec::new();
    let (usage, _) = scan_slots(&slot_paths(base, cores), |file, slot, start, claim| {
        jobs.push(slot_status(file, slot, start, claim));
    })
    .ok()?;
    Some((usage, waiters::status(&gate), jobs))
}

enum Attempt {
    Wait(Reason),
    Started(Slot),
}

// The queue stores the capped claim. Keep the original demand in
// diagnostics so an oversized forecast remains visible.
fn record_wait(details: &mut V, entry: &waiters::Entry, required: usize, active: usize) {
    let reason = entry.reason;
    let serialized = json!(reason);
    let label = serialized.as_str().unwrap();
    details["decision"] = json!(if reason == Reason::Slots {
        "cpu-wait"
    } else {
        label
    });
    let deficits = [
        (
            "max_cpu_gap",
            if entry.cpu_unknown {
                0
            } else {
                required.saturating_sub(entry.room) as u64
            },
        ),
        (
            "max_memory_gap_mib",
            entry.memory_room.map_or(0, |m| entry.mib.saturating_sub(m)),
        ),
    ];
    for (key, gap) in deficits {
        if gap > details[key].as_u64().unwrap_or(0) {
            details[key] = json!(gap)
        }
    }
    if reason == Reason::Busy && active == 0 {
        let empty = details["busy_empty_checks"].as_u64().unwrap_or_default();
        details["busy_empty_checks"] = json!(empty + 1);
    }
    // Admission will overwrite the host fields. Retain the last rejected
    // sample for each reason, including unknown headroom as null.
    details["blocked_sample"][label] = json!({
        "cpu_pct":details["cpu_pct"],"thermal":details["thermal"],"active":active,
        "required_cores":required,"room_cores":details["room_cores"],
        "request_mib":entry.mib,"room_mib":entry.memory_room
    });
    let count = details["blocked"][label].as_u64().unwrap_or_default();
    details["blocked"][label] = json!(count + 1);
}

// A failed admission check can retry immediately without waiting for a release.
fn record_blocked_ms(details: &mut V, reason: Reason, dt: u64) {
    if reason == Reason::RecentSwapout {
        let total = details["swap_ms"].as_u64().unwrap_or_default();
        details["swap_ms"] = json!(total.saturating_add(dt));
    }
    if dt > 0 {
        let label = json!(reason);
        let entry = &mut details["blocked_ms"][label.as_str().unwrap()];
        *entry = json!(entry.as_u64().unwrap_or_default().saturating_add(dt));
    }
}

fn attempt(
    job: &mut Request,
    paths: &[PathBuf],
    previous: &mut Option<Point>,
    scopes: locks::Scopes,
) -> Result<Attempt> {
    job.wait.check()?;
    let start = monotonic();
    let gate = admission_gate(job.base)?;
    let gate_result = if flock(&gate, false)? {
        Ok(())
    } else {
        eprintln!(
            "{} behind another admission, waited={}ms",
            crate::output::waiting(),
            job.wait.elapsed_ms()
        );
        locks::wait_lock(&gate, libc::LOCK_EX, job.wait)
    };
    elapsed_ms(job.details, "gate_ms", start);
    gate_result?;
    job.wait.check()?;
    let start = monotonic();
    let sample = admission_sample(&gate, *previous, paths.len(), job.wait);
    elapsed_ms(job.details, "sample_ms", start);
    let (ticks, mut metrics) = sample?;
    *previous = ticks.map(|t| (monotonic(), t));
    job.wait.check()?;
    let (used, free) = scan(paths)?;
    let cfg = &job.plan["cfg"];
    let need = job.budget.need;
    let vm = host::vm_snapshot();
    let available = vm.map(|s| s.0);
    if metrics["memory"].is_null() && vm.is_some() {
        metrics["memory_source"] = json!("vm-swap");
    }
    let room = available.map(|mib| used.room_mib(mib, cfg["reserve_mib"].as_u64().unwrap()));
    let swap = if let Some((_, total)) = vm {
        let mem = open_lock(&job.base.with_file_name("dev-limit-memory.lock"), true)?;
        if !flock(&mem, false)? {
            eprintln!(
                "{} for memory lock, waited={}ms",
                crate::output::waiting(),
                job.wait.elapsed_ms()
            );
            let start = monotonic();
            let result = locks::wait_lock(&mem, libc::LOCK_EX, job.wait);
            elapsed_ms(job.details, "gate_ms", start);
            result?;
        }
        swap_hold(&mem, total, monotonic(), cfg)?
    } else {
        false
    };
    let now = monotonic();
    let mut queue = waiters::Queue::read(&gate, now);
    let pid = std::process::id();
    let sample = Sample::new(&metrics, swap);
    let raw = sample.cpu_room(&job.budget.limits, &used);
    let turn = queue.turn(pid, job.wait.since, now, raw, room, scopes);
    let capacity = Capacity {
        active: used.active,
        free,
        cpu: raw,
        pool_room: job
            .budget
            .limits
            .pool
            .saturating_sub(used.quarters.div_ceil(4)),
        mib: room,
    };
    let cpu_wait_ms = job.details["blocked_ms"]["cpu-wait"]
        .as_u64()
        .unwrap_or_default();
    let Decision { required, outcome } =
        job.budget
            .decide(now - job.wait.since, cpu_wait_ms, &sample, &capacity, &turn);
    let pressure_test = job.plan["pressure_test"] == true;
    if pressure_test {
        job.details["pressure_test"] = json!(true);
    }
    let passes = queue.passes(pid);
    if passes > 0 {
        job.details["backfills"] = json!(passes)
    }
    let details = &mut job.details;
    // Replace per-sample fields, retaining cumulative wait counters.
    details.as_object_mut().unwrap().remove("memory_source");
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
    details["required_cores"] = json!(required);
    details["admission_checks"] =
        json!(details["admission_checks"].as_u64().unwrap_or_default() + 1);
    let cpu_unknown = details["cpu_pct"].is_null();
    details["room_cores"] = json!((!cpu_unknown).then_some(raw));
    details["room_mib"] = json!(room);
    let Grant {
        number,
        workers,
        cores,
        why,
    } = match outcome {
        Ok(grant) => grant,
        Err(reason) => {
            let entry = waiters::Entry {
                pid,
                command: job.plan["command"].as_str().map(str::to_owned),
                passes: 0,
                last_pass: 0.,
                scopes,
                since: job.wait.since,
                seen: now,
                deadline: job.wait.deadline,
                cpu: required.min(job.budget.limits.pool),
                room: raw,
                cpu_unknown,
                mib: need,
                memory_room: room,
                reason,
            };
            record_wait(details, &entry, required, used.active);
            queue.refresh(&gate, entry);
            return Ok(Attempt::Wait(reason));
        }
    };
    details["decision"] = json!(why);
    if let Some(phases) = job.plan["forecast"]["phases"].as_array() {
        details["phase_count"] = json!(phases.len())
    }
    let file = open_lock(&paths[number - 1], true)?;
    locks::wait_lock(&file, libc::LOCK_EX, job.wait)?;
    let claim = cores * 4;
    let start = monotonic();
    publish(&file, (claim, need), start)?;
    // This check commits the grant under the gate. An expired claim is
    // dropped before any other scheduler can observe a live owner.
    job.wait.check()?;
    queue.admitted(&gate, pid, &turn, start);
    if turn.backfill.is_some() {
        details["backfill"] = json!(true)
    }
    details["request_cores"] = json!(cores);
    if why == "short-cpu-trial" {
        details["short_cpu_trial"] = job.plan["short_cpu_trial"].clone();
    }
    Ok(Attempt::Started(Slot {
        owner: file,
        base: job.base.to_owned(),
        start,
        pressure_test,
        phases: job.plan["forecast"]
            .get("phases")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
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
    // Best effort while the slot is exclusively held. No new lock or file.
    pub fn publish_command(&self, argv: &[String]) {
        let label = crate::commands::summary::running(argv);
        let mut buf = [b' '; LABEL_BYTES];
        if serde_json::to_writer(&mut buf[..], &(self.claim.start, self.workers, label)).is_ok() {
            let _ = self.claim.owner.write_all_at(&buf, LABEL_OFFSET);
        }
    }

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

    // Look ahead one normal sample without adding timers or process scans.
    // Only protect the original budget. Live measurements may raise it.
    pub fn protect_phase(&self, elapsed: f64, mut target: Claim) -> Claim {
        if self.claim.pressure_test {
            target.0 = target.0.max(self.claim.original.0)
        }
        let ms = (elapsed * 1000.) as u64;
        for &(start, end, quarters) in &self.claim.phases {
            if ms < end && ms.saturating_add(2000) >= start {
                target.0 = target.0.max(quarters.min(self.claim.original.0));
            }
        }
        target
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

pub(super) fn admit(
    job: &mut Request,
    mut previous: Option<Point>,
    resources: &mut locks::Resources,
) -> Result<(Slot, Vec<locks::Held>)> {
    let paths = slot_paths(job.base, job.budget.limits.cores);
    let mut events: Option<ReleaseEvents> = None;
    let mut registration = waiters::Registration {
        base: job.base,
        waiting: false,
    };
    let mut last = String::new();
    loop {
        let held = resources.take(job.details, &mut registration, job.wait)?;
        let reason = match attempt(job, &paths, &mut previous, resources.scopes())? {
            Attempt::Started(slot) => {
                registration.waiting = false;
                return Ok((slot, held));
            }
            Attempt::Wait(reason) => reason,
        };
        // A pool waiter must not monopolize an idle worktree or device.
        drop(held);
        registration.waiting = true;
        let why = if reason == Reason::Slots {
            "slots"
        } else {
            job.details["decision"].as_str().unwrap()
        };
        if why != last {
            crate::output::pool_wait(why, job.wait.elapsed_ms(), job.details);
            last = why.to_owned();
        }
        let field = match reason {
            Reason::RecentSwapout
            | Reason::MemoryWait
            | Reason::MemoryCritical
            | Reason::MemoryWarning
            | Reason::MemoryUnknown => "memory_ms",
            Reason::Fairness => "fairness_ms",
            Reason::Busy | Reason::CpuWait | Reason::Pressure | Reason::Slots => "pressure_ms",
        };
        let Some(watch) = &mut events else {
            // Arm only on contention, then retry to close the release race.
            events = Some(ReleaseEvents::new(&paths));
            continue;
        };
        let start = monotonic();
        // Retry inside the two-second CPU baseline lifetime. Leave
        // scheduling slack so a timeout doesn't force a cold gate sample.
        let delay = job.wait.bound(RECHECK - 0.25);
        let wake = watch.wait(delay, delay);
        let dt = elapsed_ms(job.details, field, start);
        record_blocked_ms(job.details, reason, dt);
        wake?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_durations_keep_checks_and_swap_separate() {
        let mut details = json!({"blocked":{"busy":3}});
        record_blocked_ms(&mut details, Reason::Busy, 0);
        assert!(details.get("blocked_ms").is_none());
        for (reason, dt) in [
            (Reason::Busy, 2),
            (Reason::CpuWait, 3),
            (Reason::Pressure, 4),
            (Reason::Slots, 5),
            (Reason::MemoryWait, 6),
            (Reason::MemoryWarning, 7),
            (Reason::MemoryCritical, 8),
            (Reason::MemoryUnknown, 9),
            (Reason::RecentSwapout, 10),
            (Reason::Fairness, 11),
            (Reason::Busy, 12),
            (Reason::RecentSwapout, 13),
        ] {
            record_blocked_ms(&mut details, reason, dt);
        }
        assert_eq!(details["blocked"], json!({"busy":3}));
        assert_eq!(details["swap_ms"], 23);
        assert_eq!(
            details["blocked_ms"],
            json!({
                "busy":14, "cpu-wait":3, "pressure":4, "slots":5,
                "memory-wait":6, "memory-warning":7, "memory-critical":8,
                "memory-unknown":9, "recent-swapout":23, "fairness":11
            })
        );
    }

    fn claimed_job(base: &Path, start: f64) -> Result<Admission> {
        let owner = open_lock(&slot_paths(base, 1)[0], true)?;
        flock(&owner, true)?;
        publish(&owner, (12, 4096), start)?;
        Ok(Admission {
            slot: 1,
            workers: 3,
            _exclusive: vec![],
            claim: Slot {
                owner,
                base: base.to_owned(),
                start,
                pressure_test: false,
                phases: vec![(5000, 7000, 24)],
                original: (12, 4096),
                current: (12, 4096),
                number: 1,
                workers: 3,
            },
        })
    }

    #[test]
    fn queue_timeout_retains_the_last_blocked_interval() -> Result<()> {
        let _guard = crate::child::TEST_PROCESS_FDS.read().unwrap();
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("queue");
        let _owner = claimed_job(&base, monotonic())?;
        let policy = json!({"cores":1,"pool_cores":1,"ram_mib":8192,"busy_at":85,"reduce_at":70});
        let plan = json!({
            "need":128,
            "cfg":{"reserve_mib":512,"swap_burst_mib":128,"swap_hold_seconds":10}
        });
        let mut details = json!({});
        let result = crate::scheduler::admit(
            &base,
            1,
            &mut Resources::new(&base, &[]),
            &policy,
            &plan,
            &mut details,
            Wait::new(monotonic(), Some(400)),
        );
        assert!(result.is_err_and(|e| e.is::<QueueTimeout>()));
        // The only core is reserved, regardless of the sampled host load.
        let waits = &details["blocked_ms"];
        let total = waits["busy"].as_u64().unwrap_or_default()
            + waits["cpu-wait"].as_u64().unwrap_or_default();
        assert!(total > 0);
        assert_eq!(details["pressure_ms"], total);
        Ok(())
    }

    #[test]
    fn foreground_exit_records_normalized_usage_before_releasing_the_slot() -> Result<()> {
        let _guard = crate::child::TEST_PROCESS_FDS.write().unwrap();
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("queue");
        let mut job = claimed_job(&base, monotonic())?;
        let mut details = json!({});
        let mut started = None;
        let code = crate::child::run(
            &["/bin/sh".into(), "-c".into(), "exit 23".into()],
            &Default::default(),
            &mut job,
            true,
            &mut started,
            &mut details,
        )?;
        assert_eq!(code, 23);
        assert!(started.is_some());
        assert!(details["peak_mib"].as_u64().unwrap() > 0);
        assert!(details["cpu_seconds_exit"].as_f64().unwrap() >= 0.);
        let paths = slot_paths(&base, 1);
        assert_eq!(scan(&paths)?.0.active, 1);
        drop(job);
        assert_eq!(scan(&paths)?.0.active, 0);
        Ok(())
    }

    #[test]
    fn adjustment_keeps_original_lock_and_skips_a_busy_gate() -> Result<()> {
        let _guard = crate::child::TEST_PROCESS_FDS.read().unwrap();
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("queue");
        let gate = admission_gate(&base)?;
        let paths = slot_paths(&base, 3);
        let start = monotonic() - 10.;
        let mut job = claimed_job(&base, start)?;
        job.publish_command(&["cargo".into(), "test".into()]);
        assert_eq!(job.protect_phase(2., (1, 128)), (1, 128));
        assert_eq!(job.protect_phase(3., (1, 128)), (12, 128));
        assert_eq!(job.protect_phase(6., (20, 128)), (20, 128));
        assert_eq!(job.protect_phase(7., (1, 128)), (1, 128));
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
        let jobs = snapshot(&base, 3).unwrap().2;
        assert_eq!(jobs[0]["command"], "cargo test");
        assert_eq!(jobs[0]["workers"], 3);
        assert_eq!(jobs[0]["reserved_cores"], 0.25);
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
        let jobs = snapshot(&base, 3).unwrap().2;
        assert!(jobs[0]["command"].is_null() && jobs[0]["workers"].is_null());
        assert_eq!(jobs[0]["reserved_mib"], 128);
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
        let _guard = crate::child::TEST_PROCESS_FDS.read().unwrap();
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
