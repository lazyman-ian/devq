//! Lower-confidence priors for different checkouts or tools. No Git process,
//! repository commands, filenames or raw arguments in the timing log.
use super::{logs, measured, number, profile_key, review, scope_key, window, V};
use serde_json::json;
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

fn repository(cwd: &Path) -> Option<PathBuf> {
    for dir in cwd.ancestors().take(24) {
        let dot = dir.join(".git");
        let Ok(meta) = dot.symlink_metadata() else {
            continue;
        };
        let common = if meta.is_dir() {
            dot.canonicalize().ok()?
        } else if meta.is_file() && meta.len() <= 4096 {
            let mut buf = String::new();
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(dot)
                .ok()?
                .take(4097)
                .read_to_string(&mut buf)
                .ok()?;
            let gitdir = dir
                .join(buf.trim().strip_prefix("gitdir: ")?)
                .canonicalize()
                .ok()?;
            let parent = gitdir.parent()?;
            if !parent.ends_with("worktrees") {
                return None;
            }
            parent.parent()?.to_owned()
        } else {
            return None;
        };
        return Some(common.join(cwd.strip_prefix(dir).ok()?));
    }
    None
}

pub fn related_keys(cwd: &Path, args: &[String], kind: &str, tool: &str) -> V {
    let mut keys = json!({});
    let hook = matches!(tool, "pre-commit" | "pre-push");
    let fingerprint = |dir: &Path| {
        if hook {
            Some(profile_key(dir, &[], kind))
        } else {
            scope_key(dir, args, kind, tool).or_else(|| {
                // Keep literal directory changes, wrapper options, operators
                // and unknown parts of a compound in the digest.
                let group = crate::commands::workload_group(args, tool)?;
                Some(profile_key(dir, &group, &format!("chain:{tool}:{kind}")))
            })
        }
    };
    let known = matches!(
        tool,
        "jest"
            | "vitest"
            | "pytest"
            | "eslint"
            | "prettier"
            | "tsc"
            | "swiftlint"
            | "go"
            | "cargo"
            | "swift"
            | "ruff"
            | "node-test"
    );
    if !hook
        && !known
        && !matches!(tool, "shell" | "node-script" | "python-script")
        && !tool.starts_with("package-")
    {
        return keys;
    }
    if let Some(name) = repository(cwd).and_then(|dir| fingerprint(&dir)) {
        keys["repo_key"] = json!(format!(
            "r:{}",
            profile_key(Path::new(""), &[name], "repository")
        ));
    }
    if let Some(op) = fingerprint(Path::new("")).filter(|_| known || hook) {
        keys["tool_key"] = json!(format!(
            "t:{}",
            profile_key(Path::new(""), &[tool.to_owned(), op], kind)
        ));
    }
    keys
}

// Keep fallback lookups off the warm path. The two extra keys share one
// bounded scan. Tool-level evidence needs multiple independent targets.
pub fn fallback(
    paths: &[PathBuf],
    cfg: &V,
    keys: &V,
    tool: &str,
    kind: &str,
    forecast: &mut V,
) -> Option<&'static str> {
    let ids: Vec<_> = ["repo_key", "tool_key"]
        .iter()
        .filter_map(|k| keys[k].as_str())
        .collect();
    if ids.is_empty() {
        return None;
    }
    let (_, saved) = review::read_review(paths, &ids);
    let mut repo = Vec::new();
    let mut broad = Vec::new();
    let now = crate::wall();
    let retain = |buf: &mut Vec<V>, row: V| {
        buf.push(row);
        if buf.len() >= 2 * cfg["window"].as_u64().unwrap() as usize {
            *buf = window(std::mem::take(buf), cfg)
        }
    };
    let mut select = |mut r: V| {
        if !measured(&r, cfg, now) || r["partial_tree"] != false || r["pressure_test"] == true {
            return;
        }
        // Drop trace arrays before buffering the bounded cold-start window.
        if let Some(map) = r.as_object_mut() {
            map.remove("usage_trace");
            map.remove("trace_cpu_ms");
        }
        if keys["repo_key"].is_string() && r["repo_key"] == keys["repo_key"] {
            retain(&mut repo, r.clone())
        }
        if keys["tool_key"].is_string()
            && (r["tool_key"] == keys["tool_key"]
                || (r["tool"] == tool && r["kind"] == kind && r.get("tool_key").is_none()))
        {
            retain(&mut broad, r)
        }
    };
    saved.into_iter().for_each(&mut select);
    let legacy = format!(r#""tool":"{tool}""#);
    let mut needles = ids;
    if keys["tool_key"].is_string()
        && matches!(
            tool,
            "pre-commit"
                | "pre-push"
                | "jest"
                | "vitest"
                | "eslint"
                | "tsc"
                | "prettier"
                | "pytest"
        )
    {
        needles.push(&legacy)
    }
    let _ = logs::visit_rows(paths, &needles, select);
    for (source, raw, min) in [("repository", repo, 2usize), ("tool", broad, 5)] {
        let rows = window(raw, cfg);
        let count = rows.len();
        if count < min.max(cfg["min_samples"].as_u64().unwrap() as usize) {
            continue;
        }
        let targets: std::collections::HashSet<_> =
            rows.iter().filter_map(|r| r["profile"].as_str()).collect();
        if targets.len() < if source == "tool" { 3 } else { 2 } {
            continue;
        }
        let mut peaks: Vec<_> = rows
            .iter()
            .map(|r| number(&r["peak_mib"]).ceil() as u64)
            .collect();
        peaks.sort_unstable();
        let cold = cfg["cold_mib"].as_u64().unwrap();
        let max = peaks[count - 1];
        let p90 = peaks[(count * 9).div_ceil(10) - 1];
        let local = source == "repository";
        let floor = if max <= cold / 2 && max <= peaks[0].saturating_mul(if local { 4 } else { 2 })
        {
            (if local {
                cold.div_ceil(2)
            } else {
                cold - cold / 4
            })
            .max(128)
            .max(max * 2)
            .min(cold)
        } else if p90 > cold && peaks.iter().filter(|&&p| p > cold).count() >= 2 {
            p90.min(if local { cold * 2 } else { cold + cold / 2 })
        } else {
            continue;
        };
        if floor == cold {
            continue;
        }
        forecast["cold_floor_mib"] = json!(floor);
        forecast["prior_samples"] = json!(count);
        forecast["prior_source"] = json!(source);
        // Native threads can exceed the worker limit. Protect a *repeated*
        // excess at the repository tier only, never impose a worker ceiling.
        if local
            && rows.iter().all(|r| {
                number(&r["run_ms"]) >= 1000.
                    && number(&r["cpu_cores"]) > number(&r["workers"]) + 0.5
            })
        {
            let lower = rows
                .iter()
                .map(|r| number(&r["cpu_cores"]))
                .fold(f64::INFINITY, f64::min);
            forecast["demand_cores"] = json!(lower);
        }
        return Some(if local {
            "repository-history"
        } else {
            "tool-history"
        });
    }
    None
}
