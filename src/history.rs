//! Compatible with the existing private dev-limit logs and daily SQLite snapshots.
//! Only exact command digests cross worktrees. Queue time never influences resource votes.
use anyhow::{ensure, Result};
use serde_json::{json, Value as V};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

mod logs;
mod review;
#[cfg(test)]
mod tests;

pub use logs::{log_paths, record};
pub use review::{latest_review, review_path, review_queue};

pub fn history_policy(adaptive: &V) -> Result<V> {
    let Some(cfg) = adaptive.get("history") else {
        return Ok(V::Null);
    };
    ensure!(
        cfg.is_object() && cfg.get("enabled").is_none_or(V::is_boolean),
        "history.enabled must be boolean"
    );
    if cfg["enabled"] != true {
        return Ok(V::Null);
    }
    ensure!(
        cfg.get("recheck_seconds")
            .is_none_or(|x| x.as_u64().is_some_and(|n| n <= 60)),
        "invalid history.recheck_seconds"
    );
    for name in [
        "window",
        "days",
        "min_samples",
        "reserve_mib",
        "padding_pct",
        "cold_light_mib",
        "cold_heavy_mib",
        "swap_burst_mib",
        "swap_hold_seconds",
    ] {
        ensure!(
            cfg[name]
                .as_u64()
                .is_some_and(|n| (1..=1_000_000).contains(&n)),
            "invalid history.{name}"
        );
    }
    let min = cfg["min_samples"].as_u64().unwrap();
    let window = cfg["window"].as_u64().unwrap();
    ensure!(
        2 <= min && min <= window && window <= 100 && cfg["padding_pct"].as_u64().unwrap() <= 100,
        "invalid history sample window or padding"
    );
    for unit in ["mib", "seconds", "cores"] {
        let lo = number(&cfg[format!("light_{unit}")]);
        let hi = number(&cfg[format!("heavy_{unit}")]);
        ensure!(
            0.0 < lo && lo < hi && hi < 1e7,
            "invalid history thresholds for {unit}"
        );
    }
    Ok(cfg.clone())
}

pub fn profile_key(cwd: &Path, args: &[String], kind: &str) -> String {
    // Python's compact json.dumps defaults to ensure_ascii=True, including DEL.
    // serde_json does the JSON escapes. Encode non-ASCII scalars as UTF-16 units,
    // including both halves of a surrogate pair for supplementary characters.
    let json = serde_json::to_string(&("usage-v1", cwd.to_string_lossy(), kind, args))
        .expect("a tuple of strings is serializable");
    // Preserve Python surrogateescape digests for raw Unix bytes. A literal
    // backslash in user text is always doubled in JSON, so keep pairs intact.
    let json = if args.iter().any(|s| s.contains('\0')) {
        json.split(r"\\")
            .map(|s| s.replace(r"\u0000", r"\udc"))
            .collect::<Vec<_>>()
            .join(r"\\")
    } else {
        json
    };
    if json.as_bytes().iter().all(|&c| c < 0x7f) {
        return format!("{:x}", Sha256::digest(json.as_bytes()));
    }
    let mut ascii = String::with_capacity(json.len());
    for unit in json.encode_utf16() {
        if unit < 0x7f {
            ascii.push(unit as u8 as char);
        } else {
            write!(ascii, "\\u{unit:04x}").unwrap();
        }
    }
    format!("{:x}", Sha256::digest(ascii.as_bytes()))
}

// Missing/non-numeric values fail ordered comparisons. Validate before learning.
fn number(x: &V) -> f64 {
    x.as_f64().unwrap_or(f64::NAN)
}

fn truthy(x: &V) -> bool {
    match x {
        V::Null => false,
        V::Bool(b) => *b,
        V::Number(n) => n.as_f64() != Some(0.0),
        V::String(s) => !s.is_empty(),
        V::Array(a) => !a.is_empty(),
        V::Object(o) => !o.is_empty(),
    }
}

fn wait_ms(row: &V) -> f64 {
    row.get("wait_ms").map_or(0., number)
}

pub fn measured(row: &V, cfg: &V, now: f64) -> bool {
    row["profile"].is_string()
        && row["exit_code"].as_i64() == Some(0)
        && !truthy(&row["signal"])
        && ["queued_at", "peak_mib", "cpu_cores", "run_ms"]
            .iter()
            .all(|k| (0.0..1e13).contains(&number(&row[*k])))
        && (0.0..1e12).contains(&wait_ms(row))
        && row.get("partial_tree").is_none_or(V::is_boolean)
        && number(&row["peak_mib"]) > 0.
        && number(&row["run_ms"]) > 0.
        && (0.0..=number(&cfg["days"]) * 86400.).contains(&(now - number(&row["queued_at"])))
}

fn finished(row: &V) -> f64 {
    number(&row["queued_at"]) + (number(&row["run_ms"]) + wait_ms(row)) / 1000.
}

// Preserve the first insertion order for ties, but prefer the last version
// of each measurement. Store the CPU and timestamp as exact IEEE bit patterns.
fn window(rows: Vec<V>, cfg: &V) -> Vec<V> {
    let size = cfg["window"].as_u64().unwrap() as usize;
    let mut unique = Vec::with_capacity(rows.len());
    let mut seen = HashMap::with_capacity(rows.len());
    for row in rows {
        let metrics = [
            number(&row["queued_at"]),
            wait_ms(&row),
            number(&row["run_ms"]),
            number(&row["peak_mib"]),
            number(&row["cpu_cores"]),
        ]
        .map(|n| if n == 0.0 { 0 } else { n.to_bits() });
        let key = (row["profile"].as_str().unwrap().to_owned(), metrics);
        let index = *seen.entry(key).or_insert(unique.len());
        if index == unique.len() {
            unique.push(row);
        } else {
            unique[index] = row;
        }
    }
    unique.sort_by(|a, b| finished(a).total_cmp(&finished(b)));
    unique.drain(..unique.len().saturating_sub(size));
    unique
}

pub fn recent_runs(
    paths: &[PathBuf],
    key: &str,
    cfg: &V,
    previous: Option<&str>,
) -> (Vec<V>, usize) {
    let now = crate::wall();
    let mut keys = vec![key];
    if let Some(old) = previous.filter(|&old| !old.is_empty() && old != key) {
        keys.push(old);
    }
    let (_, saved) = review::read_review(paths, &keys);
    let daily: Vec<_> = saved
        .iter()
        .filter_map(|r| Some((r["profile"].as_str()?.to_owned(), r["queued_at"].as_f64()?)))
        .collect();
    let mut rows = Vec::new();
    let mut select = |r: V| {
        if r["profile"].as_str().is_some_and(|p| keys.contains(&p)) && measured(&r, cfg, now) {
            rows.push(r);
        }
    };
    saved.into_iter().for_each(&mut select);
    // A missing or inaccessible live log must not prevent a launch.
    let _ = logs::visit_rows(paths, &keys, select);
    let rows = window(rows, cfg);
    let count = rows
        .iter()
        .filter(|r| {
            daily
                .iter()
                .any(|(key, t)| r["profile"] == key.as_str() && number(&r["queued_at"]) == *t)
        })
        .count();
    (rows, count)
}

pub fn vote(rows: &[V], cfg: &V) -> Option<&'static str> {
    let min = cfg["min_samples"].as_u64().unwrap() as usize;
    let recent = &rows[rows.len().saturating_sub(min)..];
    for r in recent.iter().rev() {
        if number(&r["peak_mib"]) >= number(&cfg["heavy_mib"]) {
            return Some("history-mib");
        }
        if number(&r["cpu_cores"]) >= number(&cfg["heavy_cores"]) {
            return Some("history-cores");
        }
        if number(&r["run_ms"]) >= 1000. * number(&cfg["heavy_seconds"]) {
            return Some("history-seconds");
        }
    }
    if recent.len() < min || recent.iter().any(|r| r["partial_tree"] == true) {
        return None;
    }
    let small = recent
        .iter()
        .filter(|r| {
            number(&r["peak_mib"]) <= number(&cfg["light_mib"])
                && number(&r["cpu_cores"]) <= number(&cfg["light_cores"])
                && number(&r["run_ms"]) <= 1000. * number(&cfg["light_seconds"])
        })
        .count();
    if small == min {
        Some("history-small")
    } else if small == 0 {
        Some("history-sustained")
    } else {
        None
    }
}

pub fn predict(rows: &[V], cfg: &V) -> V {
    let Some(last) = rows.last() else {
        return json!({"samples":0});
    };
    let upper = |key: &str| {
        let mut values: Vec<_> = rows.iter().map(|r| &r[key]).collect();
        let p90 = (9 * values.len()).div_ceil(10) - 1;
        let (_, selected, _) =
            values.select_nth_unstable_by(p90, |a, b| number(a).total_cmp(&number(b)));
        if number(&last[key]) >= number(selected) {
            &last[key]
        } else {
            *selected
        }
    };
    let peak = upper("peak_mib");
    let seconds = number(upper("run_ms")) / 1000.;
    let seconds: f64 = format!("{seconds:.3}").parse().unwrap();
    let padded = (number(peak) * (1. + number(&cfg["padding_pct"]) / 100.)).ceil() as u64;
    json!({"samples":rows.len(), "complete": rows.iter().filter(|r| r["partial_tree"] != true).count(),
           "peak_mib":peak, "cpu_cores":upper("cpu_cores"), "seconds":seconds, "padded_mib":padded})
}

pub fn request_size(forecast: &V, cfg: &V, lane: &str) -> u64 {
    let floor = if forecast["complete"].as_u64().unwrap_or(0) < cfg["min_samples"].as_u64().unwrap()
    {
        cfg[if lane == "heavy" {
            "cold_heavy_mib"
        } else {
            "cold_light_mib"
        }]
        .as_u64()
        .unwrap()
    } else {
        128
    };
    floor.max(forecast["padded_mib"].as_u64().unwrap_or(0))
}

pub fn learned_lane(
    args: &[String],
    kind: &str,
    lane: &str,
    reason: &str,
    mode: Option<&str>,
    rows: &[V],
    cfg: &V,
) -> (String, String) {
    if !rows.is_empty() && mode != Some("--heavy") {
        match vote(rows, cfg) {
            Some("history-small") => {
                if lane == "heavy" && crate::commands::can_demote(args, kind) {
                    return ("light".into(), "history-small".into());
                }
            }
            Some(choice) if lane == "light" => return ("heavy".into(), choice.into()),
            _ => {}
        }
    }
    (lane.into(), reason.into())
}
