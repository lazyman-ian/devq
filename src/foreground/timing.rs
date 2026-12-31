//! Keep measurements local to the caller, outside the atomically published plan.
use super::{estimate::Estimate, Access, Plan};
use crate::{
    history, monotonic,
    scheduler::{
        contention::{Interval, Recorder},
        Wait,
    },
};
use serde_json::{json, Value};
use std::path::Path;

pub(super) struct Timing {
    pub row: Value,
    pub start: Option<u64>,
    pub end: Option<u64>,
    recorder: Recorder,
    held: Vec<Interval>,
}

fn add(row: &mut Value, key: &str, ms: u64) {
    row[key] = json!(row[key].as_u64().unwrap_or_default().saturating_add(ms));
}
fn scope(key: &str) -> &'static str {
    match key {
        "machine" => "machine",
        "mobile:ios-simulator" => "ios-simulator",
        "mobile:ios-device" => "ios-device",
        "mobile:android-device" => "android-device",
        k if k.starts_with("dev-limit-worktree-") => "worktree",
        _ => "unknown",
    }
}
impl Timing {
    pub fn new(estimate: Option<&Estimate>, wait: Wait, timeout: Option<u64>) -> Self {
        let mut row = json!({});
        if let Some(e) = estimate {
            row = e.job.timing_details(&e.policy);
            let locks = &e.job.requirements.locks;
            locks.describe(&mut row);
            if !locks.names.is_empty() {
                row["lock_scopes"] = json!(locks
                    .names
                    .iter()
                    .map(|s| crate::commands::lock_scope(s))
                    .collect::<Vec<_>>());
                row["exclusive_ms"] = json!(0);
            }
            row["queued_at"] = json!(crate::wall() - wait.elapsed_ms() as f64 / 1000.);
            row["lane"] = json!("pool");
            row["kind"] = json!(e.job.kind);
            row["tool"] = json!(e.job.tool);
            row["wait_version"] = json!(1);
            row["request_mib"] = json!(e.need);
            row["workers"] = json!(e.ceiling);
            row["required_cores"] = json!(e.admission.forecast.startup_range().0);
            row["reason"] = json!(e.job.reason);
            if e.job.plan["pressure_test"] == true {
                row["pressure_test"] = json!(true);
            }
            if let Some(t) = timeout {
                row["max_wait_ms"] = json!(t);
            }
        }
        Self {
            row,
            start: None,
            end: None,
            recorder: Recorder::default(),
            held: Vec::new(),
        }
    }
    pub fn hold(&mut self, plan: &Plan) {
        for (key, mode) in &plan.locks {
            self.held.push(
                self.recorder
                    .interval(key, scope(key), *mode == Access::Shared, false),
            );
        }
    }
    pub fn blocked(&self, key: &str, mode: Access) -> Interval {
        self.recorder
            .interval(key, scope(key), mode == Access::Shared, true)
    }
    pub fn elapsed(&mut self, field: &str, since: f64) {
        add(
            &mut self.row,
            field,
            ((monotonic() - since) * 1000.).round() as u64,
        );
    }
    pub fn cpu_wait(&self) -> u64 {
        self.row["blocked_ms"]["cpu-wait"].as_u64().unwrap_or(0)
    }
    pub fn delay(&mut self, reason: &str, key: Option<&str>, ms: u64) {
        let field = match reason {
            "lock" => "exclusive_ms",
            "turn" | "quota" => "fairness_ms",
            "headroom" => "memory_ms",
            _ => "pressure_ms",
        };
        add(&mut self.row, field, ms);
        if let Some(k) = key {
            add(&mut self.row["lock_wait_ms"], scope(k), ms);
        }
        let label = match reason {
            "reserved" => "slots",
            "quota" => "slots",
            s => s,
        };
        add(&mut self.row["blocked_ms"], label, ms);
    }
    pub fn finish(
        mut self,
        root: &Path,
        wait: Wait,
        code: i32,
        timeout: bool,
        signal: Option<i32>,
    ) {
        self.held.clear();
        self.recorder.finish(&mut self.row);
        let total = self.end.unwrap_or_else(|| wait.elapsed_ms());
        let row = &mut self.row;
        row["wait_ms"] = json!(self.start.unwrap_or(total));
        row["run_ms"] = json!(self.start.map(|n| total.saturating_sub(n)));
        row["finished_at"] = json!(crate::wall());
        row["exit_code"] = json!(code);
        if row["signal"].is_null() {
            row["signal"] = json!(signal);
        }
        if timeout {
            row["queue_timeout"] = json!(true);
        }
        if signal.is_some() && self.start.is_none() {
            row["queue_signal"] = json!(signal);
        }
        crate::forecast_errors(row);
        history::record(&history::log_paths(root), row);
    }
}
