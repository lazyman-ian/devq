use super::{
    estimate::Estimate,
    plan::{Budget, Plan},
    state::{Entry, Owner, State, Store},
    timing::Timing,
};
use crate::{
    host, monotonic,
    scheduler::{Capacity, Wait},
};
use anyhow::{ensure, Context, Result};
use std::time::Duration;

type Point = (f64, host::Ticks);

struct Sample {
    baseline: Option<Point>,
    window: f64,
    stamp: f64,
    ticks: Option<host::Ticks>,
    workers: u32,
    available: u64,
    capacity: u32,
    ram: u64,
    need: u64,
    metrics: serde_json::Value,
    live: u32,
    swapouts: u64,
    pressure_missing: bool,
    cold: bool,
}

impl Sample {
    fn read(
        b: &Budget,
        automatic: bool,
        estimate: &Estimate,
        wait: Wait,
        previous: Option<Point>,
        older: Option<Point>,
    ) -> Result<Self> {
        let policy = &estimate.policy.adaptive;
        let cores = policy["cores"].as_u64().unwrap();
        let ram = policy["ram_mib"].as_u64().unwrap();
        let (capacity, headroom, need) = (estimate.capacity, estimate.reserve, estimate.need);
        let busy = policy["busy_at"].as_f64().unwrap();
        let reduce = policy["reduce_at"].as_f64().unwrap();
        let ram = ram.saturating_sub(headroom);
        ensure!(
            b.min <= capacity && need <= ram,
            "budget exceeds machine capacity"
        );
        let pause = |seconds: f64| -> Result<()> {
            crate::scheduler::pause(wait.bound(seconds))?;
            wait.check()
        };
        let now = monotonic();
        let window = if cores >= 8 { 0.05 } else { 0.1 };
        // Reuse counters, never a pressure decision. A new endpoint alone is
        // usually too recent for the next short job in a serial pipeline.
        let valid = |(at, _): &Point| (0.0..=2.0).contains(&(now - at));
        let recent = previous.filter(valid);
        let baseline = recent
            .filter(|(at, _)| now - at >= window)
            .or_else(|| older.filter(valid))
            .or(recent)
            .or_else(|| host::cpu_ticks().map(|t| (now, t)));
        if let Some((at, _)) = baseline {
            let remaining = window - (now - at);
            if remaining > 0.
                && !(cfg!(feature = "fixtures") && std::env::var_os("DEVQ_FIXTURE_HOST").is_some())
            {
                pause(remaining)?;
            }
        }
        let (ticks, metrics) = host::sample(baseline.map(|(_, v)| v), || pause(window))?;
        let cpu = metrics["cpu_pct"]
            .as_f64()
            .context("CPU readings unavailable")?;
        let memory = metrics["memory"].as_str();
        let thermal = metrics["thermal"]
            .as_str()
            .context("thermal readings unavailable")?;
        let (free, swapouts) = host::vm_snapshot().context("memory headroom unavailable")?;
        // Without a pressure reading only automatic grants can use the
        // estimate and proportional memory controller for parallel work.
        let capacity = if memory.is_none() && !automatic {
            ensure!(b.min == 1, "missing memory pressure data for parallel work");
            1
        } else {
            capacity
        };
        // The pool already floors cores * busy_at. A fixed minimum that
        // fits that pool must tolerate a fractional core of background CPU.
        let free_cores = (busy - cpu) * cores as f64 / 100.;
        let live = (free_cores.floor() as u32).max(1);
        let workers = if cpu >= busy
            || memory.is_some_and(|v| v != "normal")
            || matches!(thermal, "critical" | "serious")
        {
            0
        } else if b.min == 1 && free.saturating_sub(headroom) < need.saturating_mul(2) {
            1
        } else {
            let room = if !automatic && free_cores.ceil() as u32 >= b.min {
                live.max(b.min)
            } else {
                live
            };
            if cpu >= reduce || thermal == "fair" {
                room.min(2)
            } else {
                room
            }
        };
        Ok(Self {
            baseline,
            window,
            stamp: monotonic(),
            ticks,
            workers: workers.min(estimate.ceiling),
            live,
            cold: estimate.cold,
            capacity,
            need,
            swapouts,
            pressure_missing: memory.is_none(),
            metrics,
            available: free.saturating_sub(headroom),
            ram,
        })
    }
}

#[derive(Debug, PartialEq)]
enum Decision {
    Grant(u32, u32, usize, &'static str),
    Wait(&'static str),
    Resample(&'static str),
}

fn shares_quota(a: &Plan, b: &Plan) -> bool {
    a.quotas.keys().any(|k| b.quotas.contains_key(k))
}

fn competes_for_capacity(earlier: &Entry, plan: &Plan) -> bool {
    // reason() maps headroom to reserved for the same three-bypass limit.
    match earlier.reason() {
        "quota" => shares_quota(&earlier.plan, plan),
        "reserved" => plan.budget.is_some(),
        _ => false,
    }
}

// A new grant releases nothing. Normal completion and owner death release
// the same set of resources. Precedence and live host readings can change
// across unrelated work, so keep broadcasting for those and unknown cases.
fn may_unblock(plan: &Plan, reason: &str, released: Option<&Plan>) -> bool {
    match reason {
        "lock" => released.is_some_and(|p| plan.conflict(p)),
        "quota" => released.is_some_and(|p| shares_quota(plan, p)),
        "reserved" => released.is_some_and(|p| p.budget.is_some()),
        _ => true,
    }
}

fn evaluate(
    s: &State,
    plan: &Plan,
    ticket: u64,
    sample: Option<&Sample>,
    estimate: Option<&Estimate>,
    age_ms: u64,
    cpu_wait_ms: u64,
) -> Decision {
    use Decision::*;
    let occupied = |p: &Plan| s.active.iter().any(|e| e.plan.conflict(p));
    if occupied(plan) {
        return Wait("lock");
    }
    for earlier in s.waiting.iter().take_while(|e| e.id < ticket) {
        // Don't hoard an unrelated directory while an older job lacks a device.
        let blocks_same = s.active.iter().any(|e| {
            earlier.plan.locks.iter().any(|(key, mode)| {
                plan.locks.contains_key(key)
                    && e.plan.locks.contains_key(key)
                    && *mode == super::Access::Exclusive
            })
        });
        let needs_capacity = matches!(earlier.reason(), "quota" | "reserved" | "pressure");
        if (earlier.plan.conflict(plan)
            && ((!needs_capacity && (earlier.bypass >= 3 || !occupied(&earlier.plan)))
                || blocks_same))
            || (earlier.bypass >= 3
                && competes_for_capacity(earlier, plan)
                && !occupied(&earlier.plan))
        {
            return Wait("turn");
        }
    }
    for (pool, count) in &plan.quotas {
        let used: u64 = s
            .active
            .iter()
            .filter_map(|e| e.plan.quotas.get(pool))
            .map(|v| u64::from(*v))
            .sum();
        if used + u64::from(*count) > u64::from(s.pools[pool]) {
            return Wait("quota");
        }
    }
    let Some(b) = &plan.budget else {
        return Grant(0, 0, 0, "lock");
    };
    let Some(sample) = sample else {
        return Wait("sample");
    };
    let mut active = 0;
    let mut reserved = 0u32;
    let mut mib = 0u64;
    let mut cold = 0u64;
    for row in &s.active {
        if let Some(prior) = &row.plan.budget {
            active += 1;
            let current = row.reservation();
            reserved = reserved.saturating_add(current.0);
            mib = mib.saturating_add(current.1);
            if row.cold && current.1 >= prior.mib {
                cold = cold.saturating_add(prior.mib);
            }
        }
    }
    if sample.available < sample.need || sample.workers < b.min {
        return Resample("pressure");
    }
    let n = sample
        .capacity
        .saturating_sub(reserved)
        .min(b.max)
        .min(sample.workers);
    // Several applicants may have sampled the same free bytes concurrently.
    // Subtract all active claims before publishing a new reservation.
    let room = sample.available.saturating_sub(mib);
    // Concurrent unknown starts must each have room to double. A lone
    // launch keeps the usual floor. The controller drops the overlap guard
    // when its measured growth reserve falls below the cold estimate.
    let required = if sample.cold && cold > 0 {
        sample.need.saturating_mul(2).saturating_add(cold)
    } else {
        sample.need
    };
    if room < required || (n < b.min && sample.pressure_missing) {
        return Resample("headroom");
    }
    if n < b.min || sample.ram.saturating_sub(mib) < sample.need {
        return Wait("reserved");
    }
    if plan.automatic {
        let pool = sample.capacity.saturating_sub(reserved);
        let capacity = Capacity {
            active,
            free: Some(1),
            cpu: sample.live.min(pool) as usize,
            pool_room: pool as usize,
            mib: Some(room),
        };
        let competing = s
            .waiting
            .iter()
            .any(|e| e.id != ticket && e.plan.budget.is_some());
        return match estimate.unwrap().admission.foreground(
            age_ms as f64 / 1000.,
            cpu_wait_ms,
            &sample.metrics,
            &capacity,
            competing,
        ) {
            Ok((grant, required)) if grant.workers >= b.min as usize => Grant(
                grant.workers as u32,
                grant.cores as u32,
                required,
                grant.why,
            ),
            Ok(_) => Resample("pressure"),
            Err(reason) => Resample(reason),
        };
    }
    Grant(n, n, n as usize, "fixed")
}

pub(super) struct Permit {
    pub id: u64,
    pub workers: u32,
    pub cores: u32,
    pub mib: u64,
    pub(super) owner: Owner,
}
impl Permit {
    pub fn bind(&self, store: &Store<'_>, child: Owner) -> Result<()> {
        let mut txn = store.begin(None)?;
        let entry = txn
            .state
            .active
            .iter_mut()
            .find(|e| e.id == self.id && e.owner == self.owner)
            .context("missing permit")?;
        ensure!(entry.child.is_none(), "already started");
        entry.child = Some(child);
        txn.publish(false)?;
        store.disarm(self.id);
        Ok(())
    }
    pub fn finish(self, store: &Store<'_>) -> Result<()> {
        let mut txn = store.begin(None)?;
        let Some(n) = txn
            .state
            .active
            .iter()
            .position(|e| e.id == self.id && e.owner == self.owner)
        else {
            return Ok(());
        };
        let released = txn.state.active.swap_remove(n);
        let notify = txn
            .state
            .waiting
            .iter()
            .any(|w| may_unblock(&w.plan, &w.reason, Some(&released.plan)));
        txn.publish(notify)?;
        if released.child.is_none() {
            store.disarm(self.id);
        }
        Ok(())
    }
}

// Never infer child exit from a dead parent. Collect evidence outside the gate
// and apply it only to an unchanged snapshot. A missing binding is ambiguous.
pub(super) fn reap(store: &Store<'_>, snapshot: &State, wait: Option<Wait>) -> Result<()> {
    let stale: Vec<_> = snapshot
        .waiting
        .iter()
        .filter(|e| e.owner.gone())
        .chain(snapshot.active.iter().filter(|e| store.stopped(e)))
        .map(|e| e.id)
        .collect();
    if stale.is_empty() {
        return Ok(());
    }
    let mut txn = store.begin(wait)?;
    if snapshot.revision != txn.state.revision
        || snapshot.generation != txn.state.generation
        || snapshot.profile != txn.state.profile
    {
        return Ok(());
    }
    txn.state.active.retain(|e| !stale.contains(&e.id));
    txn.state.waiting.retain(|e| !stale.contains(&e.id));
    txn.commit()?;
    for id in stale {
        store.disarm(id);
    }
    Ok(())
}

pub(super) fn acquire(
    store: &Store<'_>,
    initial: &State,
    plan: &Plan,
    args: &[String],
    wait: Wait,
    estimate: Option<&Estimate>,
    timing: &mut Timing,
) -> Result<Permit> {
    if let Some(b) = plan.budget.as_ref().filter(|b| plan.automatic && b.min > 1) {
        let estimate = estimate.unwrap();
        ensure!(
            estimate
                .admission
                .fits_idle(b.min as usize, estimate.reserve),
            "minimum workers exceed automatic budget on an idle host"
        );
    }
    let owner = Owner::read(std::process::id()).context("cannot identify foreground owner")?;
    let mut ticket = None;
    let queued_ms = super::display::now_ms().saturating_sub(wait.elapsed_ms());
    let mut previous = initial.ticks;
    let mut older = initial.baseline;
    let result = (|| loop {
        wait.check()?;
        if ticket.is_some() {
            reap(store, &store.read()?, Some(wait))?
        } else {
            reap(store, initial, Some(wait))?
        }
        let started = monotonic();
        let mut sample = plan
            .budget
            .as_ref()
            .map(|b| Sample::read(b, plan.automatic, estimate.unwrap(), wait, previous, older))
            .transpose()?;
        timing.elapsed("sample_ms", started);
        if let Some(reading) = &sample {
            if let Some(ticks) = reading.ticks {
                if previous
                    .is_none_or(|p| reading.stamp < p.0 || reading.stamp - p.0 >= reading.window)
                {
                    older = reading.baseline;
                    previous = Some((reading.stamp, ticks));
                }
            }
        }
        let started = monotonic();
        let mut txn = store.begin(Some(wait))?;
        timing.elapsed("gate_ms", started);
        let s = &mut txn.state;
        ensure!(
            s.generation == initial.generation && s.profile == initial.profile,
            "policy changed while queued"
        );
        wait.check()?;
        if sample
            .as_ref()
            .is_some_and(|m| monotonic() - m.stamp > 0.25)
        {
            continue;
        }
        let id = ticket.unwrap_or(s.revision.checked_add(1).context("ticket exhausted")?);
        let previous_swap = s.swap;
        if let Some(reading) = &mut sample {
            let now = monotonic();
            let window = crate::scheduler::swap_window(
                previous_swap,
                reading.swapouts,
                now,
                estimate.unwrap().policy.cfg["swap_hold_seconds"]
                    .as_f64()
                    .unwrap(),
                estimate.unwrap().policy.cfg["swap_burst_mib"]
                    .as_f64()
                    .unwrap(),
            );
            if window.2 > now {
                reading.workers = 0;
            }
            s.swap = Some(window);
        }
        let decision = evaluate(
            s,
            plan,
            id,
            sample.as_ref(),
            estimate,
            wait.elapsed_ms(),
            timing.cpu_wait(),
        );
        let row = |workers, reason: &str| Entry {
            id,
            owner,
            plan: {
                let mut recorded = plan.clone();
                if let (Some(b), Some(reading)) = (&mut recorded.budget, &sample) {
                    b.mib = reading.need;
                }
                recorded
            },
            child: None,
            handoff: true,
            observed_ms: None,
            cold: sample.as_ref().is_some_and(|r| r.cold),
            cores: 0,
            workers,
            claim: if plan.pressure {
                sample.as_ref().map(|r| (r.capacity, r.need))
            } else {
                None
            },
            bypass: 0,
            reason: reason.into(),
            command: if reason == "running" {
                crate::commands::summary::running(args)
            } else {
                crate::commands::summary::waiting(args)
            },
            since_ms: Some(if reason == "running" {
                super::display::now_ms()
            } else {
                queued_ms
            }),
        };
        match decision {
            Decision::Grant(workers, cores, required, why) => {
                if let Some(reading) = &sample {
                    if previous.is_some_and(|p| {
                        s.ticks.is_none_or(|last| {
                            last.0 > reading.stamp || p.0 - last.0 >= reading.window
                        })
                    }) {
                        s.baseline = older;
                        s.ticks = previous;
                    }
                }
                for earlier in s.waiting.iter_mut().take_while(|e| e.id < id) {
                    // Alternating A and B arrivals must eventually let A+B drain.
                    if competes_for_capacity(earlier, plan)
                        || (earlier.reason() == "lock" && earlier.plan.conflict(plan))
                    {
                        earlier.bypass = earlier.bypass.saturating_add(1);
                    }
                }
                s.waiting.retain(|e| e.id != id);
                timing.row["active"] =
                    serde_json::json!(s.active.iter().filter(|a| a.plan.budget.is_some()).count());
                let mut entry = row(workers, "running");
                entry.cores = cores;
                s.active.push(entry);
                wait.check()?;
                let notify = s
                    .waiting
                    .iter()
                    .any(|w| may_unblock(&w.plan, &w.reason, None));
                txn.publish(notify)?;
                timing.hold(plan);
                timing.row["slot"] = serde_json::json!(id);
                timing.row["workers"] = serde_json::json!(workers);
                timing.row["decision"] = serde_json::json!(why);
                timing.row["required_cores"] = serde_json::json!(required);
                timing.row["request_cores"] = serde_json::json!(cores);
                return Ok(Permit {
                    id,
                    owner,
                    workers,
                    cores,
                    mib: sample.as_ref().map_or(0, |r| r.need),
                });
            }
            Decision::Wait(reason) | Decision::Resample(reason) => {
                let conflict = if reason == "lock" {
                    plan.locks.iter().find(|(key, access)| {
                        s.active.iter().any(|e| {
                            e.plan.locks.get(*key).is_some_and(|mode| {
                                *mode == super::Access::Exclusive
                                    || **access == super::Access::Exclusive
                            })
                        })
                    })
                } else {
                    None
                };
                let previously_registered = ticket.is_some();
                let changed = if let Some(e) = s.waiting.iter_mut().find(|e| e.id == id) {
                    let changed = e.reason != reason;
                    if changed {
                        let was_quota = e.reason() == "quota";
                        e.reason = reason.into();
                        if was_quota != (reason == "quota") {
                            e.bypass = 0;
                        }
                    }
                    changed
                } else {
                    s.waiting.push(row(0, reason));
                    true
                };
                let update = changed || s.swap != previous_swap;
                let expected = s.revision + u64::from(update);
                if update {
                    txn.publish(changed && previously_registered)?;
                } else {
                    drop(txn);
                }
                ticket = Some(id);
                if changed {
                    eprintln!("devq: waiting ({reason}), waited={}ms", wait.elapsed_ms());
                }
                let events = store.watch().ok();
                // Arm before the revision check. A release in the gap forces another decision.
                let observed = store.read()?;
                if observed.revision != expected {
                    continue;
                }
                let seconds = if events.is_none() {
                    Some(0.05)
                } else if matches!(decision, Decision::Resample(_)) {
                    // Leave time to resample before our two-second tick expires.
                    Some(1.75)
                } else {
                    let holders = observed
                        .active
                        .iter()
                        .filter(|e| may_unblock(plan, reason, Some(&e.plan)));
                    let prior = observed
                        .waiting
                        .iter()
                        .filter(|e| reason == "turn" && e.id < id);
                    let owners: Vec<_> = holders
                        .chain(prior)
                        .map(|e| {
                            if e.owner.gone() {
                                e.child.unwrap_or(e.owner)
                            } else {
                                e.owner
                            }
                        })
                        .collect();
                    let armed = !owners.is_empty()
                        && events
                            .as_ref()
                            .is_some_and(|w| w.watch_exits(owners.iter().map(|o| o.pid)).is_ok())
                        && owners.iter().all(|o| Owner::read(o.pid).ok() == Some(*o));
                    if !armed {
                        // A process may have exited before registration, or
                        // the OS may deny observation. Always retry then.
                        Some(0.25)
                    } else if reason != "turn" {
                        // Only release, cancellation or death can free these.
                        // All three are armed. No timer for an unbounded wait.
                        None
                    } else {
                        // An earlier waiter can change reason without exiting.
                        Some(1.75)
                    }
                };
                wait.check()?;
                let before = wait.elapsed_ms();
                let interval = conflict.map(|(k, m)| timing.blocked(k, *m));
                let slept = (|| -> Result<()> {
                    if let Some(event) = events {
                        let delay = seconds
                            .or_else(|| wait.timed().then_some(f64::MAX))
                            .map(|s| Duration::from_secs_f64(wait.bound(s)));
                        if event.wait_for(delay).is_err() {
                            wait.check()?;
                            crate::scheduler::pause(wait.bound(0.05))?;
                        }
                    } else {
                        crate::scheduler::pause(wait.bound(0.05))?;
                    }
                    Ok(())
                })();
                drop(interval);
                timing.delay(
                    reason,
                    conflict.map(|(k, _)| k.as_str()),
                    wait.elapsed_ms().saturating_sub(before),
                );
                slept?;
            }
        }
    })();
    if result.is_err() {
        if let Some(id) = ticket {
            let mut txn = store.begin(None)?;
            txn.state.waiting.retain(|e| e.id != id || e.owner != owner);
            txn.commit()?;
        }
    }
    result
}
