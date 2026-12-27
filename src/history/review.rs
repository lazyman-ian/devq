use super::{logs, measured, number, truthy, window};
use anyhow::{ensure, Result};
use chrono::{Local, TimeZone};
use rusqlite::{params, params_from_iter, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value as V};
use std::collections::HashMap;
use std::fmt::Write;
use std::fs::{self, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub fn review_path(paths: &[PathBuf]) -> PathBuf {
    paths[0].with_file_name("queue-review.sqlite")
}

// An old snapshot remains valid for existing readers through atomic replacement.
// URI-escape the path so a literal '?' or '#' cannot change SQLite's options.
fn open_snapshot(path: &Path) -> Result<Connection> {
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "not a regular snapshot"
    );
    let abs = path
        .parent()
        .unwrap()
        .canonicalize()?
        .join(path.file_name().unwrap());
    let mut uri = String::from("file:");
    for &c in abs.as_os_str().as_bytes() {
        if c.is_ascii_alphanumeric() || b"/._-".contains(&c) {
            uri.push(c as char);
        } else {
            write!(uri, "%{c:02X}").unwrap();
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    Ok(Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

pub fn latest_review(paths: &[PathBuf]) -> V {
    let read = || -> Result<V> {
        let db = open_snapshot(&review_path(paths))?;
        let body: Option<String> = db
            .query_row(
                "SELECT body FROM reports ORDER BY day DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match body {
            Some(s) => serde_json::from_str(&s)?,
            None => V::Null,
        })
    };
    read().unwrap_or_default()
}

pub(super) fn read_review(paths: &[PathBuf], keys: &[&str]) -> (Vec<V>, Vec<V>) {
    let read = || -> Result<(Vec<V>, Vec<V>)> {
        let db = open_snapshot(&review_path(paths))?;
        let mut reports = Vec::new();
        let mut samples = Vec::new();
        if keys.is_empty() {
            let mut statement = db.prepare("SELECT body FROM reports ORDER BY day")?;
            let mut result = statement.query([])?;
            while let Some(row) = result.next()? {
                let report: V = serde_json::from_str(&row.get::<_, String>(0)?)?;
                ensure!(report["date"].is_string(), "malformed report date");
                reports.push(report);
            }
        }
        let sql = match keys.len() {
            0 => "SELECT samples FROM profiles WHERE length(digest)=64",
            1 => "SELECT samples FROM profiles WHERE digest=?",
            2 => "SELECT samples FROM profiles WHERE digest IN (?,?)",
            3 => "SELECT samples FROM profiles WHERE digest IN (?,?,?)",
            _ => "SELECT samples FROM profiles WHERE digest IN (?,?,?,?)",
        };
        let mut statement = db.prepare(sql)?;
        let mut result = statement.query(params_from_iter(keys))?;
        while let Some(row) = result.next()? {
            samples.extend(serde_json::from_str::<Vec<V>>(&row.get::<_, String>(0)?)?);
        }
        Ok((reports, samples))
    };
    // If the DB is missing or damaged, keep using the primary and fallback logs.
    read().unwrap_or_default()
}

fn valid_key(row: &V) -> bool {
    row["profile"].as_str().is_some_and(|key| {
        key.len() == 64
            && key
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub(super) fn wait_summary(mut waits: Vec<V>) -> V {
    waits.sort_by(|a, b| number(a).total_cmp(&number(b)));
    let n = waits.len();
    json!({
        "count":n,
        "total_ms":waits.iter().map(number).sum::<f64>() as u64,
        "over_60s":waits.iter().filter(|w| number(w)>60000.).count(),
        "over_300s":waits.iter().filter(|w| number(w)>300000.).count(),
        "p50_ms":waits.get(n.saturating_sub(1)/2),
        "p95_ms":waits.get((95*n).div_ceil(100).saturating_sub(1))
    })
}

#[derive(Default)]
struct Counts {
    pool: Vec<V>,
    started: Vec<V>,
    after_locks: Vec<V>,
    locks: u64,
    fairness: u64,
    backfills: usize,
    unstarted: Vec<V>,
    excluded: usize,
}

impl Counts {
    fn observe(&mut self, r: &V, valid: bool, now: f64) {
        let queued = number(&r["queued_at"]);
        let wait = number(&r["wait_ms"]);
        let run = if truthy(&r["run_ms"]) {
            number(&r["run_ms"])
        } else {
            0.
        };
        if !(0.0..=now).contains(&queued)
            || !(0.0..1e12).contains(&wait)
            || !(0.0..1e13).contains(&run)
        {
            return;
        }
        let end = queued + (run + wait) / 1000.;
        if end <= now - 86400. || end > now + 1. {
            return;
        }
        self.pool.push(r["wait_ms"].clone());
        if r["run_ms"].is_null() {
            self.unstarted.push(r["wait_ms"].clone())
        } else {
            self.started.push(r["wait_ms"].clone());
            let lock = r["exclusive_ms"].as_u64().unwrap_or(0).min(wait as u64);
            self.after_locks.push(json!(wait as u64 - lock));
            self.locks = self.locks.saturating_add(lock);
            self.fairness = self
                .fairness
                .saturating_add(r["fairness_ms"].as_u64().unwrap_or(0));
            self.backfills += usize::from(r["backfill"] == true);
        }
        self.excluded += (!valid) as usize;
    }
}

type Groups = HashMap<String, Vec<V>>;

fn save_sample(groups: &mut Groups, mut r: V) {
    // Use an allow-list even when rebuilding from a previous snapshot. Never
    // persist argv, project names, paths, output or free-form event fields.
    if let Some(floor) = super::trace_floor(&r) {
        r["trace_floor"] = json!(floor);
    }
    if r["pressure_test"] == true {
        return;
    }
    let valid_family = r["family"]
        .as_str()
        .and_then(|s| s.strip_prefix("f:"))
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    r.as_object_mut().unwrap().retain(|k, v| {
        if matches!(k.as_str(), "trace_floor" | "sustained_cores") {
            return v.as_f64().is_some_and(|n| (0.0..=4096.).contains(&n));
        }
        if matches!(k.as_str(), "scope_key" | "repo_key" | "tool_key") {
            return v
                .as_str()
                .and_then(|s| {
                    s.strip_prefix(match k.as_str() {
                        "repo_key" => "r:",
                        "tool_key" => "t:",
                        _ => "s:",
                    })
                })
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        if k == "family" {
            return valid_family;
        }
        matches!(
            k.as_str(),
            "profile"
                | "queued_at"
                | "run_ms"
                | "wait_ms"
                | "peak_mib"
                | "cpu_cores"
                | "workers"
                | "partial_tree"
                | "exit_code"
        )
    });
    groups
        .entry(r["profile"].as_str().unwrap().to_owned())
        .or_default()
        .push(r);
}

fn persist(path: &Path, reports: &[V], groups: &Groups) -> Result<()> {
    // tempfile creates a private 0600 file in the target directory.
    let tmp = tempfile::Builder::new()
        .prefix(".review-")
        .tempfile_in(path.parent().unwrap())?;
    let mut db = Connection::open(tmp.path())?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE reports(day TEXT PRIMARY KEY, body TEXT);
                      CREATE TABLE profiles(digest TEXT PRIMARY KEY, samples TEXT);",
    )?;
    {
        let mut insert = tx.prepare("INSERT INTO reports VALUES(?,?)")?;
        for report in &reports[reports.len().saturating_sub(90)..] {
            insert.execute(params![
                report["date"].as_str().unwrap(),
                report.to_string()
            ])?;
        }
        let mut insert = tx.prepare("INSERT INTO profiles VALUES(?,?)")?;
        for (digest, group) in groups {
            insert.execute(params![digest, serde_json::to_string(group)?])?;
        }
    }
    tx.commit()?;
    db.close().map_err(|(_, err)| err)?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub fn review_queue(paths: &[PathBuf], cfg: &V) -> Result<V> {
    review_at(paths, cfg, crate::wall())
}

pub(super) fn review_at(paths: &[PathBuf], cfg: &V, now: f64) -> Result<V> {
    if cfg.is_null() || cfg.get("enabled") == Some(&V::Bool(false)) {
        return Ok(json!({"disabled":true}));
    }
    let day = Local
        .timestamp_opt(now.floor() as i64, 0)
        .single()
        .ok_or_else(|| anyhow::anyhow!("invalid review time"))?
        .format("%Y-%m-%d")
        .to_string();
    let path = review_path(paths);
    logs::private_dir(path.parent().unwrap())?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("lock"))?;
    // SAFETY: lock is live for this whole operation and dropped at scope exit.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let (mut reports, saved) = read_review(paths, &[]);
    if let Some(last) = reports.last_mut() {
        if last["date"].as_str().unwrap() >= day.as_str() {
            last["already_checked"] = json!(true);
            return Ok(last.take());
        }
    }
    let mut groups = Groups::new();
    let mut counts = Counts::default();
    for sample in saved {
        if valid_key(&sample) && measured(&sample, cfg, now) {
            save_sample(&mut groups, sample);
        }
    }
    logs::visit_rows(paths, &[], |row| {
        let valid = valid_key(&row) && measured(&row, cfg, now);
        counts.observe(&row, valid, now);
        if valid {
            save_sample(&mut groups, row);
        }
    })?;
    let mut total = 0;
    for group in groups.values_mut() {
        *group = window(std::mem::take(group), cfg);
        total += group.len();
    }
    let summary = json!({"date":day,"last_24h":{"pool":wait_summary(counts.pool),"started":wait_summary(counts.started),"unstarted":wait_summary(counts.unstarted),
        "started_after_locks":wait_summary(counts.after_locks),"started_lock_ms":counts.locks,
        "started_fairness_ms":counts.fairness,"started_backfills":counts.backfills},
               "excluded_24h":counts.excluded,"profiles":groups.len(),"samples":total});
    // Index one bounded family window for cold starts. The next daily
    // pass rebuilds this index from exact profiles only.
    let mut families = Groups::new();
    for row in groups.values().flatten() {
        for key in ["family", "scope_key", "repo_key", "tool_key"]
            .iter()
            .filter_map(|&field| row[field].as_str())
        {
            families
                .entry(key.to_owned())
                .or_default()
                .push(row.clone());
        }
    }
    for (key, rows) in families {
        groups.insert(key, window(rows, cfg));
    }
    reports.push(summary.clone());
    persist(&path, &reports, &groups)?;
    Ok(summary)
}
