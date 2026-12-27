//! Each job first acquires its resource locks. A short admission lock
//! serializes the host sample and claim. No capacity is held while waiting.
mod admission;
pub(crate) use admission::Forecast;
pub(crate) mod controller;
mod locks;
pub mod pool;
mod resources;
mod waiters;

use crate::{check_cancel, host, monotonic};
use anyhow::Result;
pub use locks::notify_release;
use locks::{admission_gate, flock, pause, slot_paths, ReleaseEvents};
use resources::admission_sample;
use serde_json::{json, Value as V};
use std::{fs::File, path::Path};

const RECHECK: f64 = 2.0;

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
    _exclusive: Vec<File>,
}
struct Request<'a> {
    since: f64,
    base: &'a Path,
    budget: admission::Plan,
    plan: &'a V,
    details: &'a mut V,
}
fn elapsed_ms(details: &mut V, field: &str, start: f64) {
    let dt = ((monotonic() - start) * 1000.).round_ties_even() as u64;
    details[field] = json!(details[field].as_u64().unwrap_or(0).saturating_add(dt));
}

pub fn admit(
    base: &Path,
    workers: usize,
    exclusive_names: &[String],
    policy: &V,
    plan: &V,
    details: &mut V,
    queued: f64,
) -> Result<Admission> {
    check_cancel()?;
    let arrival = host::cpu_ticks().map(|ticks| (monotonic(), ticks));
    let mut resources = locks::Resources::new(base, exclusive_names);
    if !exclusive_names.is_empty() {
        details["exclusive_ms"] = json!(0);
        details["lock_scopes"] = json!(exclusive_names
            .iter()
            .map(|s| crate::commands::lock_scope(s))
            .collect::<Vec<_>>());
    }
    let mut job = Request {
        since: queued,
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
    let (slot, held) = pool::admit(&mut job, arrival, &mut resources)?;
    check_cancel()?;
    Ok(Admission {
        slot: slot.number,
        workers: slot.workers,
        claim: slot,
        _exclusive: held,
    })
}
