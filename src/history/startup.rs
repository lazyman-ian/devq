//! Weaker evidence for a previously unseen target. Scope it to the
//! directory, launcher and operation. Never export its worker count.
use super::{number, profile_key, V};
use serde_json::json;
use std::path::Path;

pub fn scope_key(cwd: &Path, args: &[String], kind: &str, tool: &str) -> Option<String> {
    let name = Path::new(args.first()?).file_name()?.to_str()?;
    // Keep script names and directory switches isolated.
    // Recognize package launchers without interpreting env overrides.
    let inner = match name {
        "pnpm" | "npm" | "yarn" | "bun" if args.get(1).is_some_and(|s| s == "exec") => 2,
        "npx" => 1,
        _ => 0,
    };
    if inner > 0 {
        let index = inner
            + usize::from(
                args.get(inner)
                    .is_some_and(|s| matches!(s.as_str(), "--" | "-y" | "--yes")),
            );
        let target = args.get(index..)?;
        if !matches!(
            target.first()?.as_str(),
            "jest" | "vitest" | "eslint" | "prettier" | "tsc"
        ) {
            return None;
        }
        return scope_key(cwd, target, kind, tool);
    }
    let n = match name {
        "jest" | "vitest" | "pytest" | "eslint" | "prettier" | "tsc" | "swiftlint" => 1,
        "go" | "swift" | "cargo" | "ruff"
            if args.get(1).is_some_and(|v| {
                matches!(v.as_str(), "build" | "test" | "check" | "clippy" | "vet")
            }) =>
        {
            2
        }
        "pnpm" | "npm" | "yarn" | "bun" if tool.starts_with("package-") => {
            if args.get(1)?.starts_with('-') {
                return None;
            }
            if args[1] == "run" {
                3
            } else {
                2
            }
        }
        "node" if args.get(1)?.as_str() == "--test" => 2,
        "node" | "python" | "python3" | "bash" | "sh" if !args.get(1)?.starts_with('-') => 2,
        _ => return None,
    };
    if args.iter().skip(n).any(|v| {
        matches!(v.as_str(), "-C" | "--cwd" | "--dir" | "--root")
            || v.starts_with("--cwd=")
            || v.starts_with("--root=")
            || v.starts_with("--dir=")
    }) {
        return None;
    }
    let kind = match kind {
        "single-test" | "small-tests" => "bounded-tests",
        "single-check" | "small-checks" => "bounded-checks",
        other => other,
    };
    Some(format!(
        "s:{}",
        profile_key(cwd, args.get(..n)?, &format!("startup:{tool}:{kind}"))
    ))
}

pub fn cold_start(f: &mut V, rows: &[V], cfg: &V) -> bool {
    if rows.len() < (cfg["min_samples"].as_u64().unwrap() as usize).max(3)
        || rows
            .iter()
            .any(|r| r["partial_tree"] != false || r["exit_code"] != 0)
    {
        return false;
    }
    if !rows.iter().any(|r| r["profile"] != rows[0]["profile"]) {
        return false;
    }
    let cold = cfg["cold_mib"].as_u64().unwrap();
    let mut peaks: Vec<_> = rows
        .iter()
        .map(|r| number(&r["peak_mib"]).ceil() as u64)
        .collect();
    peaks.sort_unstable();
    let peak = peaks[peaks.len() - 1];
    let p90 = peaks[(peaks.len() * 9).div_ceil(10) - 1];
    let floor = if peak <= peaks[0].saturating_mul(3) && peak <= cold / 2 {
        cold.div_ceil(4)
            .max(128)
            .max(peak.saturating_mul(2))
            .min(cold)
    } else if p90 > cold {
        p90.min(cold.saturating_mul(2))
    } else {
        return false;
    };
    f["prior_samples"] = json!(rows.len());
    f["cold_floor_mib"] = json!(floor);
    true
}

// Evidence for a one-core reduction of the live CPU threshold only.
// Keep a full reservation. A fixed allowance of one outlier would make
// the P90 fall below the trial threshold for windows of ten or more.
pub fn short_cpu_target(
    rows: &[V],
    key: &str,
    forecast: &V,
    minimum: usize,
    last_failure: f64,
) -> Option<usize> {
    if rows.len() < minimum.max(6)
        || [
            "retry_cores",
            "scaled_workers",
            "native_parallelism",
            "demand_cores",
        ]
        .iter()
        .any(|k| !forecast[*k].is_null())
    {
        return None;
    }
    let original = forecast["cpu_cores"].as_f64()?.ceil();
    if !(3.0..=4096.0).contains(&original) {
        return None;
    }
    let target = original - 1.;
    let mut exceptions = rows.len() / 5;
    let (mut shortest, mut longest) = (10000_u64, 0_u64);
    for (i, row) in rows.iter().rev().enumerate() {
        let ms = row["run_ms"].as_u64()?;
        let sustained = row["sustained_cores"].as_f64()?;
        let mean = row["cpu_cores"].as_f64()?;
        if row["profile"] != key
            || row["review_only"] == true
            || row["exit_code"] != 0
            || row["partial_tree"] != false
            || row["queued_at"].as_f64()? <= last_failure
            || row["workers"].as_u64()? == 0
            || !(1000..=10000).contains(&ms)
            || sustained <= 0.
            || mean <= 0.
        {
            return None;
        }
        shortest = shortest.min(ms);
        longest = longest.max(ms);
        if mean > target || sustained > target {
            if exceptions == 0 || i < 2 {
                return None;
            }
            exceptions -= 1;
        }
    }
    (longest <= shortest * 2).then_some(target as usize)
}

// Infer a lower operating point only from actual worker settings. Keep
// opaque tools' measured native CPU consumption independent of this cap.
pub(super) fn scaling(f: &mut V, rows: &[V], key: &str) {
    if f["retry_cores"].is_number() {
        return;
    }
    let points: Vec<_> = rows
        .iter()
        .filter(|r| {
            r["profile"] == key
                && r["partial_tree"] == false
                && r["exit_code"] == 0
                && number(&r["run_ms"]) >= 1000.
                && r["workers"].as_u64().is_some_and(|n| n > 0)
        })
        .collect();
    // If the tool consistently spawns native threads, reserve for the
    // observed sustained demand even if its most recent run was quiet.
    let mut excess: Vec<_> = points
        .iter()
        .filter_map(|r| {
            let sustained = number(&r["sustained_cores"]);
            (sustained > number(&r["workers"]) + 0.5 && sustained <= 4096.).then_some(sustained)
        })
        .collect();
    if excess.len() >= 2 && excess.len() * 2 > points.len() {
        excess.sort_unstable_by(f64::total_cmp);
        let typical = excess[(excess.len() - 1) / 2];
        if typical
            > f["demand_cores"]
                .as_f64()
                .unwrap_or_default()
                .max(number(&f["cpu_cores"]))
        {
            f["demand_cores"] = json!(typical);
        }
        f["native_parallelism"] = json!(true);
    }
    // Lift only the proportional RAM cap, never a pressure limit or
    // a worker ceiling. Require a repeated, affordable operating point.
    if points.len() >= 2
        && f["native_parallelism"] != true
        && points.len() == rows.len()
        && points.iter().all(|r| {
            number(&r["cpu_cores"]) <= number(&r["workers"]) + 0.5
                && number(&r["peak_mib"]) * 3. >= number(&f["peak_mib"])
                && number(&r["peak_mib"]) <= number(&f["peak_mib"])
        })
    {
        let mut workers: Vec<_> = points
            .iter()
            .map(|r| r["workers"].as_u64().unwrap())
            .collect();
        workers.sort_unstable();
        f["memory_workers"] = json!(workers[workers.len() - 2]);
    }
    if points.len() < 3 {
        return;
    }
    let low = *points.iter().min_by_key(|r| r["workers"].as_u64()).unwrap();
    let high = *points.iter().max_by_key(|r| r["workers"].as_u64()).unwrap();
    let lo = number(&low["workers"]);
    let hi = number(&high["workers"]);
    if hi < lo + 1. {
        return;
    }
    let rate = number(&low["cpu_cores"]);
    let max_rate = number(&high["cpu_cores"]);
    if rate > lo + 0.5
        && points.iter().all(|r| {
            (number(&r["cpu_cores"]) - rate).abs() <= rate * 0.15
                && (number(&r["run_ms"]) - number(&low["run_ms"])).abs()
                    <= number(&low["run_ms"]) * 0.2
        })
    {
        f["observed_worker_limit"] = low["workers"].clone();
    } else if max_rate - rate >= (hi - lo) * 0.5
        && points.iter().all(|r| {
            number(&r["cpu_cores"]) <= number(&r["workers"]) + 0.25
                && r["sustained_cores"].as_f64().unwrap_or(0.) <= number(&r["workers"]) + 0.5
                && number(&r["run_ms"]) <= number(&high["run_ms"]) * hi / lo * 1.5
        })
        && f["demand_cores"].is_null()
    {
        f["scaled_workers"] = low["workers"].clone();
    }
}
