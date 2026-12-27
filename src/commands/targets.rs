//! Identify literal targets for worker flags and command-specific resource history.
use super::{
    basename, first, has, hook, node_entry, python_args, skip_assignments, INTEGRATION_TARGET,
};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

fn read_small(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    fs::read(path).ok()
}

fn plain_jest_script(cwd: &Path) -> bool {
    let Some(data) = read_small(&cwd.join("package.json"), 1024 * 1024) else {
        return false;
    };
    let Ok(package) = serde_json::from_slice::<Value>(&data) else {
        return false;
    };
    let scripts = &package["scripts"];
    scripts["test"] == "jest"
        && scripts.get("pretest").is_none()
        && scripts.get("posttest").is_none()
}

pub(super) fn reviewed_helper(cwd: &Path, args: &[String], policy: &Value) -> bool {
    let script = first(args);
    if script.starts_with('-') || !script.ends_with(".py") {
        return false;
    }
    let Some(rules) = policy["reviewed_python"].as_array() else {
        return false;
    };
    for rule in rules {
        if rule["file"] == basename(script)
            && rule["args"].as_array().is_some_and(|params| {
                params
                    .iter()
                    .map(Value::as_str)
                    .eq(args[1..].iter().map(|a| Some(a.as_str())))
            })
        {
            let Some(bytes) = read_small(&cwd.join(script), 256 * 1024) else {
                return false;
            };
            return rule["sha256"] == format!("{:x}", Sha256::digest(bytes));
        }
    }
    false
}

fn unittest(args: &[String], cwd: &Path) -> Option<&'static str> {
    static TEST_NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:test_\w+|\w+_test)\.py$").unwrap());
    let mut count = 0;
    for arg in args {
        if matches!(
            arg.as_str(),
            "-v" | "-q" | "--verbose" | "--quiet" | "-f" | "--failfast"
        ) {
            continue;
        }
        if arg.starts_with('-')
            || INTEGRATION_TARGET.is_match(arg)
            || !TEST_NAME.is_match(basename(arg))
            || !cwd.join(arg).is_file()
        {
            return None;
        }
        count += 1;
    }
    match count {
        1 => Some("single-test"),
        2 | 3 => Some("small-tests"),
        _ => None,
    }
}

fn is_switch(name: &str, flag: &str, learned: bool) -> bool {
    match flag {
        "--silent"
        | "--verbose"
        | "--no-color"
        | "--no-colors"
        | "--colors"
        | "--runInBand"
        | "-i"
        | "--no-cache"
        | "--cache"
        | "--quiet"
        | "-q"
        | "-v"
        | "--no-file-parallelism"
        | "--passWithNoTests"
        | "--ci"
        | "--no-warnings" => true,
        "--fix" | "--fix-dry-run" => name == "eslint",
        "-x" | "--disable-warnings" | "--no-header" | "--no-summary" => name == "pytest",
        "--runTestsByPath" | "--run-in-band" => learned && name == "jest",
        "--globals" => learned && name == "vitest",
        _ => false,
    }
}

fn takes_value(name: &str, flag: &str, learned: bool) -> bool {
    match flag {
        "--config"
        | "-c"
        | "--reporter"
        | "--maxWorkers"
        | "--max-workers"
        | "--max-warnings"
        | "--test-concurrency"
        | "--test-reporter"
        | "--test-name-pattern"
        | "--testNamePattern"
        | "--testTimeout"
        | "--pool"
        | "--hookTimeout"
        | "--timeout"
        | "--format"
        | "-t" => true,
        "--cacheDirectory" | "--workerIdleMemoryLimit" => learned && name == "jest",
        _ => false,
    }
}

fn file_batch(name: &str, args: &[String], cwd: &Path, learned: bool) -> Option<&'static str> {
    static JS_TEST: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[./_-])(?:test|spec)\.[cm]?[jt]sx?$").unwrap());
    static WORKERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[1-9][0-9]*%?$").unwrap());
    let testing =
        matches!(name, "vitest" | "jest" | "pytest") || (name == "node" && has(args, &["--test"]));
    let mut needed = match name {
        "vitest" if learned && has(args, &["--run"]) => Some("--run"),
        "vitest" => Some("run"),
        "jest" if learned => None,
        "jest" => Some("--runTestsByPath"),
        _ if learned => return None,
        "pytest" | "eslint" | "py_compile" => None,
        "node" => Some(if testing { "--test" } else { "--check" }),
        "ruff" => Some("check"),
        "swiftlint" => Some("lint"),
        "prettier" => Some("--check"),
        "bash" | "sh" | "zsh" => Some("-n"),
        _ => return None,
    };
    if !cwd.is_dir() {
        return None;
    }
    let single = !testing && matches!(name, "node" | "bash" | "sh" | "zsh");
    let mut paths = Vec::new();
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        let (key, value) = arg
            .split_once('=')
            .map_or((arg, None), |(k, v)| (k, Some(v)));
        if needed == Some(arg) {
            needed = None;
        } else if name == "pytest" && arg == "-p" {
            if it.next()? != "no:cacheprovider" {
                return None;
            }
        } else if name == "pytest" && key == "--tb" {
            if !matches!(
                value.or_else(|| it.next())?,
                "short" | "line" | "auto" | "long" | "no" | "native"
            ) {
                return None;
            }
        } else if is_switch(name, arg, learned) {
            continue;
        } else if takes_value(name, key, learned) {
            if single {
                return None;
            }
            let value = value.or_else(|| it.next())?;
            if value.is_empty()
                || value.starts_with('-')
                || (matches!(key, "--config" | "-c") && INTEGRATION_TARGET.is_match(value))
            {
                return None;
            }
            if matches!(key, "--maxWorkers" | "--max-workers" | "--test-concurrency") {
                if learned {
                    if key != "--maxWorkers" || !WORKERS.is_match(value) {
                        return None;
                    }
                } else if !matches!(value, "1" | "2" | "3") {
                    return None;
                }
            }
        } else if arg.starts_with('-') || arg.contains(['*', '?', '[', ']', '{', '}']) {
            return None;
        } else {
            paths.push(if name == "pytest" {
                arg.split("::").next()?
            } else {
                arg
            });
        }
    }
    if needed.is_some() {
        return None;
    }
    if learned {
        if has(args, &["--runTestsByPath"]) && paths.is_empty() {
            return None;
        }
    } else {
        let limit = if single {
            1
        } else if testing {
            3
        } else {
            4
        };
        if paths.is_empty() || paths.len() > limit {
            return None;
        }
    }
    for path in &paths {
        if !cwd.join(path).is_file()
            || (testing
                && (INTEGRATION_TARGET.is_match(path)
                    || (name != "pytest" && !JS_TEST.is_match(path))))
        {
            return None;
        }
    }
    if learned {
        return Some(if name == "jest" { "jest" } else { "vitest" });
    }
    Some(match (testing, paths.len() == 1) {
        (true, true) => "single-test",
        (true, false) => "small-tests",
        (false, true) => "single-check",
        (false, false) => "small-checks",
    })
}

pub(super) fn bounded_target(
    argv: &[String],
    cwd: &Path,
    depth: usize,
    learned: bool,
) -> Option<&'static str> {
    if depth > 5 {
        return None;
    }
    let (entry, mut args) = argv.split_first()?;
    let mut name = basename(entry);
    match name {
        _ if !learned && super::mobile::classify(name, args) == Some(super::mobile::QUERY) => {
            return Some(super::mobile::QUERY);
        }
        "env" => return bounded_target(skip_assignments(args), cwd, depth + 1, learned),
        "sh" | "bash" | "zsh" if args.len() == 2 && matches!(first(args), "-c" | "-lc") => {
            let raw = &args[1];
            if learned
                || raw.contains([
                    '\n', '\x60', '$', ';', '|', '(', ')', '<', '>', '*', '?', '[', ']', '{', '}',
                    '#',
                ])
            {
                return None;
            }
            let words = hook::literal_words(raw)?;
            let mut dir = cwd.to_owned();
            let mut parts = words.as_slice();
            if parts.len() > 3 && parts[0] == "cd" && parts[2] == "&&" {
                dir.push(&parts[1]);
                parts = &parts[3..];
            }
            if parts.iter().any(|s| s.contains('&')) {
                return None;
            }
            parts = skip_assignments(parts);
            // A shell body is never rewritten to cap Node file concurrency.
            if has(parts, &["--test"]) && parts.iter().any(|p| basename(p) == "node") {
                return None;
            }
            return bounded_target(parts, &dir, depth + 1, false);
        }
        "pnpm" | "npm" | "yarn" | "bun" | "npx" => {
            let mut dir = cwd.to_owned();
            if name == "pnpm" && args.len() > 2 && matches!(first(args), "--dir" | "-C") {
                dir.push(&args[1]);
                args = &args[2..];
            }
            if name == "pnpm"
                && (first(args) == "test" || args.get(..2).is_some_and(|a| a == ["run", "test"]))
            {
                let tests = if first(args) == "test" {
                    &args[1..]
                } else {
                    &args[2..]
                };
                if (!learned && !has(tests, &["--runTestsByPath"])) || !plain_jest_script(&dir) {
                    return None;
                }
                let mut inner = vec!["jest".into()];
                inner.extend_from_slice(tests);
                let kind = bounded_target(&inner, &dir, depth + 1, learned)?;
                return if learned {
                    Some(kind)
                } else {
                    Some("jest-script")
                };
            }
            if name == "npx" {
                if matches!(first(args), "-y" | "--yes") {
                    args = &args[1..];
                }
            } else if first(args) == "exec" {
                args = &args[1..];
                if first(args) == "--" {
                    args = &args[1..];
                }
            } else {
                return None;
            }
            return bounded_target(args, &dir, depth + 1, learned);
        }
        _ => {}
    }
    if learned && !matches!(name, "jest" | "vitest" | "node") {
        return None;
    }
    static PYTHON: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^python(?:[23](?:\.\d+)?)?$").unwrap());
    if name.starts_with("python") && PYTHON.is_match(name) {
        args = python_args(args);
        if first(args).ends_with(".py")
            && crate::policy_data().is_ok_and(|policy| reviewed_helper(cwd, args, &policy))
        {
            return Some("reviewed-helper");
        }
        if first(args) != "-m" || args.len() < 2 {
            return None;
        }
        name = &args[1];
        args = &args[2..];
        match name {
            "unittest" => return unittest(args, cwd),
            "pytest" | "ruff" | "py_compile" => {}
            _ => return None,
        }
    }
    if name == "node" {
        let tool = node_entry(first(args));
        if matches!(tool, "vitest" | "jest" | "eslint") {
            name = tool;
            args = &args[1..];
        }
    }
    file_batch(name, args, cwd, learned)
}
