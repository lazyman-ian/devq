//! Advisory pool queue. The admission flock protects both the first 1024
//! bytes (raw tick cache) and this extension. Existing readers never see
//! the extension. Slot ownership always comes from the live kernel locks.
use super::{monotonic, notify_release, RECHECK};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::File,
    os::unix::{fs::FileExt, io::AsRawFd},
    path::Path,
};

const OFFSET: u64 = 1024;
const MAX: usize = 128;
// Include space for a bounded command label on every waiting job.
const MAX_BYTES: usize = MAX * (256 + 128);
const TTL: f64 = RECHECK * 3.;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(super) struct Entry {
    pub since: f64,
    pub pid: u32,
    pub seen: f64,
    #[serde(default, rename = "cmd", skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    // Optional in DQW1. Old readers retain their normal stale-entry TTL.
    #[serde(default, rename = "d", skip_serializing_if = "Option::is_none")]
    pub deadline: Option<f64>,
    pub cpu: usize,
    pub room: usize,
    // Keep the numeric fallback for older DQW1 readers.
    #[serde(default, rename = "u", skip_serializing_if = "std::ops::Not::not")]
    pub cpu_unknown: bool,
    pub mib: u64,
    pub memory_room: Option<u64>,
    pub reason: Reason,
    #[serde(default, rename = "p")]
    pub passes: u32,
    #[serde(default, rename = "b")]
    pub last_pass: f64,
    #[serde(default, rename = "l")]
    pub scopes: super::locks::Scopes,
}
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Reason {
    CpuWait,
    Busy,
    Pressure,
    MemoryWait,
    MemoryWarning,
    MemoryCritical,
    MemoryUnknown,
    RecentSwapout,
    Fairness,
    Slots,
}

impl Entry {
    fn key(&self) -> (u64, u32) {
        (self.since.to_bits(), self.pid)
    }
    fn live(&self, now: f64) -> bool {
        self.since >= 0.
            && self.since <= self.seen
            && (0.0..=TTL).contains(&(now - self.seen))
            && self.deadline.is_none_or(|end| now < end)
            && self.cpu > 0
            && self.mib > 0
            && self.pid > 0
            && self.pid <= i32::MAX as u32
    }
}

#[derive(Default)]
pub(super) struct Queue(Vec<Entry>);
#[derive(Default)]
pub(super) struct Turn {
    pub reserve: Option<Entry>,
    pub backfill: Option<u32>,
    pub peers: usize,
    pub lock_conflict: bool,
}
impl Queue {
    pub fn read(file: &File, now: f64) -> Self {
        let mut header = [0u8; 8];
        if file.read_at(&mut header, OFFSET).ok() != Some(8) || &header[..4] != b"DQW1" {
            return Self::default();
        }
        let n = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        if n == 0 || n > MAX_BYTES {
            return Self::default();
        }
        let mut buf = vec![0; n];
        if file.read_exact_at(&mut buf, OFFSET + 8).is_err() {
            return Self::default();
        }
        let mut rows = serde_json::from_slice::<Vec<Entry>>(&buf).unwrap_or_default();
        rows.retain(|e| e.live(now));
        rows.sort_unstable_by_key(Entry::key);
        rows.truncate(MAX);
        Self(rows)
    }

    fn save(&self, file: &File) {
        // Best effort for sandboxed clients with a read-only admission gate.
        let mut data = b"DQW1\0\0\0\0".to_vec();
        if !self.0.is_empty() && serde_json::to_writer(&mut data, &self.0).is_err() {
            return;
        }
        let n = data.len() - 8;
        if n > MAX_BYTES {
            return;
        }
        data[4..8].copy_from_slice(&(n as u32).to_le_bytes());
        let _ = file.write_all_at(&data, OFFSET);
    }

    pub fn refresh(&mut self, file: &File, mut entry: Entry) {
        if let Some(old) = self.0.iter().find(|e| e.key() == entry.key()) {
            entry.passes = old.passes;
            entry.last_pass = old.last_pass;
        }
        self.0.retain(|e| e.pid != entry.pid);
        self.0.push(entry);
        self.0.sort_unstable_by_key(Entry::key);
        self.0.truncate(MAX);
        self.save(file);
    }

    pub fn leave(&mut self, file: &File, pid: u32) {
        self.0.retain(|e| e.pid != pid);
        // The deadline filter may already have removed this entry on read.
        // Persist the withdrawal for clients that only understand the TTL.
        self.save(file)
    }

    // Reserve the oldest request that can run. If it cannot fit, grant
    // one opportunity after a cooldown, not a window open to an entire
    // burst of arrivals. Increase protection after each actual bypass.
    pub fn turn(
        &self,
        pid: u32,
        since: f64,
        now: f64,
        cpu: usize,
        mem: Option<u64>,
        scopes: super::locks::Scopes,
    ) -> Turn {
        let mut turn = Turn::default();
        let mut older = None;
        for e in &self.0 {
            if e.pid == pid {
                continue;
            }
            let fits = cpu >= e.cpu && mem.is_none_or(|m| m >= e.mib);
            if fits {
                turn.peers += 1
            }
            if e.key() >= (since.to_bits(), pid) {
                continue;
            }
            if fits && scopes.conflicts(e.scopes) {
                turn.lock_conflict = true
            }
            // The two-second delay starts a new reservation. It must
            // not let a later arrival steal an existing backfill.
            if older.is_none() && now - e.since < RECHECK {
                continue;
            }
            if older.is_none() {
                older = Some(e);
                let cooldown = 3. * RECHECK * (1. + e.passes.min(3) as f64);
                if fits || now - e.last_pass.max(e.since) < cooldown {
                    turn.reserve = Some(e.clone());
                } else {
                    turn.backfill = Some(e.pid);
                }
            } else if turn.backfill.is_some() && fits {
                // Earlier runnable peers take the single opportunity first.
                turn.reserve = older.cloned();
                turn.backfill = None;
            }
        }
        if let Some(e) = &turn.reserve {
            if cpu >= e.cpu && mem.is_none_or(|m| m >= e.mib) {
                turn.peers = turn.peers.saturating_sub(1)
            }
        }
        turn
    }

    pub fn passes(&self, pid: u32) -> u32 {
        self.0.iter().find(|e| e.pid == pid).map_or(0, |e| e.passes)
    }
    pub fn admitted(&mut self, file: &File, pid: u32, turn: &Turn, now: f64) {
        let len = self.0.len();
        self.0.retain(|e| e.pid != pid);
        if let Some(head) = self.0.iter_mut().find(|e| Some(e.pid) == turn.backfill) {
            head.passes = head.passes.saturating_add(1);
            head.last_pass = now;
        } else if len == self.0.len() {
            return;
        }
        self.save(file);
    }

    pub(super) fn status(&self, now: f64) -> Value {
        let jobs: Vec<_> = self
            .0
            .iter()
            .map(|e| {
                json!({
                    "command":e.command.as_deref().filter(|s| crate::commands::summary::valid(s)),
                    "wait_ms":((now-e.since)*1000.).round() as u64,
                    "backfills":e.passes,"reason":e.reason,"required_cores":e.cpu,
                    "room_cores":(!e.cpu_unknown).then_some(e.room),
                    "request_mib":e.mib,"room_mib":e.memory_room,
                    "sample_age_ms":((now-e.seen)*1000.).round() as u64
                })
            })
            .collect();
        json!({"count":jobs.len(),"oldest_ms":jobs.first().map_or(0,|v|v["wait_ms"].as_u64().unwrap_or_default()),"jobs":jobs})
    }
}

pub(super) fn status(file: &File) -> Value {
    let now = monotonic();
    Queue::read(file, now).status(now)
}

// Cancellation must not block behind the gate. If the gate is busy or a
// process is killed, the entry expires without a daemon or cleanup pass.
pub(super) struct Registration<'a> {
    pub base: &'a Path,
    pub waiting: bool,
}
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.withdraw()
    }
}
impl Registration<'_> {
    pub fn withdraw(&mut self) {
        if !self.waiting {
            return;
        }
        let Ok(file) = super::admission_gate(self.base) else {
            return;
        };
        // SAFETY: the descriptor is live. The normal flock helper would
        // short-circuit on the cancellation signal we're cleaning up.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            Queue::read(&file, monotonic()).leave(&file, std::process::id());
            self.waiting = false;
            drop(file);
            notify_release(self.base, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_deadline_releases_priority_even_when_withdrawal_could_not_lock_the_gate(
    ) -> anyhow::Result<()> {
        let file = tempfile::tempfile()?;
        // The previous format has no deadline. A timed owner can exit while
        // another process holds the gate, leaving its last record in place.
        let mut old = json!({"since":1.,"seen":5.,"pid":25,"cpu":4,"room":1,
            "mib":1024,"memory_room":null,"reason":"cpu-wait"});
        let legacy = old.clone();
        old["pid"] = json!(26);
        old["d"] = json!(5.5);
        let rows = serde_json::to_vec(&[legacy, old])?;
        file.write_all_at(b"DQW1", OFFSET)?;
        file.write_all_at(&(rows.len() as u32).to_le_bytes(), OFFSET + 4)?;
        file.write_all_at(&rows, OFFSET + 8)?;
        assert_eq!(Queue::read(&file, 5.49).0.len(), 2);
        let now = Queue::read(&file, 5.5);
        assert_eq!(now.0.len(), 1);
        assert_eq!(now.0[0].pid, 25);
        assert_eq!(now.status(5.5)["jobs"][0]["room_cores"], 1);
        Ok(())
    }

    #[test]
    fn first_runnable_peer_gets_the_single_backfill_even_before_two_seconds() {
        let head = Entry {
            command: None,
            since: 1.,
            seen: 8.,
            deadline: None,
            pid: 31,
            cpu: 4,
            room: 1,
            cpu_unknown: false,
            mib: 1024,
            memory_room: Some(4096),
            reason: Reason::CpuWait,
            passes: 0,
            last_pass: 0.,
            scopes: Default::default(),
        };
        let peer = Entry {
            since: 7.,
            pid: 32,
            cpu: 1,
            ..head.clone()
        };
        let q = Queue(vec![head.clone(), peer]);
        let turn = q.turn(99, 7.5, 8., 1, Some(4096), Default::default());
        assert_eq!(turn.backfill, None);
        assert_eq!(turn.reserve.unwrap().pid, head.pid);
        let earlier = q.turn(99, 6.5, 8., 1, Some(4096), Default::default());
        assert_eq!(earlier.backfill, Some(head.pid));
    }

    #[test]
    fn a_full_queue_keeps_labels_and_rejects_terminal_controls() -> anyhow::Result<()> {
        let file = tempfile::tempfile()?;
        let mut rows: Vec<Entry> = (1..=MAX)
            .map(|pid| {
                serde_json::from_value(json!({
                    "since":1.5,"seen":5.,"pid":pid,"cpu":1,"room":0,"mib":128,
                    "memory_room":null,"reason":"cpu-wait","cmd":"x".repeat(112)
                }))
                .unwrap()
            })
            .collect();
        rows[0].command = Some("\x1b[2J".into());
        let queue = Queue(rows);
        assert!(queue.status(5.)["jobs"][0]["command"].is_null());
        queue.save(&file);
        let saved = Queue::read(&file, 5.);
        assert_eq!(saved.0.len(), MAX);
        assert_eq!(saved.0.last().unwrap().pid as usize, MAX);
        assert_eq!(saved.status(5.)["jobs"][1]["command"], "x".repeat(112));
        Ok(())
    }

    #[test]
    fn bounded_turns_expire_and_keep_the_tick_cache() -> anyhow::Result<()> {
        let file = tempfile::tempfile()?;
        let mut q = Queue::default();
        let mut w = Entry {
            command: None,
            since: 1.,
            seen: 5.,
            deadline: None,
            pid: 25,
            cpu: 4,
            room: 3,
            cpu_unknown: false,
            mib: 1024,
            memory_room: Some(1200),
            reason: Reason::CpuWait,
            passes: 0,
            last_pass: 0.,
            scopes: Default::default(),
        };
        file.write_all_at(&[1; 1024], 0)?;
        q.refresh(&file, w.clone());
        w.pid = 26;
        w.since = 2.;
        q.refresh(&file, w);
        file.write_all_at(&[2; 1024], 0)?;
        let mut q = Queue::read(&file, 5.);
        assert!(q
            .turn(99, 0., 5., 8, Some(3000), Default::default())
            .reserve
            .is_none());
        assert_eq!(
            q.turn(99, 3., 5., 8, Some(3000), Default::default())
                .reserve
                .unwrap()
                .pid,
            25
        );
        assert_eq!(
            q.turn(99, 3., 7.5, 5, Some(4096), Default::default())
                .reserve
                .unwrap()
                .pid,
            25
        );
        let turn = q.turn(99, 3., 7.5, 1, Some(512), Default::default());
        assert_eq!(turn.backfill, Some(25));
        q.admitted(&file, 99, &turn, 7.5);
        let mut q = Queue::read(&file, 7.6);
        assert_eq!(
            q.turn(99, 3., 7.6, 1, Some(512), Default::default())
                .reserve
                .unwrap()
                .pid,
            25
        );
        let mut head = q.0[0].clone();
        head.seen = 8.;
        head.passes = 0;
        head.last_pass = 0.;
        q.refresh(&file, head);
        assert_eq!(q.status(8.)["jobs"][0]["backfills"], 1);
        assert!(q
            .turn(99, 3., 14., 1, Some(512), Default::default())
            .backfill
            .is_none());
        assert_eq!(
            q.turn(99, 3., 20., 1, Some(512), Default::default())
                .backfill,
            Some(25)
        );
        q.leave(&file, 25);
        assert_eq!(Queue::read(&file, 5.).status(5.)["count"], 1);
        assert!(Queue::read(&file, 12.).0.is_empty());
        assert!(Queue::read(&file, 0.).0.is_empty());
        file.write_all_at(b"DQW1\xff\xff\xff\xff", OFFSET)?;
        assert!(Queue::read(&file, 5.).0.is_empty());
        let mut bytes = [0; 1024];
        file.read_exact_at(&mut bytes, 0)?;
        assert_eq!(bytes, [2; 1024]);
        Ok(())
    }
}
