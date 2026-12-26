// Re-check a heavy request against fresh evidence, including while it is behind
// another waiter at the admission gate. No change is committed until both a
// light slot and its memory reservation have been obtained.
use super::{
    locks::try_lock,
    resources::{reserve, Memory, Mode},
    slot_paths, Request, Slot,
};
use crate::{check_cancel, commands, history, host, monotonic, wall};
use anyhow::Result;
use serde_json::{json, Value as V};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(PartialEq)]
struct Revision {
    key: String,
    previous: Option<String>,
    files: Vec<Option<(u64, u64, i64, i64)>>,
}

fn revision(path: &Path) -> Option<(u64, u64, i64, i64)> {
    fs::metadata(path)
        .ok()
        .map(|m| (m.ino(), m.size(), m.mtime(), m.mtime_nsec()))
}

pub(super) struct Probe {
    next: f64,
    period: f64,
    paths: Vec<PathBuf>,
    stamp: Option<Revision>,
    rows: Vec<V>,
    read_memory: fn() -> Memory,
}

fn transfer_reason(
    choice: Option<&str>,
    bounded: bool,
    helper: bool,
    original: &str,
    elapsed: f64,
    rows: &[V],
    cfg: &V,
) -> Option<&'static str> {
    match choice {
        Some("history-small") => Some("history-small"),
        Some(_) => None,
        None if bounded && !original.starts_with("history-") => Some("now-bounded"),
        None if helper
            && elapsed >= 10.0
            && rows.len() == 2
            && cfg["min_samples"] == 3
            && rows.iter().all(|r| {
                r["partial_tree"] == false
                    && r["cpu_cores"].as_f64().unwrap()
                        <= cfg["light_cores"].as_f64().unwrap().min(1.0)
                    && r["peak_mib"].as_f64().unwrap() <= cfg["light_mib"].as_f64().unwrap() / 2.0
                    && r["run_ms"].as_f64().unwrap()
                        <= cfg["light_seconds"].as_f64().unwrap() * 500.0
            }) =>
        {
            Some("two-small-runs")
        }
        None => None,
    }
}

impl Probe {
    pub(super) fn new(job: &Request) -> Option<Self> {
        if job.plan.is_null()
            || job.plan["reason"] == "forced-heavy"
            || commands::shared(job.args)
            || !(commands::is_light(job.kind)
                || matches!(job.kind, "other" | "checks" | "suite")
                || commands::history_runner(job.args, job.kind).is_some())
        {
            return None;
        }
        let period = job.plan["cfg"]["recheck_seconds"].as_f64().unwrap_or(2.0);
        if period <= 0.0 {
            return None;
        }
        Some(Self {
            next: job.queued + period,
            period,
            paths: history::log_paths(job.base),
            stamp: None,
            rows: Vec::new(),
            read_memory: || Memory::live(host::memory_level()),
        })
    }

    pub(super) fn delay(&self) -> f64 {
        (self.next - monotonic()).max(0.0)
    }

    pub(super) fn attempt(&mut self, job: &mut Request) -> Result<Option<(Slot, String)>> {
        check_cancel()?;
        let now = monotonic();
        if now < self.next {
            return Ok(None);
        }
        self.next = now + self.period;
        // Optional access to light locks may be denied in a sandbox. Keep the
        // heavy request intact on failure. Cancellation must still propagate.
        let outcome = self.probe(job, now).unwrap_or(None);
        check_cancel()?;
        Ok(outcome)
    }

    fn probe(&mut self, job: &mut Request, now: f64) -> Result<Option<(Slot, String)>> {
        let current = commands::classify(job.args, true);
        let bounded = commands::is_light(&current);
        let helper = commands::can_demote(job.args, &current);
        if !bounded && !helper {
            return Ok(None);
        }
        let cwd = std::env::current_dir()?;
        let key = history::profile_key(&cwd, job.args, &current);
        let previous = bounded
            .then(|| history::profile_key(&cwd, job.args, &commands::classify(job.args, false)));
        let mut files: Vec<_> = self.paths.iter().map(|p| revision(p)).collect();
        files.push(revision(&history::review_path(&self.paths)));
        let stamp = Revision {
            key: key.clone(),
            previous,
            files,
        };
        let cfg = &job.plan["cfg"];
        if self.stamp.as_ref() != Some(&stamp) {
            self.rows = history::recent_runs(&self.paths, &key, cfg, stamp.previous.as_deref()).0;
            self.stamp = Some(stamp);
        } else {
            let wall = wall();
            self.rows.retain(|row| history::measured(row, cfg, wall));
        }
        let choice = history::vote(&self.rows, cfg);
        let forecast = history::predict(&self.rows, cfg);
        let reason = transfer_reason(
            choice,
            bounded,
            helper,
            job.plan["reason"].as_str().unwrap(),
            now - job.queued,
            &self.rows,
            cfg,
        );
        let heavy_need = history::request_size(&forecast, cfg, "heavy");
        let light_need = history::request_size(&forecast, cfg, "light");
        if job.plan["key"] == key {
            job.plan["forecast"] = forecast.clone();
            job.plan["need"] = json!(heavy_need);
            job.details["samples"] = json!(self.rows.len());
            job.details["request_mib"] = json!(heavy_need);
        }
        let Some(reason) = reason else {
            return Ok(None);
        };
        let mut light = job.plan.clone();
        light["need"] = json!(light_need);
        light["forecast"] = forecast;
        light["key"] = json!(key);
        light["reason"] = json!(reason);
        let count = light["slots"]["light"].as_u64().unwrap() as usize;
        for (i, path) in slot_paths(job.base, "light", count).iter().enumerate() {
            let Some(file) = try_lock(path)? else {
                continue;
            };
            let mut info = json!({
                "initial_lane":"heavy", "initial_kind":job.kind, "initial_reason":job.plan["reason"],
                "moved_ms":((now - job.queued)*1000.0).round_ties_even() as u64,
                "decision":"moved-to-light", "profile":key, "reason":reason, "samples":self.rows.len(),
                "can_demote":helper
            });
            let Some(slot) = reserve(
                job.base,
                "light",
                Slot::new(file, i + 1, 1),
                &light,
                &mut info,
                (self.read_memory)(),
                Mode::Move,
            )?
            else {
                return Ok(None);
            };
            *job.plan = light;
            for key in [
                "slot_ms",
                "sample_ms",
                "memory_ms",
                "pressure_ms",
                "gate_ms",
            ] {
                if let Some(t) = job.details.get(key) {
                    info[key] = t.clone();
                }
            }
            *job.details = info;
            return Ok(Some((slot, current)));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_history_moves_a_waiter_without_inheriting_the_admission_gate() -> Result<()> {
        use super::super::{enter_gate, Gate};
        use std::{sync::mpsc, thread, time::Duration};
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("legacy.lock");
        let helper = temp.path().join("short.js");
        fs::write(&helper, b"")?;
        let args = vec!["node".to_string(), helper.to_string_lossy().into_owned()];
        let key = history::profile_key(&std::env::current_dir()?, &args, "other");
        let mut plan = json!({
            "key":key, "reason":"unknown-command", "need":4096, "forecast":{"samples":0},
            "slots":{"heavy":3,"light":2},
            "cfg":{"recheck_seconds":1, "days":30,"window":12,"min_samples":3,"padding_pct":25,
                "swap_burst_mib":128,"swap_hold_seconds":10,"reserve_mib":8192,
                "cold_heavy_mib":4096,"cold_light_mib":768,"light_mib":768,"heavy_mib":1536,
                "light_cores":1.2,"heavy_cores":1.75,"light_seconds":10,"heavy_seconds":30}
        });
        let mut details = json!({"request_mib":4096});
        let mut job = Request {
            base: &base,
            args: &args,
            count: 2,
            kind: "other",
            workers: 3,
            policy: &V::Null,
            plan: &mut plan,
            details: &mut details,
            queued: monotonic() - 3.0,
        };
        let mut probe = Probe::new(&job).unwrap();
        probe.paths = vec![temp.path().join("measurements")];
        probe.read_memory = || Memory {
            level: Some("normal"),
            snapshot: || Some((32000, 0)),
        };
        assert!(probe.attempt(&mut job)?.is_none());
        for index in 0..3 {
            history::record(
                &probe.paths,
                &json!({"profile":key,"queued_at":wall()-10.0+index as f64,
                "exit_code":0,"cpu_cores":0.4,"peak_mib":55,"run_ms":300,"partial_tree":false}),
            );
        }
        probe.next = monotonic();
        let gate = base.with_file_name("dev-limit-admission.lock");
        let holder = try_lock(&gate)?.unwrap();
        // Release the fixture even if the probe regresses so this test cannot hang.
        let (tx, rx) = mpsc::channel();
        let unblock = thread::spawn(move || {
            let _ = rx.recv_timeout(Duration::from_secs(3));
            drop(holder);
        });
        let Gate::Moved(slot, kind) = enter_gate(&mut job, &mut Some(probe))? else {
            panic!("lost migration")
        };
        assert_eq!(kind, "other");
        assert_eq!(slot.workers, 1);
        assert_eq!(job.details["initial_lane"], "heavy");
        assert_eq!(job.details["reason"], "history-small");
        assert_eq!(job.details["request_mib"], 128);
        assert!(try_lock(&base.with_file_name("dev-limit-light-1.lock"))?.is_none());
        assert!(try_lock(&base.with_file_name("dev-limit-reserve-light-1"))?.is_none());
        assert!(try_lock(&base)?.is_some());
        tx.send(())?;
        unblock.join().unwrap();
        // The queued kernel request may still be returning. Its disconnected
        // receiver must not retain the gate for the lifetime of the light job.
        for _ in 0..100 {
            if try_lock(&gate)?.is_some() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("waiting thread retained admission gate");
    }

    #[test]
    fn evidence_and_ten_seconds_are_both_required() {
        let cfg = json!({"min_samples":3,"light_cores":1.2,"light_mib":768,"light_seconds":10});
        let mut rows =
            vec![json!({"cpu_cores":1,"peak_mib":384,"run_ms":5000,"partial_tree":false}); 2];
        let decide =
            |elapsed, rows: &[V]| transfer_reason(None, false, true, "other", elapsed, rows, &cfg);
        assert_eq!(decide(9.99, &rows), None);
        assert_eq!(decide(10., &rows), Some("two-small-runs"));
        rows[0]["partial_tree"] = json!(true);
        assert_eq!(decide(12., &rows), None);
        assert_eq!(
            transfer_reason(None, true, false, "history-cores", 15., &rows, &cfg),
            None
        );
        assert_eq!(
            transfer_reason(None, true, false, "other", 15., &rows, &cfg),
            Some("now-bounded")
        );
        assert_eq!(
            transfer_reason(Some("history-mib"), true, false, "other", 15., &rows, &cfg),
            None
        );
    }
}
