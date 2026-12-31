//! Each job first acquires its resource locks. A short admission lock
//! serializes the host sample and claim. No capacity is held while waiting.
mod admission;
pub(crate) use admission::{Capacity, Forecast, Limits, Plan as AdmissionPlan};
pub(crate) mod contention;
pub(crate) mod controller;
mod locks;
pub mod pool;
mod resources;
mod waiters;

use crate::{check_cancel, host, monotonic};
use anyhow::Result;
pub(crate) use locks::pause;
#[cfg(test)]
pub(crate) use locks::try_lock;
use locks::{admission_gate, flock, slot_paths, ReleaseEvents};
pub use locks::{notify_release, Resources};
use resources::admission_sample;
pub(crate) use resources::{swap_window, SwapWindow};
use serde_json::{json, Value as V};
use std::{fs::File, path::Path};

const RECHECK: f64 = 2.0;
pub(crate) const SHORT_CPU_WAIT_MS: u64 = 10_000;

// Quarter cores and additional memory headroom in MiB. Workers stay integral.
pub type Claim = (usize, u64);

struct Slot {
    owner: File,
    base: std::path::PathBuf,
    start: f64,
    pressure_test: bool,
    phases: Vec<(u64, u64, usize)>,
    original: Claim,
    current: Claim,
    number: usize,
    workers: usize,
}
pub struct Admission {
    pub slot: usize,
    pub workers: usize,
    claim: Slot,
    _exclusive: Vec<locks::Held>,
}
struct Request<'a> {
    wait: Wait,
    base: &'a Path,
    budget: admission::Plan,
    plan: &'a V,
    details: &'a mut V,
}

/// The deadline only applies until the slot is granted. Every queue phase
/// uses this same monotonic clock, including retries after a notification.
#[derive(Clone, Copy)]
pub struct Wait {
    since: f64,
    deadline: Option<f64>,
}

#[derive(Debug)]
pub struct QueueTimeout;

impl std::fmt::Display for QueueTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("queue timeout")
    }
}

impl Wait {
    pub(crate) fn timed(self) -> bool {
        self.deadline.is_some()
    }

    pub fn new(since: f64, limit_ms: Option<u64>) -> Self {
        Self {
            since,
            deadline: limit_ms.map(|ms| since + ms as f64 / 1000.),
        }
    }

    pub fn elapsed_ms(self) -> u64 {
        ((monotonic() - self.since) * 1000.).round_ties_even() as u64
    }

    pub(crate) fn check(self) -> Result<()> {
        check_cancel()?;
        if self.deadline.is_some_and(|end| monotonic() >= end) {
            return Err(anyhow::Error::msg(QueueTimeout));
        }
        Ok(())
    }

    pub(crate) fn bound(self, seconds: f64) -> f64 {
        self.deadline
            .map_or(seconds, |end| (end - monotonic()).clamp(0., seconds))
    }
}

fn elapsed_ms(details: &mut V, field: &str, start: f64) -> u64 {
    let dt = ((monotonic() - start) * 1000.).round_ties_even() as u64;
    details[field] = json!(details[field].as_u64().unwrap_or(0).saturating_add(dt));
    dt
}

pub fn admit(
    base: &Path,
    workers: usize,
    resources: &mut Resources,
    policy: &V,
    plan: &V,
    details: &mut V,
    wait: Wait,
) -> Result<Admission> {
    wait.check()?;
    let arrival = host::cpu_ticks().map(|ticks| (monotonic(), ticks));
    let exclusive_names = resources.names;
    if !exclusive_names.is_empty() {
        details["exclusive_ms"] = json!(0);
        details["lock_scopes"] = json!(exclusive_names
            .iter()
            .map(|s| crate::commands::lock_scope(s))
            .collect::<Vec<_>>());
    }
    let mut job = Request {
        wait,
        base,
        budget: admission::Plan {
            limits: admission::Limits::from_policy(policy),
            forecast: Forecast::from_plan(plan, policy),
            need: plan["need"].as_u64().unwrap(),
            workers,
        },
        plan,
        details,
    };
    let (slot, held) = pool::admit(&mut job, arrival, resources)?;
    check_cancel()?;
    Ok(Admission {
        slot: slot.number,
        workers: slot.workers,
        claim: slot,
        _exclusive: held,
    })
}
