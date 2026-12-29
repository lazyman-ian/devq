//! Private local forecasts. Queue time never influences resource estimates.
use anyhow::{ensure, Result};
use serde_json::{json, Value as V};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

mod conflicts;
mod logs;
mod recent;
#[cfg(test)]
use recent::recent;
pub use recent::{RecentDay, RecentHour};
mod related;
pub use related::{fallback, related_keys};
mod startup;
pub use startup::{cold_start, scope_key, short_cpu_target};
mod review;
#[cfg(test)]
mod tests;
mod waits;

pub use logs::{log_paths, record};
pub use review::{latest_review, review_queue};

pub fn history_policy(adaptive: &V) -> Result<V> {
    let Some(cfg) = adaptive.get("history") else {
        return Ok(V::Null);
    };
    ensure!(
        cfg.is_object() && cfg.get("enabled").is_none_or(V::is_boolean),
        "history.enabled must be boolean"
    );
    ensure!(
        cfg.get("short_cpu_trial").is_none_or(V::is_boolean),
        "history.short_cpu_trial must be boolean"
    );
    for name in [
        "window",
        "days",
        "min_samples",
        "reserve_mib",
        "padding_pct",
        "cold_mib",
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
    row["exit_code"].as_i64() == Some(0) && observation(row, cfg, now)
}

fn observation(row: &V, cfg: &V, now: f64) -> bool {
    row["profile"].is_string()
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

// Historic traces can bound CPU demand only if every bin represents
// exactly one interval. Merged bins contain maxima, not average rates.
fn trace_floor(r: &V) -> Option<f64> {
    if r.get("cpu_seconds_tree").is_some() || r["partial_tree"] != false {
        return None;
    }
    let duration = r["run_ms"].as_f64()?;
    let mut total = 0.;
    for (start, end, rate) in intervals(r)? {
        total += (end - start) as f64 * rate as f64;
    }
    let floor = (total / duration).floor() / 1000.;
    (floor > number(&r["cpu_cores"]) + 0.001).then_some(floor)
}

fn intervals(r: &V) -> Option<Vec<(u64, u64, u64)>> {
    if r["partial_tree"] != false {
        return None;
    }
    let trace = r["usage_trace"].as_array()?;
    let samples = r["tree_samples"].as_u64()?;
    if trace.is_empty() || trace.len() > 32 || trace.len() as u64 > samples {
        return None;
    }
    let duration = r["run_ms"].as_f64()?;
    let mut last = 0;
    let merged = samples > trace.len() as u64;
    let totals = r["trace_cpu_ms"].as_array();
    if merged && totals.is_none_or(|v| v.len() != trace.len()) {
        return None;
    }
    let mut before = 0_u64;
    let mut bins = Vec::with_capacity(trace.len());
    for (i, bin) in trace.iter().enumerate() {
        let end = bin[0].as_u64()?;
        let rate = bin[1].as_u64()?;
        if end <= last || end as f64 > duration || rate > 4_096_000 {
            return None;
        }
        // Never treat a merged peak as an average.
        let rate = if merged {
            let t = totals?[i].as_u64()?;
            let mean = t.checked_sub(before)?.checked_mul(1000)? / (end - last);
            if mean > 4_096_000 {
                return None;
            }
            before = t;
            mean
        } else {
            rate
        };
        bins.push((last, end, rate));
        last = end;
    }
    Some(bins)
}

// Only learn timing from a complete trace with valid intervals for this exact
// invocation. Never execute, reorder or split parts of a shell command.
pub fn refine(forecast: &mut V, rows: &[V], key: &str, kind: &str, cfg: &V) {
    let last = rows.iter().rev().find(|r| r["profile"] == key);
    if let Some(row) = last.filter(|r| {
        forecast["demand_cores"].is_number()
            && forecast["retry_cores"].is_null()
            && r["sustained_cores"] == forecast["demand_cores"]
    }) {
        forecast["burst_workers"] = row["workers"].clone();
    }
    startup::scaling(forecast, rows, key);
    if matches!(
        kind,
        "compound" | "nested-suite" | "git-pre-commit" | "git-pre-push"
    ) {
        if let Some(bins) = last.and_then(intervals) {
            let high = (number(&forecast["cpu_cores"]) + 0.5) * 1000.;
            let phases: Vec<_> = bins
                .into_iter()
                .filter(|&(_, _, rate)| rate as f64 > high)
                .map(|(start, end, rate)| (start, end, rate.div_ceil(250)))
                .collect();
            if !phases.is_empty() {
                forecast["phases"] = json!(phases)
            }
        }
    }
    // Short jobs often finish before feedback can return their initial
    // claims. Require repeated, complete, consistent measurements. Never
    // lower the padded RSS bound or infer spare workers from siblings.
    let min = cfg["min_samples"].as_u64().unwrap() as usize;
    if rows.len() < 2 || rows.len() + 1 != min {
        return;
    }
    let peak = number(&forecast["peak_mib"]);
    let cpu = number(&forecast["cpu_cores"]);
    if !rows.iter().all(|r| {
        r["partial_tree"] == false
            && r["exit_code"] == 0
            && r["workers"].as_u64().is_some_and(|w| w > 0)
            && number(&r["run_ms"]) <= 4000.
            && number(&r["peak_mib"]) * 2. >= peak
            && (cpu - number(&r["cpu_cores"])).abs() <= 0.5
    }) {
        return;
    }
    let exact = rows.iter().all(|r| r["profile"] == key);
    let cold = cfg["cold_mib"].as_u64().unwrap();
    let floor = cold
        .div_ceil(if exact { 4 } else { 2 })
        .max(128)
        .max((peak * 2.).ceil() as u64)
        .min(cold);
    forecast["cold_floor_mib"] = json!(floor);
    if exact
        && rows.iter().all(|r| {
            r["workers"].as_u64().unwrap() > cpu.ceil().max(1.) as u64
                && r["sustained_cores"].as_f64().unwrap_or(0.) <= cpu.ceil().max(1.)
        })
    {
        forecast["spare_workers"] = json!(true);
    }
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

// Scope related invocations to one directory, tool and operation. Include
// the entry point for scripts so unrelated helpers never share a profile.
pub fn family_key(cwd: &Path, args: &[String], kind: &str, tool: &str) -> String {
    let prefix = match tool {
        "pre-commit" | "pre-push" => 0,
        "python-inline" | "python-module" | "wrapper" => args.len(),
        _ if args
            .first()
            .is_some_and(|s| matches!(s.rsplit('/').next(), Some("env" | "npx")))
            || args
                .get(1)
                .is_some_and(|s| matches!(s.as_str(), "-C" | "--dir" | "exec")) =>
        {
            args.len()
        }
        "node-script" | "python-script" | "shell"
            if args.get(1).is_some_and(|s| s.starts_with('-')) =>
        {
            args.len()
        }
        "package-other" if args.get(1).is_some_and(|s| s == "run") => 3,
        "shell" | "node-script" | "python-script" | "swift" | "go" | "git" | "make" | "ruby"
        | "xcrun" | "package-other" | "other" => 2,
        _ => 1,
    };
    let normalized = crate::commands::workload_group(args, tool);
    let group = profile_key(
        cwd,
        normalized
            .as_deref()
            .unwrap_or(&args[..prefix.min(args.len())]),
        &format!("family:{tool}:{kind}"),
    );
    format!("f:{group}")
}

#[derive(Default)]
pub struct Recent {
    pub rows: Vec<V>,
    pub daily: usize,
    pub shared: bool,
    pub demand: f64,
    pub retry: bool,
    pub last_failure: f64,
    pub prior: Vec<V>,
}

// Only the latest exact invocation can warn about work outside the worker
// limit. A failed attempt may raise a retry's CPU reservation briefly, but
// never supplies a success, a memory estimate or a worker ceiling.
fn excess(row: &V, now: f64) -> f64 {
    if row["partial_tree"] != false || number(&row["run_ms"]) < 1000. {
        return 0.;
    }
    let workers = row["workers"].as_u64().unwrap_or_default();
    let rate = match row["exit_code"].as_i64() {
        Some(0) => row["sustained_cores"].as_f64().unwrap_or_default(),
        Some(1..=125) if (0.0..=900.0).contains(&(now - finished(row))) => {
            number(&row["cpu_cores"])
        }
        _ => return 0.,
    };
    if workers > 0 && (workers as f64 + 0.5..=4096.).contains(&rate) {
        rate
    } else {
        0.
    }
}

#[cfg(test)]
fn recent_runs(
    paths: &[PathBuf],
    key: &str,
    cfg: &V,
    previous: Option<&str>,
    family: &str,
) -> Recent {
    scoped_runs(paths, key, cfg, previous, family, None)
}

pub fn scoped_runs(
    paths: &[PathBuf],
    key: &str,
    cfg: &V,
    previous: Option<&str>,
    family: &str,
    scope: Option<&str>,
) -> Recent {
    let now = crate::wall();
    let mut keys = vec![key, family];
    keys.extend(scope);
    if let Some(old) = previous.filter(|&old| !old.is_empty() && old != key) {
        keys.push(old);
    }
    let (_, saved) = review::read_review(paths, &keys);
    let daily: Vec<_> = saved
        .iter()
        .filter_map(|r| Some((r["profile"].as_str()?.to_owned(), r["queued_at"].as_f64()?)))
        .collect();
    let mut exact = Vec::new();
    let mut related = Vec::new();
    let mut prior = Vec::new();
    let mut latest = 0.;
    let mut demand = 0.;
    let mut retry = false;
    let mut last_failure = 0_f64;
    let trial = cfg["short_cpu_trial"] == true;
    let mut select = |r: V| {
        // Failed or signalled children can lack resource measurements. A
        // cancellation before launch says nothing about the workload.
        if trial
            && r["profile"] == key
            && r["run_ms"].is_number()
            && (r["exit_code"] != 0 || truthy(&r["signal"]))
        {
            last_failure =
                last_failure.max(r["finished_at"].as_f64().unwrap_or_else(|| finished(&r)));
        }
        if r["pressure_test"] == true || !observation(&r, cfg, now) {
            return;
        }
        if r["profile"] == key && finished(&r) >= latest && r["exit_code"].is_i64() {
            latest = finished(&r);
            demand = excess(&r, now);
            retry = r["exit_code"] != 0;
        }
        if r["exit_code"] != 0 {
            return;
        }
        if r["profile"] == key || r["profile"].as_str() == previous {
            exact.push(r);
        } else if r["family"] == family {
            related.push(r);
        } else if scope.is_some_and(|id| r["scope_key"] == id) && r["partial_tree"] == false {
            prior.push(r);
        }
    };
    for mut sample in saved {
        // The daily snapshot omits failures. Only a matching live record
        // (which wins in window's deduplication) may qualify for the trial.
        if trial && sample["profile"] == key {
            sample["review_only"] = json!(true);
        }
        select(sample);
    }
    let _ = logs::visit_rows(paths, &keys, select);
    let mut rows = window(exact, cfg);
    let min = cfg["min_samples"].as_u64().unwrap() as usize;
    let mut shared = false;
    if !related.is_empty() && rows.iter().filter(|r| r["partial_tree"] != true).count() < min {
        // Keep the exact observations even if newer siblings fill the window.
        let mut others = window(related, cfg);
        let space = cfg["window"].as_u64().unwrap() as usize - rows.len();
        others.drain(..others.len().saturating_sub(space));
        // Sparse evidence can raise a request immediately. The cold memory
        // floor and worker-cap guard still require complete measurements.
        if !others.is_empty() {
            shared = true;
            rows.extend(others);
            rows.sort_by(|a, b| finished(a).total_cmp(&finished(b)));
        }
    }
    // Apply the correction only after merging identical log and daily
    // measurements. Leave the raw metrics intact for deduplication.
    for row in &mut rows {
        if let Some(floor) = trace_floor(row).or_else(|| row["trace_floor"].as_f64()) {
            if floor > number(&row["cpu_cores"]) && floor <= 4096. {
                row["cpu_cores"] = json!(floor);
            }
        }
    }
    let count = rows
        .iter()
        .filter(|r| {
            daily
                .iter()
                .any(|(key, t)| r["profile"] == key.as_str() && number(&r["queued_at"]) == *t)
        })
        .count();
    Recent {
        prior: if rows.is_empty() {
            window(prior, cfg)
        } else {
            Vec::new()
        },
        rows,
        daily: count,
        shared,
        retry,
        last_failure,
        demand,
    }
}

pub fn predict(rows: &[V], cfg: &V, exact: Option<&str>) -> V {
    let Some(last) = rows.last() else {
        return json!({"samples":0});
    };
    // A full family window can hide a costly exact run below the P90.
    // Keep its observed demand as a floor while borrowing sibling history.
    let priority: Vec<_> = rows
        .iter()
        .filter(|r| exact.is_some_and(|id| r["profile"] == id))
        .collect();
    let upper = |key: &str| {
        let mut values: Vec<_> = rows.iter().map(|r| &r[key]).collect();
        let p90 = (9 * values.len()).div_ceil(10) - 1;
        let (_, selected, _) =
            values.select_nth_unstable_by(p90, |a, b| number(a).total_cmp(&number(b)));
        priority
            .iter()
            .map(|r| &r[key])
            .chain([&last[key]])
            .fold(
                *selected,
                |high, v| {
                    if number(v) >= number(high) {
                        v
                    } else {
                        high
                    }
                },
            )
    };
    let peak = upper("peak_mib");
    let seconds = number(upper("run_ms")) / 1000.;
    let seconds: f64 = format!("{seconds:.3}").parse().unwrap();
    let padded = (number(peak) * (1. + number(&cfg["padding_pct"]) / 100.)).ceil() as u64;
    json!({"samples":rows.len(), "complete": rows.iter().filter(|r| r["partial_tree"] != true).count(),
           "peak_mib":peak, "cpu_cores":upper("cpu_cores"), "seconds":seconds, "padded_mib":padded})
}

// A job that used its entire allocation may scale further on an idle host.
// Only infer a lower ceiling from runs that actually had spare workers.
pub fn worker_cap(rows: &[V], forecast: &V, cfg: &V) -> Option<usize> {
    let demand = (forecast["cpu_cores"].as_f64()?.ceil() as u64).max(1);
    let mut spare = 0;
    for row in rows.iter().filter(|r| r["partial_tree"] != true) {
        let Some(workers) = row["workers"].as_u64() else {
            continue;
        };
        if workers > demand {
            spare += 1;
        } else if number(&row["cpu_cores"]).ceil() >= demand as f64 {
            return None;
        }
    }
    (spare >= cfg["min_samples"].as_u64().unwrap() || forecast["spare_workers"] == true)
        .then_some(demand as usize)
}

pub fn request_size(forecast: &V, cfg: &V) -> u64 {
    let floor = if forecast["complete"].as_u64().unwrap_or(0) < cfg["min_samples"].as_u64().unwrap()
    {
        forecast["cold_floor_mib"]
            .as_u64()
            .unwrap_or_else(|| cfg["cold_mib"].as_u64().unwrap())
    } else {
        128
    };
    floor.max(forecast["padded_mib"].as_u64().unwrap_or(0))
}
