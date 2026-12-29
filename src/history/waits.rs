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

// Skip usage samples and unrelated forecast fields. A null run is
// an unstarted job, whereas a missing field is an incomplete record.
#[derive(Deserialize)]
pub(super) struct Timing {
    lane: Lane,
    tool: Option<String>,
    #[serde(default)]
    machine_lock_rule: Value,
    lock_trace: Option<crate::scheduler::contention::Trace>,
    pub(super) queued_at: f64,
    finished_at: Option<f64>,
    pub(super) wait_ms: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) run_ms: Option<u64>,
    wait_version: Option<u64>,
    exclusive_ms: Option<u64>,
    gate_ms: Option<u64>,
    sample_ms: Option<u64>,
    pressure_ms: Option<u64>,
    #[serde(default)]
    blocked_ms: Value,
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

impl Timing {
    pub(super) fn pool(&self) -> bool {
        matches!(self.lane, Lane::Pool)
    }

    pub(super) fn completion(&self) -> Option<f64> {
        let run = self.run_ms.unwrap_or_default();
        if self.queued_at < 0. || self.wait_ms >= 1_000_000_000_000 || run >= 10_000_000_000_000 {
            return None;
        }
        // Legacy records have only uptime durations, which exclude sleep.
        Some(
            self.finished_at
                .unwrap_or(self.queued_at + (self.wait_ms + run) as f64 / 1000.),
        )
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "kebab-case")]
struct PressureByReason {
    busy: u64,
    cpu_wait: u64,
    pressure: u64,
    slots: u64,
    unknown: u64,
}

impl PressureByReason {
    fn add(&mut self, counted: u64, row: &Timing) {
        // blocked_ms also includes memory and fairness waits. Only these
        // four reasons contribute to pressure_ms. Never infer time from counts.
        let parts = [
            ("busy", &mut self.busy),
            ("cpu-wait", &mut self.cpu_wait),
            ("pressure", &mut self.pressure),
            ("slots", &mut self.slots),
        ]
        .map(|(key, total)| (row.blocked_ms[key].as_u64().unwrap_or_default(), total));
        let known: u128 = parts.iter().map(|(ms, _)| u128::from(*ms)).sum();
        let recorded = row.pressure_ms.unwrap_or_default();
        let mut unknown = counted;
        if known <= u128::from(recorded) {
            // Independent rounding can clip the pressure budget. Keep the
            // minimum certain time for each reason, regardless of ordering.
            let clipped = recorded - counted;
            for (ms, total) in parts {
                let certain = ms.saturating_sub(clipped);
                *total = total.saturating_add(certain);
                unknown -= certain;
            }
        }
        self.unknown = self.unknown.saturating_add(unknown);
    }
}

#[derive(Default, Serialize)]
struct Breakdown {
    lock_ms: u64,
    gate_ms: u64,
    sample_ms: u64,
    pressure_ms: u64,
    pressure_by_reason: PressureByReason,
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
        let pressure = take(&mut self.pressure_ms, r.pressure_ms);
        self.pressure_by_reason.add(pressure, r);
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
    conflicts: super::conflicts::Conflicts,
    untraced_wait_jobs: usize,
    hourly: bool,
    pub(super) dashboard: bool,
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
    Counted(f64),
    Future,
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
        if self.hourly && !r.pool() {
            return Observation::Skipped;
        }
        let Some(end) = r.completion() else {
            self.limited = true;
            return Observation::Skipped;
        };
        let window = if self.hourly { 3600. } else { 86400. };
        if end <= self.now - window {
            return Observation::Before;
        }
        if r.queued_at > self.now || end > self.now + 1. {
            return Observation::Future;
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
        // The dashboard shows wait totals only. Keep record validation identical,
        // but avoid retaining spans and pairing locks that will never be shown.
        if self.dashboard {
            return Observation::Counted(end);
        }
        if r.exclusive_ms.unwrap_or_default() > 0
            && !r
                .lock_trace
                .as_ref()
                .is_some_and(|t| t.spans.iter().any(|s| s.waiting))
        {
            self.untraced_wait_jobs += 1;
        }
        if let Some(trace) = r.lock_trace {
            self.conflicts.add(
                trace,
                r.tool.as_deref().unwrap_or("other"),
                // Unknown rules from other versions must not discard the timing.
                serde_json::from_value(r.machine_lock_rule).ok(),
                r.queued_at,
                end,
            );
        }
        Observation::Counted(end)
    }

    // Preserve the original JSON contracts. In particular, unstarted is a
    // number in recent_hour and a distribution in last_24h.
    pub fn finish(self) -> Value {
        if self.dashboard {
            return json!({"as_of":self.now,"limited":self.limited,
                "max_ms":self.started.iter().max(),"started":summary(self.started),
                "unstarted":self.unstarted.len(),"waits":{"started":self.ran}});
        }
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
        view["lock_contention"] = self.conflicts.finish();
        view["lock_contention"]["untraced_wait_jobs"] = json!(self.untraced_wait_jobs);
        view["limited"] = json!(self.limited);
        view
    }
}

#[test]
fn pressure_split_only_accounts_for_counted_pressure_in_both_windows() {
    for mut counts in [Counts::hourly(100.), Counts::daily(100.)] {
        for row in [
            json!({"lane":"pool","queued_at":90,"wait_version":1,"run_ms":1,
                "wait_ms":23,"pressure_ms":15,"memory_ms":6,"swap_ms":4,"fairness_ms":2,
                "blocked_ms":{"busy":1,"cpu-wait":2,"pressure":3,"slots":4,"future":5,
                    "memory-wait":2,"recent-swapout":4,"fairness":2}}),
            json!({"lane":"pool","queued_at":90,"run_ms":1,
                "wait_ms":7,"pressure_ms":7,"blocked":{"busy":3}}),
            json!({"lane":"pool","queued_at":90,"wait_version":1,"run_ms":null,
                "wait_ms":9,"pressure_ms":9,"blocked_ms":{"slots":5,"busy":"bad"}}),
            json!({"lane":"pool","queued_at":90,"wait_version":1,"run_ms":null,
                "wait_ms":8,"exclusive_ms":3,"pressure_ms":8,"blocked_ms":{"busy":4,"slots":4}}),
        ] {
            counts.observe(Some(serde_json::from_value(row).unwrap()));
        }
        let waits = &counts.finish()["waits"];
        assert_eq!(waits["started"]["pressure_ms"], 22);
        assert_eq!(waits["started"]["swap_ms"], 4);
        assert_eq!(
            waits["started"]["pressure_by_reason"],
            json!({"busy":1,"cpu-wait":2,"pressure":3,"slots":4,"unknown":12})
        );
        assert_eq!(waits["unstarted"]["pressure_ms"], 14);
        assert_eq!(
            waits["unstarted"]["pressure_by_reason"],
            json!({"busy":1,"cpu-wait":0,"pressure":0,"slots":6,"unknown":7})
        );
    }
}

#[test]
fn rounding_preserves_known_time_but_inconsistent_splits_stay_unknown() {
    let mut counts = Counts::daily(100.);
    for busy in [24950, 24951] {
        let row = json!({"lane":"pool","queued_at":10,"wait_version":1,"run_ms":1,
            "wait_ms":25000,"sample_ms":51,"pressure_ms":24950,"blocked_ms":{"busy":busy}});
        counts.observe(Some(serde_json::from_value(row).unwrap()));
    }
    let group = &counts.finish()["waits"]["started"];
    assert_eq!(group["partial"], true);
    assert_eq!(group["pressure_ms"], 49898);
    assert_eq!(group["pressure_by_reason"]["busy"], 24949);
    assert_eq!(group["pressure_by_reason"]["unknown"], 24949);
}

#[test]
fn match_across_logs_and_report_unknown_owners_separately() {
    for mut counts in [Counts::hourly(100.), Counts::daily(100.)] {
        for (id, waiting) in [(3, true), (4, false)] {
            let span = json!({"key":7,"scope":"machine","shared":false,"waiting":waiting,
                "start_us":2000,"end_us":8000});
            let row = json!({"lane":"pool","tool":"jest","queued_at":91.,"finished_at":92.,
                "wait_ms":6,"run_ms":if waiting {None} else {Some(10)},
                "machine_lock_rule": if waiting {"unknown-private-value"} else {"browser"},
                "lock_trace":{"id":id,"truncated":false,"spans":[span]}});
            counts.observe(serde_json::from_value(row).ok());
        }
        let legacy = json!({"lane":"pool","queued_at":90,"run_ms":1,"exclusive_ms":5,"wait_ms":5});
        counts.observe(serde_json::from_value(legacy).ok());
        let clipped = json!({"lane":"pool","queued_at":90,"run_ms":1,"exclusive_ms":1,"wait_ms":5,
            "lock_trace":{"id":5,"truncated":true,"spans":[{"key":8,"scope":"machine",
                "shared":false,"waiting":false,"start_us":0,"end_us":2000}]}});
        counts.observe(Some(serde_json::from_value(clipped).unwrap()));
        let v = &counts.finish()["lock_contention"];
        assert_eq!(v["untraced_wait_jobs"], 2);
        assert_eq!(v["truncated_traces"], 1);
        assert_eq!(v["matched_spans"], 1);
        assert_eq!(v["top"][0]["holder_id"], 4);
        assert_eq!(v["top"][0]["waiter_id"], 3);
        assert_eq!(v["top"][0]["holder_rule"], "browser");
        assert!(v["top"][0].get("waiter_rule").is_none());
    }
}
