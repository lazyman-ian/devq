//! Bounded hourly status. Retain only the summary and file identities between
//! refreshes, never log contents or open handles.
use super::{
    logs,
    waits::{Counts, Observation},
};
use serde_json::Value;
use std::{
    fs::{File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const TAIL: u64 = 256 * 1024;

mod day;
pub use day::RecentDay;

#[derive(PartialEq)]
struct Version {
    dev: u64,
    ino: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

fn version(m: Metadata) -> Version {
    Version {
        dev: m.dev(),
        ino: m.ino(),
        len: m.len(),
        modified: (m.mtime(), m.mtime_nsec()),
        changed: (m.ctime(), m.ctime_nsec()),
    }
}

fn open(path: &Path) -> io::Result<(File, Version)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok((file, version(metadata)))
}

pub struct RecentHour<'a> {
    paths: &'a [PathBuf],
    dashboard: bool,
    versions: Vec<Version>,
    oldest_end: f64,
    pub summary: Value,
}

impl<'a> RecentHour<'a> {
    pub fn new(paths: &'a [PathBuf], dashboard: bool) -> Self {
        Self {
            paths,
            dashboard,
            versions: Vec::new(),
            oldest_end: f64::NEG_INFINITY,
            summary: Value::Null,
        }
    }

    // Check the same descriptors that supply the data. Rotation, truncation,
    // a lost permission or the fallback log appearing must invalidate the view.
    pub fn refresh(&mut self, now: f64) -> bool {
        let mut counts = Counts::hourly(now);
        counts.dashboard = self.dashboard;
        let mut files = Vec::new();
        for path in self.paths {
            match open(path) {
                Ok(pair) => files.push(pair),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(_) => counts.limited = true,
            }
        }
        if !counts.limited
            && now - 3600. < self.oldest_end
            && self.summary["as_of"].as_f64().is_some_and(|t| now >= t)
            && self.versions.iter().eq(files.iter().map(|(_, v)| v))
        {
            self.summary["as_of"] = now.into();
            return false;
        }

        self.oldest_end = if counts.limited {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
        self.versions.clear();
        let mut data = Vec::new();
        for (mut file, before) in files {
            let n = before.len;
            data.resize(n.min(TAIL) as usize, 0);
            if file.seek(SeekFrom::Start(n.saturating_sub(TAIL))).is_err()
                || file.read_exact(&mut data).is_err()
            {
                counts.limited = true;
                self.oldest_end = f64::NEG_INFINITY;
                continue;
            }
            if file.metadata().map(version).ok().as_ref() != Some(&before) {
                self.oldest_end = f64::NEG_INFINITY;
            }
            self.versions.push(before);
            let mut covered = n <= TAIL;
            for line in data.split(|b| *b == b'\n').skip(usize::from(n > TAIL)) {
                if line.trim_ascii().is_empty() {
                    continue;
                }
                match counts.observe(logs::parse(line)) {
                    Observation::Before => covered = true,
                    Observation::Counted(end) => self.oldest_end = self.oldest_end.min(end),
                    // Future timestamps can enter the window without a write.
                    Observation::Future => self.oldest_end = f64::NEG_INFINITY,
                    Observation::Skipped => (),
                }
            }
            counts.limited |= !covered;
        }
        self.summary = counts.finish();
        true
    }
}

#[cfg(test)]
pub(super) fn recent(paths: &[PathBuf], now: f64) -> Value {
    let mut hour = RecentHour::new(paths, false);
    hour.refresh(now);
    hour.summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink};

    fn row(end: u64) -> Value {
        json!({"lane":"pool", "queued_at":end-5, "finished_at":end, "wait_ms":500, "run_ms":100})
    }

    #[test]
    fn unchanged_logs_still_age_out_and_future_rows_can_enter() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = [dir.path().join("primary")];
        let mut hour = RecentHour::new(&paths, false);
        assert!(hour.refresh(4000.));
        assert!(!hour.refresh(4010.));
        logs::record(&paths, &row(1000));
        logs::record(&paths, &row(4100));
        assert!(hour.refresh(4020.));
        assert_eq!(hour.summary["started"]["count"], 1);
        assert!(hour.refresh(4100.));
        assert_eq!(hour.summary["started"]["count"], 2);
        assert!(!hour.refresh(4599.));
        assert_eq!(hour.summary, recent(&paths, 4599.));
        assert!(hour.refresh(4600.));
        assert_eq!(hour.summary["started"]["count"], 1);
        assert!(hour.refresh(4590.));
        assert_eq!(hour.summary["started"]["count"], 2);
        Ok(())
    }

    #[test]
    fn append_rotation_truncation_and_fallback_invalidate_both_logs() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = [dir.path().join("primary"), dir.path().join("backup")];
        let mut hour = RecentHour::new(&paths, false);
        let mut check = |count, limited| {
            assert!(hour.refresh(4100.));
            assert_eq!(hour.summary, recent(&paths, 4100.));
            assert_eq!(hour.summary["started"]["count"], count);
            assert_eq!(hour.summary["limited"], limited);
        };
        logs::record(&paths, &row(1000));
        check(1, false);
        logs::record(&paths, &row(1001));
        check(2, false);
        logs::record(&paths[1..], &row(1002));
        check(3, false);
        let replacement = dir.path().join("replacement");
        // Replace with another file of exactly the same length.
        fs::write(
            &replacement,
            format!("{}\n", row(1000)).replace("500", "999"),
        )?;
        assert_eq!(
            fs::metadata(&replacement)?.len(),
            fs::metadata(&paths[1])?.len()
        );
        fs::rename(&replacement, &paths[1])?;
        check(3, false);
        fs::write(&paths[0], b"{")?;
        check(1, true);
        fs::write(&paths[0], b"")?;
        check(1, false);
        fs::remove_file(&paths[1])?;
        check(0, false);
        symlink(&paths[0], &paths[1])?;
        check(0, true);
        check(0, true);
        fs::remove_file(&paths[1])?;
        check(0, false);
        Ok(())
    }

    #[test]
    fn dashboard_keeps_full_report_totals_and_partial_window_semantics() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = [dir.path().join("primary")];
        let mut hour = RecentHour::new(&paths, true);
        fs::write(&paths[0], vec![b'x'; TAIL as usize])?;
        let mut entry = row(1000);
        entry["exclusive_ms"] = json!(120);
        entry["lock_trace"] = json!({"id":1, "truncated":true, "spans":[]});
        logs::record(&paths, &entry); // Straddles the leading cutoff.
        logs::record(&paths, &entry);
        entry["run_ms"] = Value::Null;
        logs::record(&paths, &entry);
        for (now, limited) in [(4100., true), (4110., true), (4600., false)] {
            assert_eq!(hour.refresh(now), now != 4110.);
            let full = recent(&paths, now);
            assert_eq!(hour.summary["limited"], limited);
            for key in ["as_of", "limited", "started", "max_ms", "unstarted"] {
                assert_eq!(hour.summary[key], full[key]);
            }
            assert_eq!(hour.summary["waits"]["started"], full["waits"]["started"]);
            assert!(hour.summary.get("lock_contention").is_none());
            assert!(full["lock_contention"].is_object());
        }
        Ok(())
    }
}
