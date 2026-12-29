//! Intersect completed lock intervals. A shared hold may overlap another
//! shared hold, so pair durations cannot be summed to measure waiting time.
use crate::commands::MachineRule;
use crate::scheduler::contention::{Span, Trace};
use serde_json::{json, Value};

// History can contain records from other writers. Never echo arbitrary text.
const TOOLS: &str = "unittest pytest ruff py_compile python-module python-script python-inline
    package-install package-test package-build package-verify package-typecheck package-lint
    package-check package-other wrapper node-test node-script shell git jest vitest eslint
    prettier turbo swift swiftlint tsc xcodebuild xcrun make go ruby pre-commit pre-push
    adb simctl devicectl emulator lldb gradle gradlew";

struct Entry {
    id: u64,
    tool: &'static str,
    rule: Option<MachineRule>,
    worktree: Option<u64>,
    queued: f64,
    finished: f64,
    span: Span,
}

impl Entry {
    fn order(&self) -> (u64, &str, u64, u64) {
        (self.span.key, &self.span.scope, self.span.start_us, self.id)
    }
}

#[derive(Default)]
pub(super) struct Conflicts {
    entries: Vec<Entry>,
    wait_spans: usize,
    truncated_traces: usize,
}

impl Conflicts {
    pub(super) fn add(
        &mut self,
        trace: Trace,
        tool: &str,
        rule: Option<MachineRule>,
        queued: f64,
        finished: f64,
    ) {
        self.truncated_traces += usize::from(trace.truncated);
        let tool = TOOLS
            .split_ascii_whitespace()
            .find(|&label| label == tool)
            .unwrap_or("other");
        // Worktree locks can be released before waiting for the machine.
        // Compare only unambiguous keys and never publish the keys themselves.
        let mut roots = trace
            .spans
            .iter()
            .filter(|s| s.scope == "worktree" && s.start_us < s.end_us)
            .map(|s| s.key);
        let worktree = roots.next().filter(|key| roots.all(|k| k == *key));
        for span in trace.spans {
            self.wait_spans += usize::from(span.waiting);
            if span.start_us >= span.end_us
                || queued >= finished
                || !matches!(span.scope.as_str(), "machine" | "worktree")
                    && crate::commands::mobile::lock(&span.scope).is_none()
            {
                continue;
            }
            self.entries.push(Entry {
                id: trace.id,
                tool,
                rule: rule.filter(|_| span.scope == "machine" && !span.shared),
                worktree,
                queued,
                finished,
                span,
            });
        }
    }

    pub(super) fn finish(mut self) -> Value {
        let entries = &mut self.entries;
        entries.sort_unstable_by(|a, b| a.order().cmp(&b.order()));
        let mut top = Vec::<(u64, &Entry, &Entry)>::new();
        let mut matches = 0usize;
        let mut matched = 0;
        let mut full = 0;
        for group in
            entries.chunk_by(|a, b| a.span.key == b.span.key && a.span.scope == b.span.scope)
        {
            let mut holders = Vec::<usize>::new();
            let mut waiters = Vec::<usize>::new();
            let mut coverage = vec![(0u64, 0u64); group.len()];
            for (i, entry) in group.iter().enumerate() {
                // Prune only when probing the opposite side. Each expired
                // interval is discarded once, even with many queued waiters.
                let (own, peers) = if entry.span.waiting {
                    (&mut waiters, &mut holders)
                } else {
                    (&mut holders, &mut waiters)
                };
                own.push(i);
                let start = entry.span.start_us;
                peers.retain(|&j| group[j].span.end_us > start);
                for &j in peers.iter() {
                    let other = &group[j];
                    if entry.id == other.id
                        || entry.span.shared && other.span.shared
                        || entry.queued >= other.finished
                        || other.queued >= entry.finished
                    {
                        continue;
                    }
                    let (wait, hold) = if entry.span.waiting { (i, j) } else { (j, i) };
                    let (waiter, holder) = (&group[wait], &group[hold]);
                    let end = waiter.span.end_us.min(holder.span.end_us);
                    let overlap = end - start;
                    matches += 1;
                    let rank = top.partition_point(|&(us, _, _)| us >= overlap);
                    if rank < 8 {
                        top.insert(rank, (overlap, holder, waiter));
                        top.truncate(8);
                    }

                    // Intersection starts are nondecreasing. Count only the
                    // new part of each overlap towards this wait's coverage.
                    let (covered, through) = &mut coverage[wait];
                    if end > *through {
                        matched += usize::from(*covered == 0);
                        *covered += end - start.max(*through);
                        *through = end;
                        full += usize::from(*covered == waiter.span.end_us - waiter.span.start_us);
                    }
                }
            }
        }
        let top: Vec<_> = top
            .into_iter()
            .map(|(us, holder, waiter)| {
                let mut pair = json!({
                    "holder_id": holder.id, "waiter_id": waiter.id,
                    "scope": holder.span.scope, "holder_tool": holder.tool,
                    "holder_shared": holder.span.shared,
                    "held_ms": (holder.span.end_us - holder.span.start_us) as f64 / 1000.,
                    "overlap_ms": us as f64 / 1000.
                });
                if let Some(rule) = holder.rule {
                    pair["holder_rule"] = json!(rule);
                }
                if let Some(rule) = waiter.rule {
                    pair["waiter_rule"] = json!(rule);
                }
                if holder.span.scope == "machine"
                    && holder
                        .worktree
                        .zip(waiter.worktree)
                        .is_some_and(|(a, b)| a != b)
                {
                    pair["different_worktrees"] = json!(true);
                }
                pair
            })
            .collect();
        json!({
            "wait_spans": self.wait_spans, "matched_spans": matched,
            "unknown_spans": self.wait_spans - matched, "partial_spans": matched - full,
            "matches": matches, "truncated_traces": self.truncated_traces, "top": top
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(waiting: bool, shared: bool, start_us: u64, end_us: u64) -> Span {
        Span {
            key: 123456,
            scope: "machine".into(),
            shared,
            waiting,
            start_us,
            end_us,
        }
    }

    fn trace(id: u64, spans: Vec<Span>) -> Trace {
        Trace {
            id,
            truncated: false,
            spans,
        }
    }

    #[test]
    fn flag_only_machine_conflicts_between_distinct_observed_worktree_locks() {
        let mut c = Conflicts::default();
        for (id, key) in [(1, Some(12)), (2, Some(34)), (3, Some(12)), (4, None)] {
            let mut spans = vec![span(id != 1, false, 1000, 9000)];
            if let Some(key) = key {
                spans.push(Span {
                    key,
                    scope: "worktree".into(),
                    ..span(false, false, 1, 900)
                });
            }
            c.add(trace(id, spans), "shell", None, 10., 11.);
        }
        let report = c.finish();
        let pairs = report["top"].as_array().unwrap();
        assert_eq!(pairs.len(), 3);
        for pair in pairs {
            assert_eq!(
                pair.get("different_worktrees"),
                (pair["waiter_id"] == 2).then_some(&Value::Bool(true))
            );
            assert!(pair.get("holder_rule").is_none());
        }
    }

    #[test]
    fn concurrent_readers_count_separately_but_do_not_cover_a_gap_twice() {
        let mut c = Conflicts::default();
        let mut w = trace(1, vec![span(true, false, 1000, 9000)]);
        w.truncated = true;
        c.add(w, "shell", None, 10., 13.);
        c.add(
            trace(2, vec![span(false, true, 0, 7000)]),
            "xcrun",
            Some(MachineRule::MobileFallback),
            9.,
            12.,
        );
        c.add(
            trace(3, vec![span(false, true, 2000, 6000)]),
            "private",
            None,
            9.,
            12.,
        );
        c.add(
            trace(4, vec![span(false, true, 8000, 9500)]),
            "adb",
            None,
            11.,
            12.,
        );
        c.add(
            trace(5, vec![span(true, true, 3000, 4000)]),
            "adb",
            None,
            10.,
            11.,
        );
        let out = c.finish();
        assert_eq!(out["wait_spans"], 2);
        assert_eq!(out["matched_spans"], 1);
        assert_eq!(out["unknown_spans"], 1);
        assert_eq!(out["partial_spans"], 1);
        assert_eq!(out["truncated_traces"], 1);
        assert_eq!(out["matches"], 3);
        assert_eq!(
            out["top"][0],
            json!({"holder_id":2,"waiter_id":1,"scope":"machine","holder_tool":"xcrun",
                "holder_shared":true,"held_ms":7.0,"overlap_ms":6.0})
        );
        assert_eq!(out["top"][1]["holder_tool"], "other");
        assert_eq!(out["top"][2]["overlap_ms"], 1.);
        assert!(!out.to_string().contains("private"));
        assert!(!out.to_string().contains("123456"));
    }

    #[test]
    fn match_requires_distinct_jobs_same_lock_and_both_clocks_overlapping() {
        let mut c = Conflicts::default();
        let wait = span(true, true, 10, 20);
        let hold = span(false, false, 10, 20);
        let wrong_scope = Span {
            scope: "ios-device".into(),
            ..hold.clone()
        };
        let wrong_key = Span {
            key: 55,
            ..hold.clone()
        };
        let unknown = Span {
            scope: "private".into(),
            ..hold.clone()
        };
        c.add(
            trace(
                1,
                vec![
                    wait,
                    hold.clone(),
                    Span {
                        waiting: true,
                        ..unknown.clone()
                    },
                ],
            ),
            "xcrun",
            None,
            2.,
            4.,
        );
        c.add(
            trace(
                2,
                vec![
                    wrong_scope,
                    wrong_key,
                    unknown,
                    span(false, false, 0, 10),
                    span(false, false, 20, 30),
                    span(false, false, 18, 17),
                ],
            ),
            "jest",
            None,
            1.,
            5.,
        );
        c.add(trace(3, vec![hold.clone()]), "jest", None, 1., 2.);
        c.add(trace(4, vec![hold.clone()]), "jest", None, 4., 5.);
        c.add(trace(5, vec![hold]), "jest", None, 3., 3.);
        let out = c.finish();
        assert_eq!(out["unknown_spans"], 2);
        assert_eq!(out["matches"], 0);
        assert_eq!(out["top"], json!([]));
    }

    #[test]
    fn adjacent_holders_cover_a_shared_wait_and_top_keeps_longest_eight() {
        let mut c = Conflicts::default();
        c.add(
            trace(99, vec![span(true, true, 0, 55)]),
            "shell",
            None,
            1.,
            2.,
        );
        let mut start = 0;
        for id in [2, 3, 4, 5, 6, 7, 8, 9, 10, 1] {
            let end = start + id;
            c.add(
                trace(id, vec![span(false, false, start, end)]),
                "package-test",
                None,
                1.,
                2.,
            );
            start = end;
        }
        let out = c.finish();
        assert_eq!(out["matches"], 10);
        assert_eq!(out["matched_spans"], 1);
        assert_eq!(out["partial_spans"], 0);
        assert_eq!(out["unknown_spans"], 0);
        let top = out["top"].as_array().unwrap();
        assert_eq!(top.len(), 8);
        assert_eq!(top[0]["holder_tool"], "package-test");
        assert_eq!(top[0]["overlap_ms"], 0.01);
        assert_eq!(top[7]["holder_id"], 3);
    }
}
