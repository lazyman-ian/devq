//! Completed wait accounting shared by the bounded live view and daily scan.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Lane {
    Pool,
    Light,
    Heavy,
}

// Skip traces and unrelated forecast fields in the live view. A null run is
// an unstarted job, whereas a missing field is an incomplete record.
#[derive(Deserialize)]
pub(super) struct Timing {
    lane: Lane,
    queued_at: f64,
    finished_at: Option<f64>,
    wait_ms: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    run_ms: Option<u64>,
    wait_version: Option<u64>,
    exclusive_ms: Option<u64>,
    gate_ms: Option<u64>,
    sample_ms: Option<u64>,
    pressure_ms: Option<u64>,
    memory_ms: Option<u64>,
    swap_ms: Option<u64>,
    fairness_ms: Option<u64>,
    preflight: Option<i32>,
    queue_timeout: Option<bool>,
    queue_signal: Option<i32>,
    signal: Option<i32>,
    quiet_ms: Option<u64>,
    backfill: Option<bool>,
    busy_empty_checks: Option<u64>,
}

#[derive(Default, Serialize)]
struct Breakdown {
    lock_ms: u64,
    gate_ms: u64,
    sample_ms: u64,
    pressure_ms: u64,
    memory_ms: u64,
    swap_ms: u64,
    fairness_ms: u64,
    unattributed_ms: u64,
    partial: bool,
}

impl Breakdown {
    fn add(&mut self, r: &Timing) {
        self.partial |= r.wait_version != Some(1);
        // Per-interval rounding or malformed input can put the recorded
        // parts over budget. Bound each row before combining it with others.
        let mut left = r.wait_ms;
        let mut take = |total: &mut u64, value: Option<u64>| {
            let ms = value.unwrap_or_default();
            self.partial |= ms > left;
            let used = ms.min(left);
            left -= used;
            *total = total.saturating_add(used);
            used
        };
        take(&mut self.lock_ms, r.exclusive_ms);
        take(&mut self.gate_ms, r.gate_ms);
        take(&mut self.sample_ms, r.sample_ms);
        take(&mut self.pressure_ms, r.pressure_ms);
        let memory = take(&mut self.memory_ms, r.memory_ms);
        take(&mut self.fairness_ms, r.fairness_ms);
        // Swap is part of memory time, not an additional wait.
        let swap = r.swap_ms.unwrap_or_default();
        self.partial |= swap > memory;
        self.swap_ms = self.swap_ms.saturating_add(swap.min(memory));
        self.unattributed_ms = self.unattributed_ms.saturating_add(left);
    }
}

#[derive(Default, Serialize)]
struct Reasons {
    preflight: usize,
    interrupted: usize,
    timeout: usize,
    other: usize,
}

#[derive(Default)]
pub(super) struct Counts {
    now: f64,
    hourly: bool,
    started: Vec<u64>,
    after_locks: Vec<u64>,
    unstarted: Vec<u64>,
    ran: Breakdown,
    left: Breakdown,
    reasons: Reasons,
    backfills: usize,
    quiet: usize,
    busy: usize,
    pub limited: bool,
}

pub(super) enum Observation {
    Before,
    Counted,
    Skipped,
}

fn summary(mut waits: Vec<u64>) -> Value {
    waits.sort_unstable();
    let n = waits.len();
    json!({
        "count":n,
        "total_ms":waits.iter().copied().fold(0u64, u64::saturating_add),
        "over_60s":waits.iter().filter(|&&w| w>60000).count(),
        "over_300s":waits.iter().filter(|&&w| w>300000).count(),
        "p50_ms":waits.get(n.saturating_sub(1)/2),
        "p95_ms":waits.get((95*n).div_ceil(100).saturating_sub(1))
    })
}

impl Counts {
    pub fn daily(now: f64) -> Self {
        Self {
            now,
            ..Self::default()
        }
    }

    pub fn hourly(now: f64) -> Self {
        Self {
            hourly: true,
            ..Self::daily(now)
        }
    }

    pub fn observe(&mut self, row: Option<Timing>) -> Observation {
        let Some(r) = row else {
            self.limited = true;
            return Observation::Skipped;
        };
        // Only daily summaries combine the two historical lanes with the pool.
        if self.hourly && !matches!(r.lane, Lane::Pool) {
            return Observation::Skipped;
        }
        let run = r.run_ms.unwrap_or_default();
        if r.queued_at < 0. || r.wait_ms >= 1_000_000_000_000 || run >= 10_000_000_000_000 {
            self.limited = true;
            return Observation::Skipped;
        }
        // Legacy records have only uptime durations, which exclude sleep.
        let end = r
            .finished_at
            .unwrap_or(r.queued_at + (r.wait_ms + run) as f64 / 1000.);
        let window = if self.hourly { 3600. } else { 86400. };
        if end <= self.now - window {
            return Observation::Before;
        }
        if r.queued_at > self.now || end > self.now + 1. {
            return Observation::Skipped;
        }
        if r.run_ms.is_some() {
            self.started.push(r.wait_ms);
            self.ran.add(&r);
            if !self.hourly {
                self.after_locks
                    .push(r.wait_ms.saturating_sub(r.exclusive_ms.unwrap_or_default()));
            }
            self.backfills += usize::from(r.backfill == Some(true));
            self.quiet += usize::from(r.quiet_ms >= Some(30_000));
            self.busy += usize::from(r.busy_empty_checks > Some(0));
        } else {
            self.unstarted.push(r.wait_ms);
            self.left.add(&r);
            if r.queue_timeout == Some(true) {
                self.reasons.timeout += 1;
            } else if r.queue_signal > Some(0) {
                self.reasons.interrupted += 1;
            } else if r.preflight.is_some() {
                self.reasons.preflight += 1;
            } else if r.signal > Some(0) {
                self.reasons.interrupted += 1;
            } else {
                self.reasons.other += 1;
            }
        }
        Observation::Counted
    }

    // Preserve the original JSON contracts. In particular, unstarted is a
    // number in recent_hour and a distribution in last_24h.
    pub fn finish(self) -> Value {
        let mut view = if self.hourly {
            json!({"as_of":self.now,"max_ms":self.started.iter().max(),
                "unstarted":self.unstarted.len(),"unstarted_wait":summary(self.unstarted),
                "lock_ms":self.ran.lock_ms,"pressure_ms":self.ran.pressure_ms,
                "fairness_ms":self.ran.fairness_ms,"backfills":self.backfills,
                "busy_empty_jobs":self.busy,"quiet_jobs":self.quiet})
        } else {
            let pool = self
                .started
                .iter()
                .chain(&self.unstarted)
                .copied()
                .collect();
            json!({"pool":summary(pool),"unstarted":summary(self.unstarted),
                "started_after_locks":summary(self.after_locks),"started_lock_ms":self.ran.lock_ms,
                "started_fairness_ms":self.ran.fairness_ms,"started_backfills":self.backfills})
        };
        view["started"] = summary(self.started);
        view["unstarted_reasons"] = json!(self.reasons);
        view["waits"] = json!({"started":self.ran,"unstarted":self.left});
        view["limited"] = json!(self.limited);
        view
    }
}
