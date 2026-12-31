//! Resource lock timing. The scheduler never consults these observations.
use crate::{commands, monotonic};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState},
    path::Path,
    rc::Rc,
};

// Keep the longest intervals even when a busy admission loop repeatedly
// acquires and returns a whole bundle. The original wait totals stay exact.
const MAX_SPANS: usize = 16;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Span {
    pub key: u64,
    pub scope: String,
    pub shared: bool,
    pub waiting: bool,
    pub start_us: u64,
    pub end_us: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Trace {
    pub id: u64,
    pub truncated: bool,
    pub spans: Vec<Span>,
}

impl Trace {
    fn push(&mut self, span: Span) {
        if self.spans.len() < MAX_SPANS {
            self.spans.push(span);
            return;
        }
        self.truncated = true;
        let duration = |s: &Span| s.end_us - s.start_us;
        let shortest = self.spans.iter_mut().min_by_key(|s| duration(s)).unwrap();
        if duration(&span) > duration(shortest) {
            *shortest = span;
        }
    }
}

// The waiter and each acquired descriptor share one job's bounded trace.
// Drop closes intervals on errors, bundle retries and normal returns alike.
#[derive(Default)]
pub struct Recorder(Rc<RefCell<Trace>>);

pub struct Interval {
    trace: Rc<RefCell<Trace>>,
    span: Span,
}

impl Recorder {
    pub fn start(&self, base: &Path, name: &str, shared: bool, waiting: bool) -> Interval {
        self.interval(
            base.with_file_name(name),
            commands::lock_scope(name),
            shared,
            waiting,
        )
    }
    pub(crate) fn interval(
        &self,
        resource: impl Hash,
        scope: &str,
        shared: bool,
        waiting: bool,
    ) -> Interval {
        let mut key = DefaultHasher::new();
        resource.hash(&mut key);
        Interval {
            trace: self.0.clone(),
            span: Span {
                // Anonymous correlation keys fit exactly in JSON number readers.
                key: key.finish() >> 12,
                scope: scope.to_owned(),
                shared,
                waiting,
                start_us: micros(),
                end_us: 0,
            },
        }
    }

    pub fn finish(&self, details: &mut serde_json::Value) {
        let mut trace = self.0.borrow_mut();
        if !trace.spans.is_empty() {
            trace.id = RandomState::new().hash_one(()) >> 12;
            details["lock_trace"] = serde_json::json!(*trace);
        }
    }
}

fn micros() -> u64 {
    (monotonic() * 1_000_000.) as u64
}

impl Drop for Interval {
    fn drop(&mut self) {
        self.span.end_us = micros();
        self.trace.borrow_mut().push(self.span.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_events_without_locks_and_long_intervals_survive_retries() {
        let recorder = Recorder::default();
        let mut details = serde_json::json!({});
        recorder.finish(&mut details);
        assert_eq!(details, serde_json::json!({}));
        let name = "dev-limit-worktree-1122334455667788.lock";
        let base = Path::new("/private/example/queue");
        drop(recorder.start(base, name, false, true));
        recorder.finish(&mut details);
        assert!(!details.to_string().contains("1122334455667788"));
        let mut t: Trace = serde_json::from_value(details["lock_trace"].take()).unwrap();
        assert!(!t.truncated);
        assert!(t.id < 1 << 52);
        let mut s = t.spans.pop().unwrap();
        assert!(s.waiting && !s.shared && s.end_us >= s.start_us);
        assert_eq!(s.scope, "worktree");
        assert_ne!(
            s.key,
            recorder
                .start(Path::new("/elsewhere/queue"), name, false, true)
                .span
                .key
        );
        for d in 1..=MAX_SPANS + 1 {
            s.end_us = s.start_us + d as u64;
            t.push(s.clone());
        }
        s.end_us = s.start_us;
        t.push(s);
        assert!(t.truncated);
        assert_eq!(t.spans.len(), MAX_SPANS);
        assert!(t.spans.iter().all(|s| s.end_us - s.start_us >= 2));
    }
}
