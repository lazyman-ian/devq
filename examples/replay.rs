//! Replay complete JSONL timing rows without launching jobs or opening locks.
//! Run with cargo run --locked --example replay < timings.jsonl
use serde_json::{json, Value};
use std::io::{self, BufRead};

type Claim = (usize, u64);
#[path = "../src/scheduler/controller.rs"]
#[allow(dead_code)] // Replay preserves the recorded cadence.
mod controller;

#[derive(Default)]
struct Totals {
    intervals: usize,
    wall: f64,
    old: [f64; 2],
    new: [f64; 2],
    memory: f64,
    fixed_memory: f64,
}

fn replay(row: &Value, totals: &mut Totals) -> Option<()> {
    let bins = row["usage_trace"].as_array()?;
    if row["partial_tree"] != false
        || bins.is_empty()
        || bins.len() > 32
        || row["tree_samples"].as_u64()? != bins.len() as u64
    {
        return None;
    }
    let cores = row["request_cores"].as_u64()?;
    let ram = row["request_mib"].as_u64()?;
    let duration = row["run_ms"].as_u64()?;
    let trace: Vec<[u64; 3]> = serde_json::from_value(row["usage_trace"].clone()).ok()?;
    if !(1..=4096).contains(&cores)
        || ram == 0
        || trace[0][0] == 0
        || trace.last()?[0] > duration
        || trace.windows(2).any(|w| w[1][0] <= w[0][0])
        || trace
            .iter()
            .any(|&[_, rate, rss]| rate > 4_096_000 || rss > 1 << 40)
    {
        return None;
    }

    let original = (cores as usize * 4, ram);
    let mut held = original;
    let mut current = controller::Controller::default();
    let mut previous = 0;
    let mut cpu = 0.;
    // Compare the previous three-interval peak rule with the production
    // controller. Score each claim BEFORE feeding it the next observation.
    let mut recent = [0; 3];
    let mut peak = original.0;
    for (i, [ms, rate, rss]) in trace.into_iter().enumerate() {
        let dt = (ms - previous) as f64 / 1000.;
        let usage = rate as f64 / 1000.;
        for (claim, error) in [(peak, &mut totals.old), (held.0, &mut totals.new)] {
            let gap = claim as f64 / 4. - usage;
            error[0] += gap.max(0.) * dt;
            error[1] += (-gap).max(0.) * dt;
        }
        totals.intervals += 1;
        totals.wall += dt;
        totals.memory += dt * held.1 as f64;
        totals.fixed_memory += dt * ram as f64;
        previous = ms;
        cpu += dt * usage;
        if i > 0 {
            recent[i % 3] = rate;
            peak = recent.iter().max().unwrap().div_ceil(250).max(1) as usize;
            if i < 3 {
                peak = peak.max(original.0);
            }
        }
        held = current
            .observe(ms as f64 / 1000., cpu, rss, false, original)
            .0;
    }
    Some(())
}

fn main() -> io::Result<()> {
    let mut totals = Totals::default();
    let (mut accepted, mut skipped) = (0, 0);
    for line in io::stdin().lock().lines() {
        if serde_json::from_str(&line?)
            .ok()
            .and_then(|r| replay(&r, &mut totals))
            .is_some()
        {
            accepted += 1;
        } else {
            skipped += 1;
        }
    }
    let errors = |[over, under]: [f64; 2]| json!({"excess_core_seconds":over,"shortfall_core_seconds":under});
    println!(
        "{}",
        json!({"accepted":accepted,"skipped":skipped,"intervals":totals.intervals,
        "seconds":totals.wall,"three_interval_peak":errors(totals.old),"controller":errors(totals.new),
        "initial_mib_seconds":totals.fixed_memory,"controller_mib_seconds":totals.memory})
    );
    Ok(())
}
