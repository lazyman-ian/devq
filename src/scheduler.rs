//! Cross-process scheduling using the existing dev-limit files. Acquire in the
//! order exclusive resources, admission gate, worker slot, memory gate. Optional
//! lane transfers only use nonblocking attempts and never hold two reservations.
mod locks;
mod movement;
mod resources;

use crate::{check_cancel, commands, host, monotonic};
use anyhow::{anyhow, Result};
use locks::{admission_gate, flock, lock_resource, pause, try_lock, ReleaseEvents};
use movement::Probe;
use resources::{admission_sample, budget, forecast, projected_cpu, reserve, Memory, Mode, Ticks};
use serde_json::{json, Value as V};
use std::{fs::File, path::Path, sync::mpsc, thread, time::Duration};

pub use locks::{notify_release, slot_paths};

const RECHECK: f64 = 2.0;

// Rust drops fields in declaration order. Always release the reservation
// before the worker slot, and the worker slot before any exclusive resource.
struct Slot {
    reservation: Option<File>,
    _owner: File,
    number: usize,
    workers: usize,
}

impl Slot {
    fn new(file: File, number: usize, workers: usize) -> Self {
        Self {
            reservation: None,
            _owner: file,
            number,
            workers,
        }
    }
}

pub struct Admission {
    pub slot: usize,
    pub workers: usize,
    pub lane: String,
    pub kind: String,
    _slot: Slot,
    _exclusive: Vec<File>,
}

struct Request<'a> {
    base: &'a Path,
    args: &'a [String],
    count: usize,
    kind: &'a str,
    workers: usize,
    policy: &'a V,
    plan: &'a mut V,
    details: &'a mut V,
    queued: f64,
}

fn elapsed_ms(details: &mut V, field: &str, start: f64) {
    let dt = ((monotonic() - start) * 1000.).round_ties_even() as u64;
    details[field] = json!(details[field].as_u64().unwrap_or(0).saturating_add(dt));
}

// Reserve the existing spare seat early only for a measured, bounded invocation.
// No probes of arbitrary shell bodies or package scripts.
pub fn short_candidate(args: &[String], kind: &str, plan: &V) -> bool {
    let p = &plan["forecast"];
    let cfg = &plan["cfg"];
    if plan.is_null()
        || plan["reason"] == "forced-heavy"
        || p["complete"].as_u64().unwrap_or(0) < cfg["min_samples"].as_u64().unwrap_or(3).max(3)
        || p["complete"] != p["samples"]
        || p["seconds"].as_f64().unwrap_or(f64::INFINITY)
            > cfg["light_seconds"].as_f64().unwrap_or(0.)
        || p["padded_mib"].as_u64().unwrap_or(u64::MAX) > cfg["heavy_mib"].as_u64().unwrap_or(0)
        || p["cpu_cores"].as_f64().unwrap_or(f64::INFINITY) > 3.0
        || commands::shared(args)
    {
        return false;
    }
    let exe = args
        .first()
        .and_then(|s| Path::new(s).file_name())
        .and_then(|s| s.to_str());
    let sub = args.get(1).map(String::as_str);
    matches!(
        (exe, sub),
        (Some("go"), Some("build")) | (Some("swift"), Some("build" | "test"))
    ) || commands::history_runner(args, kind).is_some()
}

pub fn can_borrow(kind: &str, args: &[String], policy: &V) -> bool {
    policy["borrow_idle"] == true
        && policy["max_heavy"].as_u64().is_some_and(|n| n >= 3)
        && matches!(
            kind,
            "single-test" | "small-tests" | "single-check" | "small-checks"
        )
        && !commands::shared(args)
}

#[allow(clippy::too_many_arguments)]
pub fn admit(
    base: &Path,
    args: &[String],
    lane: &str,
    count: usize,
    kind: &str,
    workers: usize,
    exclusive_names: &[String],
    adaptive: &V,
    plan: &mut V,
    details: &mut V,
    queued: f64,
) -> Result<Admission> {
    check_cancel()?;
    let arrival = if lane == "heavy" && !adaptive.is_null() {
        host::cpu_ticks().map(|ticks| (monotonic(), ticks))
    } else {
        None
    };
    let mut held = Vec::new();
    for name in exclusive_names {
        let acquired = lock_resource(base, name, &mut held);
        details["exclusive_ms"] = json!(((monotonic() - queued) * 1000.).round_ties_even() as u64);
        acquired?;
    }
    held.reverse();
    let mut job = Request {
        base,
        args,
        count,
        kind,
        workers,
        policy: adaptive,
        plan,
        details,
        queued,
    };
    let (slot, lane, kind) = if lane == "heavy" && !adaptive.is_null() {
        let probe = if held.is_empty() {
            Probe::new(&job)
        } else {
            None
        };
        let (slot, moved) = heavy_slot(&mut job, probe, arrival, held.is_empty())?;
        if let Some(current) = moved {
            (slot, "light", current)
        } else {
            (slot, "heavy", kind.to_owned())
        }
    } else if !job.plan.is_null() {
        let slot = light_slot(&mut job)?;
        let actual = if job.details["decision"] == "borrowed-heavy" {
            "heavy"
        } else {
            "light"
        };
        (slot, actual, kind.to_owned())
    } else {
        (fixed_slot(&mut job, lane)?, lane, kind.to_owned())
    };
    check_cancel()?;
    Ok(Admission {
        slot: slot.number,
        workers: slot.workers,
        lane: lane.to_owned(),
        kind,
        _slot: slot,
        _exclusive: held,
    })
}

fn fixed_slot(job: &mut Request, lane: &str) -> Result<Slot> {
    let paths = slot_paths(job.base, lane, job.count);
    let mut events = ReleaseEvents::new(&paths);
    loop {
        for (i, path) in paths.iter().enumerate() {
            if let Some(file) = try_lock(path)? {
                return Ok(Slot::new(file, i + 1, job.workers));
            }
        }
        let start = monotonic();
        events.wait(0.5, if lane == "light" { 0.05 } else { 0.2 })?;
        elapsed_ms(job.details, "slot_ms", start);
    }
}

fn borrow_heavy(job: &mut Request, ticks: Option<Ticks>) -> Result<Option<Slot>> {
    let gate = admission_gate(job.base)?;
    if !flock(&gate, false)? {
        return Ok(None);
    }
    let mut free = Vec::new();
    for path in slot_paths(
        job.base,
        "heavy",
        job.policy["max_heavy"].as_u64().unwrap() as usize,
    ) {
        let Some(file) = try_lock(&path)? else {
            return Ok(None);
        };
        free.push(file);
    }
    let Some(cpu) = host::cpu_percent(ticks, host::cpu_ticks()) else {
        return Ok(None);
    };
    let memory = host::memory_level();
    let thermal = host::thermal_level();
    let cores = job.plan["forecast"]["cpu_cores"]
        .as_f64()
        .unwrap_or(0.)
        .max(1.);
    if projected_cpu(cpu, cores) >= job.policy["expand_below"].as_f64().unwrap()
        || thermal != Some("nominal")
        || !matches!(memory, None | Some("normal"))
    {
        return Ok(None);
    }
    let mut info = json!({"cpu_pct":cpu, "thermal":thermal, "initial_lane":"light",
                         "active":0, "decision":"borrowed-heavy"});
    let first = Slot::new(free.remove(0), 1, 1);
    let result = reserve(
        job.base,
        "heavy",
        first,
        job.plan,
        &mut info,
        Memory::live(memory),
        Mode::Borrow,
    )?;
    if result.is_some() {
        job.details
            .as_object_mut()
            .unwrap()
            .append(info.as_object_mut().unwrap());
    }
    Ok(result)
}

fn light_slot(job: &mut Request) -> Result<Slot> {
    let manual = job.plan["reason"] == "manual-helper";
    let bounded = can_borrow(job.kind, job.args, job.policy);
    let mut paths: Vec<_> = slot_paths(job.base, "light", job.count)
        .into_iter()
        .enumerate()
        .collect();
    if manual {
        paths.reverse();
    }
    let mut events: Option<ReleaseEvents> = None;
    let started = monotonic();
    let mut ticks = None;
    let mut check_at = 0.0;
    let mut measured_at = 0.0;
    let mut waiting = false;
    loop {
        let mut memory_blocked = false;
        for (i, path) in &paths {
            let Some(file) = try_lock(path)? else {
                continue;
            };
            if let Some(slot) = reserve(
                job.base,
                "light",
                Slot::new(file, i + 1, 1),
                job.plan,
                job.details,
                Memory::live(host::memory_level()),
                Mode::Normal,
            )? {
                return Ok(slot);
            }
            memory_blocked = true;
            break;
        }
        let Some(watch) = events.as_mut() else {
            let listen: Vec<_> = paths.iter().map(|(_, path)| path.clone()).collect();
            events = Some(ReleaseEvents::cross_lane(
                &listen,
                slot_paths(
                    job.base,
                    "heavy",
                    job.policy["max_heavy"].as_u64().unwrap() as usize,
                ),
            ));
            if bounded {
                ticks = host::cpu_ticks();
                measured_at = monotonic();
                check_at = measured_at + 0.25;
            }
            continue; // re-check after registering, closing the missed-event window
        };
        if memory_blocked {
            if !waiting {
                eprintln!(
                    "devq: waiting ({}), need={} MiB",
                    job.details["memory_decision"].as_str().unwrap(),
                    job.plan["need"]
                );
                waiting = true;
            }
            let since = monotonic();
            watch.wait(RECHECK, RECHECK)?;
            elapsed_ms(job.details, "memory_ms", since);
            continue;
        }
        let now = monotonic();
        if bounded && now >= check_at {
            if (0.25..=2.25).contains(&(now - measured_at)) {
                if let Ok(Some(slot)) = borrow_heavy(job, ticks) {
                    return Ok(slot);
                }
                check_cancel()?;
            }
            ticks = host::cpu_ticks();
            measured_at = monotonic();
            check_at = measured_at + RECHECK;
        }
        let delay = if bounded {
            (check_at - monotonic()).clamp(0., 0.5)
        } else {
            0.5
        };
        let since = monotonic();
        let released = watch.wait(delay, delay.min(0.05))?;
        elapsed_ms(job.details, "slot_ms", since);
        if released && bounded {
            // Revalidate the actual locks after a release. Keep a full CPU
            // interval even when multiple events coalesce or a borrower exits.
            check_at = measured_at + 0.25;
        }
        if released && manual && monotonic() - started < 60.0 {
            pause(0.01)?;
        }
    }
}

// Keep the kernel's blocking flock request in place while probing light slots.
// The waiting thread owns the sole descriptor. A completed transfer closes the
// receiver, so a late gate grant is relinquished immediately by the sender.
enum Gate {
    Admitted(File),
    Moved(Slot, String),
}

fn enter_gate(job: &mut Request, probe: &mut Option<Probe>) -> Result<Gate> {
    let gate = admission_gate(job.base)?;
    if flock(&gate, false)? {
        return Ok(Gate::Admitted(gate));
    }
    eprintln!("devq: waiting behind another heavy request");
    let Some(probe) = probe else {
        flock(&gate, true)?;
        return Ok(Gate::Admitted(gate));
    };
    let (tx, rx) = mpsc::channel();
    // The sender closes its socket after sending the result. poll wakes on
    // close or interrupt, unlike mpsc's timeout which retries interrupted waits.
    let (mut wake, notify) = match std::os::unix::net::UnixStream::pair() {
        Ok((rx, tx)) => (Some(rx), Some(tx)),
        Err(_) => (None, None),
    };
    thread::Builder::new()
        .name("devq-gate".into())
        .spawn(move || {
            let ready = flock(&gate, true).map(|_| gate);
            let _ = tx.send(ready);
            drop(notify);
        })?;
    loop {
        check_cancel()?;
        let wait = if let Some(socket) = &wake {
            use std::os::fd::AsRawFd;
            let mut event = libc::pollfd {
                fd: socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = (probe.delay().min(0.5) * 1000.).ceil() as i32;
            // SAFETY: a single valid socket is borrowed through this call.
            let status = unsafe { libc::poll(&mut event, 1, ms) };
            check_cancel()?;
            if status < 0 || event.revents & libc::POLLNVAL != 0 {
                wake = None;
            }
            Duration::ZERO
        } else {
            Duration::from_secs_f64(probe.delay().min(0.1))
        };
        match rx.recv_timeout(wait) {
            Ok(result) => return result.map(Gate::Admitted),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(anyhow!("admission waiter stopped"))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some((slot, kind)) = probe.attempt(job)? {
                    return Ok(Gate::Moved(slot, kind));
                }
            }
        }
    }
}

fn heavy_slot(
    job: &mut Request,
    mut probe: Option<Probe>,
    arrival: Option<resources::Point>,
    independent: bool,
) -> Result<(Slot, Option<String>)> {
    let policy = job.policy;
    let paths = slot_paths(
        job.base,
        "heavy",
        policy["max_heavy"].as_u64().unwrap() as usize,
    );
    let arrived = monotonic();
    let gate_result = enter_gate(job, &mut probe);
    elapsed_ms(job.details, "gate_ms", arrived);
    let gate = match gate_result? {
        Gate::Admitted(gate) => gate,
        Gate::Moved(slot, kind) => return Ok((slot, Some(kind))),
    };
    let mut events = if job.plan.is_null() {
        ReleaseEvents::new(&paths)
    } else {
        ReleaseEvents::cross_lane(
            &paths,
            slot_paths(
                job.base,
                "light",
                job.plan["slots"]["light"].as_u64().unwrap() as usize,
            ),
        )
    };
    let mut last_sample: Option<f64> = None;
    let mut last_busy: Option<f64> = None;
    let mut low_since: Option<f64> = None;
    let mut previous = arrival.filter(|p| monotonic() - p.0 <= 2.0);
    let mut waiting = String::new();
    loop {
        if let Some(probe) = &mut probe {
            if let Some((slot, kind)) = probe.attempt(job)? {
                return Ok((slot, Some(kind)));
            }
        }
        let sampling = monotonic();
        let (after, mut metrics) = admission_sample(&gate, previous)?;
        elapsed_ms(job.details, "sample_ms", sampling);
        previous = after.map(|ticks| (monotonic(), ticks));
        let now = monotonic();
        if last_sample.is_some_and(|last| now - last > 5.) {
            low_since = None;
        }
        last_sample = Some(now);
        // Count all occupied slots, even if a lower numbered slot just became free.
        let mut free = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            if let Some(file) = try_lock(path)? {
                free.push((i + 1, file));
            }
        }
        let active = paths.len() - free.len();
        let cpu = metrics["cpu_pct"].as_f64();
        let memory = host_memory(&metrics);
        let cool = if active == job.count
            && cpu.is_some_and(|x| x < policy["expand_below"].as_f64().unwrap())
            && memory == Some("normal")
            && metrics["thermal"] == "nominal"
        {
            now - *low_since.get_or_insert(now)
        } else {
            low_since = None;
            0.0
        };
        let recovering = last_busy
            .is_some_and(|last| now - last < policy["stable_seconds"].as_f64().unwrap() / 2.);
        let mut b = budget(
            policy,
            job.count,
            job.workers,
            &metrics,
            active,
            cool,
            recovering,
        );
        if matches!(b.why, "busy" | "pressure") {
            last_busy = Some(now);
        }
        if !job.plan.is_null() {
            b = forecast(policy, &metrics, b, &job.plan["forecast"]);
        }
        // Keep the existing kernel gate and the original maximum. Require two
        // cool readings separated by 250ms and the full idle-borrow guard.
        let short = independent
            && policy["short_spare"] == true
            && active == job.count
            && b.why == "normal"
            && low_since.is_some()
            && short_candidate(job.args, job.kind, job.plan)
            && cpu.is_some_and(|c| {
                projected_cpu(
                    c,
                    job.plan["forecast"]["cpu_cores"]
                        .as_f64()
                        .unwrap_or(0.)
                        .max(1.),
                ) < policy["expand_below"].as_f64().unwrap()
            });
        let early = short && cool >= 0.25;
        if early {
            b.target = paths.len();
            b.cap = 1;
            b.why = "short-spare";
        }
        job.details
            .as_object_mut()
            .unwrap()
            .append(metrics.as_object_mut().unwrap());
        job.details["active"] = json!(active);
        job.details["target"] = json!(b.target);
        job.details["decision"] = json!(b.why);
        let mut why = b.why.to_owned();
        let mut blocked = if active >= job.count && b.target >= job.count {
            "slot_ms"
        } else {
            "pressure_ms"
        };
        if active < b.target && !free.is_empty() {
            let (number, file) = free.remove(0);
            let slot = Slot::new(file, number, b.cap);
            if job.plan.is_null() {
                return Ok((slot, None));
            }
            let result = reserve(
                job.base,
                "heavy",
                slot,
                job.plan,
                job.details,
                Memory::live(memory),
                if early { Mode::Borrow } else { Mode::Normal },
            )?;
            blocked = "memory_ms";
            if job.details["memory_decision"] != "fit" && result.is_some() {
                job.details["decision"] = job.details["memory_decision"].clone();
            }
            if let Some(slot) = result {
                return Ok((slot, None));
            }
            why = job.details["memory_decision"]
                .as_str()
                .unwrap_or("memory-busy")
                .to_owned();
        }
        if why != waiting {
            eprintln!(
                "devq: waiting ({why}), active={active} target={} cpu={}% memory={} thermal={}",
                b.target,
                job.details["cpu_pct"],
                job.details["memory"].as_str().unwrap_or("None"),
                job.details["thermal"].as_str().unwrap_or("None")
            );
            waiting = why;
        }
        drop(free);
        let mut delay = RECHECK;
        if short && !early {
            delay = (0.25 - cool).max(0.001);
        } else if early && blocked == "memory_ms" && job.details["memory_decision"].is_null() {
            // Another claimant held the nonblocking memory gate momentarily.
            delay = 0.05;
        }
        if let Some(p) = &probe {
            delay = delay.min(p.delay());
        }
        let since = monotonic();
        events.wait(delay, delay)?;
        elapsed_ms(job.details, blocked, since);
    }
}

fn host_memory(metrics: &V) -> Option<&'static str> {
    match metrics["memory"].as_str() {
        Some("normal") => Some("normal"),
        Some("warning") => Some("warning"),
        Some("critical") => Some("critical"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_waiter_holds_no_worker_and_releases_every_lock_on_drop() -> Result<()> {
        let root = tempfile::tempdir()?;
        let base = root.path().join("legacy.lock");
        let tree = root.path().join("dev-limit-worktree-local.lock");
        let machine = root.path().join("dev-limit-shared.lock");
        let held = try_lock(&machine)?.unwrap();
        let waiting_base = base.clone();
        let waiter = thread::spawn(move || {
            admit(
                &waiting_base,
                &["build".into()],
                "heavy",
                1,
                "project",
                3,
                &[
                    "dev-limit-worktree-local.lock".into(),
                    "dev-limit-shared.lock".into(),
                ],
                &V::Null,
                &mut V::Null,
                &mut json!({}),
                monotonic(),
            )
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while try_lock(&tree)?.is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "worktree lock never acquired"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert!(try_lock(&base)?.is_some());
        drop(held);
        let admitted = waiter.join().unwrap()?;
        assert_eq!((admitted.slot, admitted.workers), (1, 3));
        for file in [&base, &tree, &machine] {
            assert!(try_lock(file)?.is_none());
        }
        drop(admitted);
        for file in [&base, &tree, &machine] {
            assert!(try_lock(file)?.is_some());
        }
        Ok(())
    }

    #[test]
    fn only_independent_bounded_work_can_borrow() {
        let cfg = json!({"borrow_idle":true,"max_heavy":3});
        let args = ["node".into(), "--test".into(), "unit.test.js".into()];
        assert!(can_borrow("single-test", &args, &cfg));
        assert!(!can_borrow("single-test", &args, &V::Null));
        assert!(!can_borrow("single-test", &["playwright".into()], &cfg));
        assert!(!can_borrow("other", &args, &cfg));
        assert!(!can_borrow(
            "single-test",
            &args,
            &json!({"borrow_idle":true,"max_heavy":2})
        ));
    }
}
