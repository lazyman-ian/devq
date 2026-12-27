//! One sampler per foreground job, driven by the existing child wait loop.
use serde_json::{json, Value};

use crate::{
    host::{Reading, ScanIssue},
    scheduler::{controller::Controller, Claim},
};

#[derive(Default)]
pub(super) struct Samples {
    controller: Controller,
    cpu_high: f64,
    scan_us: u64,
    max_processes: usize,
    unreadable: usize,
    deadline: usize,
    capacity: usize,
    slow: bool,
    last_time: f64,
    core_seconds: f64,
    mib_seconds: f64,
    releases: usize,
    increases: usize,
    deferred: usize,
    pub count: usize,
    pub peak: u64,
    pub partial: bool,
    trace_enabled: bool,
    trace: Vec<(u64, u64, u64)>,
    stride: usize,
}

impl Samples {
    pub fn new(trace_enabled: bool) -> Self {
        Self {
            trace_enabled,
            ..Self::default()
        }
    }

    pub fn delay_ms(&self) -> u64 {
        if self.slow {
            4000
        } else {
            self.controller.delay_ms(self.count)
        }
    }

    pub fn read(&mut self, elapsed: f64, read: Reading, original: Claim) -> Claim {
        self.scan_us += read.micros;
        self.max_processes = self.max_processes.max(read.processes);
        self.slow = matches!(read.issue, Some(ScanIssue::Deadline | ScanIssue::Capacity));
        match read.issue {
            Some(ScanIssue::Unreadable) => self.unreadable += 1,
            Some(ScanIssue::Deadline) => self.deadline += 1,
            Some(ScanIssue::Capacity) => self.capacity += 1,
            None => {}
        }
        self.observe(
            elapsed,
            (read.seconds, read.rss, read.issue.is_some()),
            original,
        )
    }

    // Integrate published claims, including the final partial interval. A
    // controller recommendation skipped at a busy gate never counts as freed.
    pub fn account(&mut self, elapsed: f64, old: Claim, new: Claim, target: Claim) {
        let dt = elapsed - self.last_time;
        self.last_time = elapsed;
        self.core_seconds += dt * old.0 as f64 / 4.;
        self.mib_seconds += dt * old.1 as f64;
        self.releases += usize::from(new.0 < old.0 || new.1 < old.1);
        self.increases += usize::from(new.0 > old.0 || new.1 > old.1);
        self.deferred += usize::from(new != target);
    }

    fn observe(
        &mut self,
        elapsed: f64,
        (seconds, rss, missing): (f64, u64, bool),
        original: Claim,
    ) -> Claim {
        let mib = rss.div_ceil(1 << 20);
        self.peak = self.peak.max(mib);
        self.count += 1;
        let (claim, rate) = self
            .controller
            .observe(elapsed, seconds, mib, missing, original);
        if !missing && seconds.is_finite() {
            self.cpu_high = self.cpu_high.max(seconds);
        }
        self.partial |= rate.is_none();
        if let Some(cpu) = rate.filter(|_| self.trace_enabled) {
            self.record(
                (elapsed * 1000.).round() as u64,
                (cpu * 1000.).round() as u64,
                mib,
            );
        }
        claim
    }

    // At most 32 peak pairs, coalesced in memory. No per-sample log writes.
    fn record(&mut self, ms: u64, cpu: u64, mib: u64) {
        self.stride = self.stride.max(1);
        if self.trace.len() == 32 && (self.count - 1).is_multiple_of(self.stride) {
            for i in 0..16 {
                let (_, a, b) = self.trace[i * 2];
                let (t, x, y) = self.trace[i * 2 + 1];
                self.trace[i] = (t, a.max(x), b.max(y));
            }
            self.trace.truncate(16);
            self.stride *= 2;
        }
        if self.trace.is_empty() || (self.count - 1).is_multiple_of(self.stride) {
            self.trace.push((ms, cpu, mib));
        } else {
            let last = self.trace.last_mut().unwrap();
            *last = (ms, cpu.max(last.1), mib.max(last.2));
        }
    }

    pub fn finish(self, details: &mut Value, exit_cpu: f64, elapsed: f64) {
        let seconds = exit_cpu.max(self.cpu_high);
        let rounded = |v: f64| (v * 1e4).round_ties_even() / 1e4;
        details["cpu_seconds_exit"] = json!(rounded(exit_cpu));
        details["cpu_seconds_tree"] = json!(rounded(self.cpu_high));
        details["cpu_seconds"] = json!(rounded(seconds));
        details["cpu_cores"] = json!((seconds / elapsed * 1e3).round_ties_even() / 1e3);
        details["tree_samples"] = json!(self.count);
        details["partial_tree"] = json!(self.partial);
        details["sustained_cores"] = json!(rounded(self.controller.sustained));
        details["claim_stats"] = json!({
            "mean_cores":rounded(self.core_seconds/elapsed),"mean_mib":rounded(self.mib_seconds/elapsed),
            "releases":self.releases,"increases":self.increases,"deferred":self.deferred
        });
        details["scan_stats"] = json!({
            "wall_us":self.scan_us,"max_processes":self.max_processes,"unreadable":self.unreadable,
            "deadline":self.deadline,"capacity":self.capacity,"resets":self.controller.resets
        });
        if !self.trace.is_empty() {
            details["usage_trace"] = json!(self.trace);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_reclaim_rebound_and_missing_samples() {
        let mut s = Samples::default();
        let mut step = |t, cpu, mib: u64, lost| s.observe(t, (cpu, mib << 20, lost), (28, 4096));
        for t in 1..=3 {
            assert_eq!(step(t as f64, 0., 256, false), (28, 4096));
        }
        assert_eq!(step(4., 0., 256, false), (1, 128));
        assert_eq!(step(5., 5.2, 8192, false), (21, 9984));
        assert_eq!(step(6., 5.2, 4096, false), (21, 6144));
        assert_eq!(step(7., 5.2, 4096, true), (22, 6272));
        assert_eq!(step(8., 5.3, 4096, false), (22, 6272));
        assert_eq!(step(9., 4.0, 4096, false), (28, 6272));
        assert!(s.partial);
        assert_eq!(s.peak, 8192);
    }

    #[test]
    fn growth_protection_and_cpu_survive_unreaped_descendants() {
        let mut s = Samples::new(true);
        assert_eq!(
            s.observe(0.15, (0.1, 4096 << 20, false), (8, 512)),
            (8, 5120)
        );
        assert_eq!(s.delay_ms(), 500);
        assert_eq!(
            s.observe(0.65, (1.5, 8192 << 20, false), (8, 512)),
            (12, 10240)
        );
        s.observe(1.15, (0.2, 64 << 20, false), (8, 512));
        assert!(s.partial);
        s.observe(2.15, (0.4, 64 << 20, false), (8, 512));
        let mut row = json!({});
        s.finish(&mut row, 0.5, 3.);
        assert_eq!(row["cpu_seconds_exit"], 0.5);
        assert_eq!(row["cpu_seconds_tree"], 1.5);
        assert_eq!(row["cpu_cores"], 0.5);
    }

    #[test]
    fn integral_uses_the_held_claim_even_when_an_update_is_skipped() {
        let mut s = Samples::new(true);
        let initial = (16, 4096);
        let low = (2, 128);
        s.account(2., initial, initial, low);
        s.account(3., initial, low, low);
        s.account(4., low, low, low);
        let mut row = json!({});
        s.finish(&mut row, 1., 4.);
        assert_eq!(
            row["claim_stats"],
            json!({"mean_cores":3.125,"mean_mib":3104.0,"releases":1,"increases":0,"deferred":1})
        );
    }

    #[test]
    fn bounded_trace_keeps_peaks_and_backs_off() {
        let mut s = Samples::new(true);
        assert_eq!(s.delay_ms(), 150);
        for i in 1..=1000 {
            s.observe(
                i as f64,
                (
                    i as f64 * 0.5,
                    if i == 2 { 900 << 20 } else { 1 << 20 },
                    false,
                ),
                (4, 2048),
            );
            assert_eq!(
                s.delay_ms(),
                match i {
                    1 => 1000,
                    2 => 500,
                    3..=4 => 2000,
                    _ => 4000,
                }
            );
            assert!(s.trace.len() <= 32);
        }
        let mut row = json!({});
        s.finish(&mut row, 501., 1000.);
        assert_eq!(row["cpu_seconds"], 501.);
        assert_eq!(row["usage_trace"][0], json!([32000, 500, 900]));
        assert_eq!(
            row["usage_trace"].as_array().unwrap().last().unwrap()[0],
            1000000
        );
        assert_eq!(row["tree_samples"], 1000);
    }
}
