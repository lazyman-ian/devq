//! Sliding 24-hour dashboard. Keep only completion times and waits, never traces.
//! Each log advances separately. A trailing record without a newline is tentative.
use super::{logs, open, version, Version};
use crate::history::waits::Timing;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

const TAIL: u64 = 8 * 1024 * 1024;
const MAX_LINE: u64 = 256 * 1024;
const MAX_JOBS: usize = 16_384;
const DAY: f64 = 86_400.;

struct Job {
    queued: f64,
    end: f64,
    wait: Option<u64>,
}

fn parse(line: &[u8]) -> Result<Option<Job>, ()> {
    if line.trim_ascii().is_empty() {
        return Ok(None);
    }
    let timing: Timing = logs::parse(line).ok_or(())?;
    if !timing.pool() {
        return Ok(None);
    }
    Ok(Some(Job {
        queued: timing.queued_at,
        end: timing.completion().ok_or(())?,
        wait: timing.run_ms.map(|_| timing.wait_ms),
    }))
}

#[derive(Default)]
struct Log {
    version: Option<Version>,
    offset: u64,
    // Verify the old boundary before accepting an append, including after
    // a truncate and regrowth on the same inode.
    boundary: Vec<u8>,
    skipping: bool,
    covered: bool,
    limited: bool,
    jobs: VecDeque<Job>,
    pending: Option<Job>,
    incomplete: bool,
}

impl Log {
    fn refresh(&mut self, path: &Path, since: f64) -> io::Result<()> {
        let (mut file, next) = open(path)?;
        if self.version.as_ref() == Some(&next) {
            return Ok(());
        }
        let append =
            self.version.as_ref().is_some_and(|old| {
                old.dev == next.dev && old.ino == next.ino && old.len < next.len
            }) && next.len - self.offset <= TAIL - self.boundary.len() as u64
                && self.matches(&file)?;
        if !append {
            *self = Self {
                offset: next.len.saturating_sub(TAIL),
                skipping: next.len > TAIL,
                covered: next.len <= TAIL,
                ..Self::default()
            };
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new((&file).take(next.len - self.offset));
        let mut line = Vec::new();
        self.incomplete = false;
        self.pending = None;
        while self.offset < next.len {
            line.clear();
            let n = (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let complete = line.ends_with(b"\n");
            if !self.skipping {
                if !complete && n as u64 == MAX_LINE {
                    self.limited = true;
                } else if !complete {
                    // Re-read just this line on append, replacing its provisional result.
                    match parse(&line) {
                        Ok(job) => self.pending = job,
                        Err(()) => self.incomplete = true,
                    }
                    break;
                } else {
                    match parse(&line) {
                        Ok(Some(job)) if job.end <= since => self.covered = true,
                        Ok(Some(job)) => {
                            if self.jobs.len() == MAX_JOBS {
                                self.limited = true;
                                self.jobs.pop_front();
                            }
                            self.jobs.push_back(job);
                        }
                        Ok(None) => (),
                        Err(()) => self.limited = true,
                    }
                }
            }
            self.skipping = !complete;
            self.offset += n as u64;
            self.boundary.clear();
            self.boundary
                .extend_from_slice(&line[n.saturating_sub(128)..]);
        }
        // A concurrent writer can finish while we scan. Retry unstable data.
        self.version = (version(file.metadata()?) == next).then_some(next);
        Ok(())
    }

    fn matches(&self, file: &File) -> io::Result<bool> {
        let n = self.boundary.len();
        let mut buf = [0; 128];
        file.read_exact_at(&mut buf[..n], self.offset - n as u64)?;
        Ok(buf[..n] == self.boundary)
    }
}

pub struct RecentDay<'a> {
    paths: &'a [PathBuf],
    logs: Vec<Log>,
    pub summary: Value,
}

impl<'a> RecentDay<'a> {
    pub fn new(paths: &'a [PathBuf]) -> Self {
        Self {
            paths,
            logs: paths.iter().map(|_| Log::default()).collect(),
            summary: Value::Null,
        }
    }

    pub fn refresh(&mut self, now: f64) {
        let since = now - DAY;
        let rewind = self.summary["as_of"].as_f64().is_some_and(|t| now < t);
        let mut limited = false;
        let mut buckets = [0u64; 24];
        let mut waits = Vec::new();
        let mut unstarted = 0;
        for (path, log) in self.paths.iter().zip(&mut self.logs) {
            if rewind {
                *log = Log::default();
            }
            let before = log.jobs.len();
            log.jobs.retain(|j| j.end > since);
            log.covered |= log.jobs.len() < before;
            if let Err(e) = log.refresh(path, since) {
                *log = Log::default();
                limited |= e.kind() != io::ErrorKind::NotFound;
                continue;
            }
            let covered = log.covered || log.pending.as_ref().is_some_and(|j| j.end <= since);
            limited |= !covered || log.limited || log.incomplete || log.version.is_none();
            for j in log.jobs.iter().chain(&log.pending) {
                if j.end <= since || j.queued > now || j.end > now + 1. {
                    continue;
                }
                if let Some(wait) = j.wait {
                    let age = ((now - j.end) / 3600.) as usize;
                    buckets[23 - age.min(23)] += 1;
                    waits.push(wait);
                } else {
                    unstarted += 1;
                }
            }
        }
        let count = waits.len();
        let p95 = (count > 0).then(|| *waits.select_nth_unstable((95 * count).div_ceil(100) - 1).1);
        self.summary = json!({"as_of":now, "limited":limited, "buckets":buckets,
            "started":{"count":count, "p95_ms":p95}, "max_ms":waits.iter().max(),
            "unstarted":unstarted});
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, OpenOptions},
        io::Write,
        os::unix::fs::symlink,
    };

    fn row(end: u64, wait: u64) -> Value {
        json!({"lane":"pool", "queued_at":end-2, "finished_at":end, "wait_ms":wait, "run_ms":0})
    }

    #[test]
    fn sliding_buckets_expiry_clock_rewind_and_unstarted() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = [dir.path().join("log")];
        let mut day = RecentDay::new(&paths);
        for (end, wait) in [(3600, 1), (3601, 2), (86400, 3), (89999, 4), (90010, 5)] {
            logs::record(&paths, &row(end, wait));
        }
        let mut timed_out = row(89998, 80000);
        timed_out["run_ms"] = Value::Null;
        timed_out["queue_timeout"] = json!(true);
        logs::record(&paths, &timed_out);
        logs::record(
            &paths,
            &json!({"lane":"heavy","queued_at":89000,"run_ms":1,"wait_ms":3}),
        );
        day.refresh(90000.);
        let expected = day.summary.clone();
        assert_eq!(expected["started"], json!({"count":3,"p95_ms":4}));
        assert_eq!(expected["unstarted"], 1);
        assert_eq!(expected["limited"], false);
        for i in [0, 22, 23] {
            assert_eq!(expected["buckets"][i], 1);
        }
        day.refresh(90010.);
        assert_eq!(day.summary["buckets"][0], 0);
        assert_eq!(day.summary["buckets"][23], 2);
        assert_eq!(day.summary["max_ms"], 5);
        day.refresh(90000.);
        assert_eq!(day.summary, expected);
        day.refresh(180000.);
        assert_eq!(day.summary["started"], json!({"count":0,"p95_ms":null}));
        Ok(())
    }

    #[test]
    fn append_repairs_tail_and_invalidation_discards_stale_samples() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = [dir.path().join("log"), dir.path().join("backup")];
        let mut day = RecentDay::new(&paths);
        let mut check = |n, max, partial| {
            day.refresh(90000.);
            assert_eq!(day.summary["limited"], partial);
            assert_eq!(day.summary["started"]["count"], n);
            assert_eq!(day.summary["max_ms"], max);
        };
        logs::record(&paths, &row(5000, 1));
        let mut file = OpenOptions::new().append(true).open(&paths[0])?;
        let line = row(6000, 2).to_string();
        file.write_all(&line.as_bytes()[..5])?;
        check(1, json!(1), true);
        file.write_all(&line.as_bytes()[5..])?;
        check(2, json!(2), false);
        writeln!(file)?;
        logs::record(&paths[1..], &row(7000, 3));
        check(3, json!(3), false);
        let temp = dir.path().join("swap");
        logs::record(std::slice::from_ref(&temp), &row(7000, 9));
        fs::rename(temp, &paths[1])?;
        check(3, json!(9), false);
        fs::write(&paths[0], "bad\n")?;
        check(1, json!(9), true);
        fs::remove_file(&paths[1])?;
        symlink(&paths[0], &paths[1])?;
        fs::write(&paths[0], "")?;
        check(0, Value::Null, true);
        fs::remove_file(&paths[1])?;
        check(0, Value::Null, false);
        Ok(())
    }

    #[test]
    fn rewrite_and_regrowth_on_the_same_inode_replace_cached_waits() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = [dir.path().join("log")];
        let mut day = RecentDay::new(&paths);
        logs::record(&paths, &row(5000, 1));
        day.refresh(90000.);
        let first = fs::metadata(&paths[0])?;
        let mut file = File::create(&paths[0])?;
        writeln!(file, "{}", row(5000, 2))?;
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(10))?;
        assert_eq!(first.len(), file.metadata()?.len());
        day.refresh(90000.);
        assert_eq!(day.summary["max_ms"], 2);
        file.set_len(0)?;
        file.rewind()?;
        for i in 1..=20 {
            writeln!(file, "{}", row(6000, i))?;
        }
        day.refresh(90000.);
        assert_eq!(day.summary["started"], json!({"count":20,"p95_ms":19}));
        assert_eq!(day.summary["max_ms"], 20);
        Ok(())
    }

    #[test]
    fn truncated_prefix_is_partial_until_coverage_reaches_the_start() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = [dir.path().join("log")];
        let mut file = File::create(&paths[0])?;
        file.seek(SeekFrom::Start(TAIL))?;
        writeln!(file)?;
        logs::record(&paths, &row(5000, 2));
        let mut day = RecentDay::new(&paths);
        day.refresh(90000.);
        assert_eq!(day.summary["limited"], true);
        assert_eq!(day.summary["started"]["count"], 1);
        day.refresh(91400.);
        assert_eq!(day.summary["limited"], false);
        assert_eq!(day.summary["started"]["count"], 0);
        Ok(())
    }
}
