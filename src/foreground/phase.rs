//! Reuse the child wait loop for automatic memory feedback. Only reviewed
//! downloads may narrow a startup lock. Pressure tests keep the entire pool.
use super::{admit::Permit, state::Store, Plan};
use crate::{
    child::sampling::Samples,
    host::{ProcessTree, Reading},
    scheduler::Claim,
};
use std::{
    io,
    process::{Child, ExitStatus},
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

#[derive(Default)]
pub(super) struct Phase {
    pub samples: Samples,
    stable: usize,
    last: u64,
    previous: f64,
    target: Claim,
    held: Claim,
}
impl Phase {
    fn account(&mut self, elapsed: f64, published: Claim) {
        self.samples
            .account(elapsed, self.held, published, self.target);
        self.held = published;
    }

    pub fn close(&mut self, elapsed: f64, prior_peak: u64, cumulative_peak: u64) -> u64 {
        self.account(elapsed, self.held);
        // RUSAGE_CHILDREN retains the largest peak across earlier probes.
        if cumulative_peak > prior_peak {
            self.samples.peak.max(cumulative_peak)
        } else {
            self.samples.peak
        }
    }
    fn observe(&mut self, elapsed: f64, read: Reading, claim: Claim) -> bool {
        let mib = read.rss.div_ceil(1 << 20);
        let dt = elapsed - self.previous;
        let growth = (mib.saturating_sub(self.last) as f64 / dt).ceil() as u64;
        self.last = mib;
        self.previous = elapsed;
        let target = self.samples.read(elapsed, read, claim);
        let rate = self.samples.rate;
        self.target = target;
        if rate.is_some_and(|v| {
            if self.samples.peak <= 384 {
                v <= 0.25 && growth <= 16
            } else {
                v <= 0.5 && growth <= 8
            }
        }) {
            self.stable += 1;
        } else {
            self.stable = 0;
        }
        let projected = mib.saturating_add(growth);
        self.samples.count >= 4
            && self.stable >= 2
            && target.0 <= 4
            && target.1 <= claim.1
            && ((self.samples.peak <= 384 && projected <= 320)
                || self.samples.peak.saturating_sub(projected) >= 128)
    }
}
pub(super) fn wait(
    child: &mut Child,
    store: &Store<'_>,
    permit: &Permit,
    plan: &Plan,
    mut startup_only: Option<&str>,
    phase: &mut Phase,
    phases: &[(u64, u64, usize)],
) -> io::Result<ExitStatus> {
    let claim = (permit.cores as usize * 4, permit.mib);
    phase.held = claim;
    phase.target = claim;
    let Some(b) = &plan.budget else {
        return child.wait();
    };
    if !plan.automatic || plan.pressure {
        return child.wait();
    }
    let mut refreshed = 0;
    let mut tree = ProcessTree::default();
    let start = Instant::now();
    let mut published = (permit.cores, permit.mib);
    loop {
        let waiting = match child.wait_timeout(Duration::from_millis(phase.samples.delay_ms())) {
            Ok(Some(code)) => return Ok(code),
            Ok(None) => true,
            Err(_) => false,
        };
        let reading = tree.sample(child.id() as i32);
        let complete = waiting && reading.issue.is_none() && reading.seconds.is_finite();
        let resets = phase.samples.controller.resets;
        let elapsed = start.elapsed().as_secs_f64();
        let stable = complete && phase.observe(elapsed, reading, claim);
        phase.samples.partial |= !complete || resets != phase.samples.controller.resets;
        let ms = (elapsed * 1000.) as u64;
        for &(begin, end, quarters) in phases {
            if ms < end && ms.saturating_add(2000) >= begin {
                phase.target.0 = phase.target.0.max(quarters.min(claim.0));
            }
        }
        // This key belongs solely to the adapter. The planner excludes
        // locks also requested by the caller or another plugin.
        let release = startup_only.filter(|_| stable);
        let narrow = release.is_some();
        let next = if complete && resets == phase.samples.controller.resets {
            let workers = u32::try_from(phase.target.0.div_ceil(4))
                .unwrap_or(u32::MAX)
                .max(b.min);
            (workers, phase.target.1.max(b.mib))
        } else {
            (published.0.max(permit.cores), published.1.max(permit.mib))
        };
        let quarters = |(cpu, mib): (u32, u64)| (cpu as usize * 4, mib);
        let reduced = next.0 < permit.cores || next.1 < permit.mib;
        if next != published || narrow || (reduced && ms.saturating_sub(refreshed) >= 4000) {
            let result = (|| -> anyhow::Result<()> {
                let mut txn = store.begin(None)?;
                let entry = txn
                    .state
                    .active
                    .iter_mut()
                    .find(|r| {
                        r.id == permit.id
                            && r.owner == permit.owner
                            && r.child.is_some_and(|c| c.pid == child.id())
                    })
                    .ok_or_else(|| anyhow::anyhow!("unbound child"))?;
                entry.claim = Some(next);
                entry.observed_ms = Some(super::display::now_ms());
                if let Some(key) = release {
                    entry.plan.locks.remove(key);
                }
                txn.publish(narrow || next.0 < published.0 || next.1 < published.1)
            })();
            if let Err(err) = result {
                if !phase.samples.partial {
                    eprintln!("devq: cannot publish phase: {err}");
                }
                phase.samples.partial = true;
                phase.account(elapsed, quarters(published));
                if !complete {
                    break;
                }
                continue;
            }
            refreshed = ms;
            published = next;
            if narrow {
                startup_only = None;
            }
        }
        phase.account(elapsed, quarters(published));
        if !complete {
            break;
        }
    }
    child.wait()
}
#[test]
fn final_interval_uses_the_published_minimum_and_excludes_prior_children() {
    let mut phase = Phase {
        held: (8, 512),
        target: (1, 64),
        ..Phase::default()
    };
    phase.account(1.0, (4, 256));
    phase.samples.peak = 96;
    assert_eq!(phase.close(4.0, 800, 800), 96);
    let mut row = serde_json::json!({});
    phase.samples.finish(&mut row, 0.0, 4.0);
    assert_eq!(row["claim_stats"]["mean_cores"], 1.25);
    assert_eq!(row["claim_stats"]["mean_mib"], 320.0);
    assert_eq!(Phase::default().close(0.1, 50, 80), 80);
}

#[test]
fn stable_phase_requires_both_low_growth_and_headroom() {
    let check = |time, cpu, rss| {
        let mut phase = Phase::default();
        let read = |seconds, mib: u64| Reading {
            seconds,
            rss: mib << 20,
            issue: None,
            processes: 1,
            micros: 0,
        };
        for (t, s, m) in [(0.151, 0.17, 114), (1.151, 0.45, 267), (1.652, 0.452, 267)] {
            assert!(!phase.observe(t, read(s, m), (4, 4096)));
        }
        phase.observe(time, read(cpu, rss), (4, 4096))
    };
    assert!(check(3.653, 0.676, 295));
    assert!(!check(2.152, 0.5, 295));
    assert!(!check(3.653, 1.25, 295));
    assert!(!check(4.652, 0.55, 310));
}
