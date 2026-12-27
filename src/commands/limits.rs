//! Native flags are only added to recognized launchers. Opaque scripts receive
//! environment defaults and retain their original arguments.
use super::{
    executable, finite_segment, first, has, history_runner, is_bounded, node_entry,
    skip_assignments,
};
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

type Env = HashMap<String, String>;

fn positive(value: &str) -> Option<usize> {
    if !value.is_empty()
        && !value.starts_with('0')
        && value.len() <= 9
        && value.bytes().all(|n| n.is_ascii_digit())
    {
        value.parse().ok()
    } else {
        None
    }
}

fn number(value: &str, workers: usize) -> Option<usize> {
    let count = if let Some(percent) = value.strip_suffix('%') {
        let pct = percent.trim().parse::<f64>().ok()?;
        // SAFETY: sysconf reads a fixed numeric property without pointers.
        let cores = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1);
        let jobs = (cores as f64 * pct / 100.0).ceil();
        if !jobs.is_finite() {
            return None;
        }
        jobs as usize
    } else {
        let value = value.trim();
        let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
        if digits.is_empty()
            || !digits
                .split('_')
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        if value.starts_with('-') {
            return Some(1);
        }
        // An integer wider than usize still denotes a request above our cap.
        digits
            .replace('_', "")
            .parse::<usize>()
            .unwrap_or(usize::MAX)
    };
    Some(count.max(1).min(workers))
}

fn bound_flag(args: &[String], flags: &[&str], workers: usize, front: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + 1);
    let mut found = false;
    let end = args.iter().position(|s| s == "--").unwrap_or(args.len());
    let mut it = args[..end].iter();
    while let Some(arg) = it.next() {
        let (key, raw) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        if flags.contains(&key) {
            if let Some(value) = raw.or_else(|| it.next().map(String::as_str)) {
                found = true;
                let value =
                    number(value, workers).map_or_else(|| value.to_owned(), |n| n.to_string());
                out.push(format!("{}={value}", flags[0]));
                continue;
            }
        }
        out.push(arg.clone());
    }
    if !found {
        out.insert(
            if front { 0 } else { out.len() },
            format!("{}={workers}", flags[0]),
        );
    }
    out.extend_from_slice(&args[end..]);
    out
}

fn cap_jobs(args: &mut Vec<String>, flags: &[&str], workers: usize, insert: bool) {
    let end = args.iter().position(|s| s == "--").unwrap_or(args.len());
    let mut found = false;
    for i in 0..end {
        let arg = &args[i];
        let (key, value) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        if flags.contains(&key) {
            found = true;
            if let Some(value) = value {
                if positive(value).is_some_and(|n| n > workers) {
                    args[i] = format!("{key}={workers}");
                }
            } else if i + 1 < end && positive(&args[i + 1]).is_some_and(|n| n > workers) {
                args[i + 1] = workers.to_string();
            }
        } else if let Some((short, count)) = arg.split_at_checked(2) {
            if let Some(n) = positive(count).filter(|_| flags.contains(&short)) {
                found = true;
                args[i] = format!("{short}{}", n.min(workers));
            }
        }
    }
    if !found && insert {
        args.splice(..0, [flags[0].into(), workers.to_string()]);
    }
}

fn cargo_jobs(args: &mut Vec<String>, workers: usize) {
    // Only Cargo's own build commands accept this option. Leave external
    // subcommands, aliases we don't recognize and arguments after -- alone.
    let mut rest = args.as_slice();
    if first(rest).starts_with('+') {
        rest = &rest[1..];
    }
    loop {
        match first(rest) {
            "-q" | "-v" | "-vv" | "--quiet" | "--verbose" | "--offline" | "--locked"
            | "--frozen" => rest = &rest[1..],
            "-C" | "-Z" | "--config" | "--color" => rest = rest.get(2..).unwrap_or_default(),
            s if s.starts_with("--config=")
                || s.starts_with("--color=")
                || s.starts_with("-C")
                || s.starts_with("-Z") =>
            {
                rest = &rest[1..]
            }
            "build" | "b" | "test" | "t" | "check" | "c" | "bench" | "clippy" | "run" | "r"
            | "doc" | "d" | "rustc" | "rustdoc" | "install" | "fix" => break,
            _ => return,
        }
    }
    cap_jobs(args, &["--jobs", "-j"], workers, false);
}

fn playwright_jobs(prefix: &[String], args: &mut Vec<String>, workers: usize) {
    let mut end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    if args[..end]
        .iter()
        .any(|a| a == "--debug" || a.starts_with("--debug="))
    {
        return;
    }
    let mut explicit = false;
    // SAFETY: sysconf reads the online CPU count without pointers.
    let cores = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as usize;
    let mut i = 1;
    while i < end {
        let arg = args[i].as_str();
        let (raw, separate) = if matches!(arg, "-j" | "--workers") {
            let Some(next) = args[..end].get(i + 1) else {
                return;
            };
            (next.as_str(), true)
        } else if let Some(value) = arg
            .strip_prefix("--workers=")
            .or_else(|| arg.strip_prefix("-j"))
        {
            (value, false)
        } else {
            i += 1;
            continue;
        };
        explicit = true;
        let n = if let Some(pct) = raw.strip_suffix('%') {
            positive(pct).map(|n| (cores.saturating_mul(n) / 100).max(1))
        } else {
            positive(raw)
        };
        if let Some(n) = n {
            args[i] = format!("--workers={}", n.min(workers));
            if separate {
                args.remove(i + 1);
                end -= 1;
            }
        }
        i += 1;
    }
    if explicit {
        return;
    }
    // A CLI value wins over executable JS/TS config. Without evaluating
    // that code, only one worker is safe if the project can set a limit.
    let configured = prefix
        .iter()
        .any(|s| s.starts_with('-') && !matches!(s.as_str(), "-y" | "--yes" | "--"))
        || args[..end]
            .iter()
            .any(|s| s.starts_with("-c") || s == "--config" || s.starts_with("--config="))
        || ["ts", "js", "mts", "mjs", "cts", "cjs"].iter().any(|ext| {
            std::path::Path::new(&format!("playwright.config.{ext}"))
                .try_exists()
                .unwrap_or(true)
        });
    let cap = if configured {
        1
    } else {
        workers.min((cores / 2).max(1))
    };
    args.insert(end, format!("--workers={cap}"));
}

fn go_jobs(args: &mut Vec<String>, mut workers: usize, env: &Env) {
    static GO_FLAGS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|\s)-p=([1-9][0-9]{0,8})(?:\s|$)").unwrap());
    let i = match first(args) {
        "-C" => 2,
        value if value.starts_with("-C=") => 1,
        _ => 0,
    };
    if !matches!(
        args.get(i).map(String::as_str),
        Some("test" | "build" | "vet")
    ) {
        return;
    }
    if let Some(flags) = env.get("GOFLAGS") {
        if let Some(max) = GO_FLAGS
            .captures_iter(flags)
            .last()
            .and_then(|m| positive(&m[1]))
        {
            workers = workers.min(max);
        }
    }
    // Everything following -args belongs to the test executable.
    let start = i + 1;
    let end = args[start..]
        .iter()
        .position(|s| matches!(s.as_str(), "-args" | "--args" | "--"))
        .map_or(args.len(), |n| start + n);
    let bounded = bound_flag(&args[start..end], &["-p"], workers, true);
    args.splice(start..end, bounded);
}

fn configured(env: &Env, key: &str, ceiling: usize) -> usize {
    let Some(raw) = env.get(key).map(|s| s.trim()) else {
        return ceiling;
    };
    if raw.len() <= 9 && raw.bytes().all(|b| b.is_ascii_digit()) {
        raw.parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .unwrap_or(ceiling)
            .min(ceiling)
    } else {
        ceiling
    }
}

fn vitest_workers(env: &Env, workers: usize) -> usize {
    configured(env, "VITEST_MAX_FORKS", workers).min(configured(env, "VITEST_MAX_THREADS", workers))
}

pub(super) fn cap_command(argv: &[String], mut workers: usize, env: &Env) -> Vec<String> {
    // Peel only the executable prefix. Preserve every original wrapper word.
    let mut inner = argv;
    let (name, extra) = loop {
        let Some((program, args)) = inner.split_first() else {
            return argv.to_vec();
        };
        let name = executable(program);
        match name {
            "env" => inner = skip_assignments(args),
            name if name.starts_with("python") => {
                let rest = super::python_args(args);
                if !matches!(rest, [flag, module, ..] if flag == "-m" && module == "pytest") {
                    return argv.to_vec();
                }
                inner = &rest[1..];
            }
            "pnpm" | "npm" | "yarn" | "bun" => {
                let Some(index) = args.iter().position(|s| s == "exec") else {
                    return argv.to_vec();
                };
                inner = &args[index + 1..];
                if first(inner) == "--" {
                    inner = &inner[1..];
                }
            }
            "npx" => {
                inner = args;
                while matches!(first(inner), "--yes" | "-y") {
                    inner = &inner[1..];
                }
            }
            "xcrun" if first(super::mobile::xcrun_tool(args)) == "xcodebuild" => {
                inner = super::mobile::xcrun_tool(args);
            }
            "node" => match node_entry(first(args)) {
                "vitest" => break ("vitest", 2),
                "jest" | "jest-cli" => break ("jest", 2),
                _ => break (name, 1),
            },
            _ => break (name, 1),
        }
    };
    workers = match name {
        "jest" => configured(env, "JEST_MAX_WORKERS", workers),
        "vitest" => vitest_workers(env, workers),
        "turbo" => configured(env, "TURBO_CONCURRENCY", workers),
        _ => workers,
    };
    let mut args = inner[extra..].to_vec();
    match name {
        "xcodebuild" if finite_segment(inner, 0) => {
            if has(
                &args,
                &[
                    "build",
                    "test",
                    "build-for-testing",
                    "archive",
                    "analyze",
                    "install",
                ],
            ) {
                cap_jobs(&mut args, &["-jobs"], workers, true);
            }
            if has(&args, &["test", "test-without-building"]) {
                cap_jobs(
                    &mut args,
                    &["-parallel-testing-worker-count"],
                    workers,
                    false,
                );
                let insert = !has(&args, &["-parallel-testing-worker-count"]);
                cap_jobs(
                    &mut args,
                    &["-maximum-parallel-testing-workers"],
                    workers,
                    insert,
                );
            }
        }
        "swift" if matches!(first(&args), "test" | "build") && finite_segment(inner, 0) => {
            let mut rest = args.split_off(1);
            cap_jobs(&mut rest, &["--jobs", "-j"], workers, true);
            if args[0] == "test" && has(&rest, &["--parallel"]) && !has(&rest, &["--no-parallel"]) {
                cap_jobs(&mut rest, &["--num-workers"], workers, true);
            }
            args.extend(rest);
        }
        "go" => go_jobs(&mut args, workers, env),
        "cargo" => cargo_jobs(&mut args, workers),
        "gradle" | "gradlew" => cap_jobs(&mut args, &["--max-workers"], workers, false),
        "pytest" => cap_jobs(
            &mut args,
            &["-n", "--numprocesses", "--maxprocesses"],
            workers,
            false,
        ),
        "make" => cap_jobs(&mut args, &["-j", "--jobs"], workers, false),
        "ninja" => cap_jobs(&mut args, &["-j"], workers, false),
        "cmake" if first(&args) == "--build" => {
            cap_jobs(&mut args, &["-j", "--parallel"], workers, false)
        }
        "ctest" => cap_jobs(&mut args, &["-j", "--parallel"], workers, false),
        "turbo" if finite_segment(inner, 0) => {
            args = bound_flag(&args, &["--concurrency"], workers, false)
        }
        "playwright" if first(&args) == "test" => {
            playwright_jobs(&argv[..argv.len() - inner.len()], &mut args, workers);
        }
        "vitest" if finite_segment(inner, 0) => {
            args = bound_flag(&args, &["--maxWorkers", "--max-workers"], workers, false)
        }
        "jest" => {
            let serial = args.iter().take_while(|a| a.as_str() != "--").any(|a| {
                matches!(
                    a.strip_suffix("=true").unwrap_or(a),
                    "-i" | "--runInBand" | "--run-in-band"
                )
            });
            if !serial {
                args = bound_flag(
                    &args,
                    &["--maxWorkers", "--max-workers", "-w"],
                    workers,
                    false,
                );
            }
        }
        "node" if has(&args, &["--test"]) => {
            args = bound_flag(&args, &["--test-concurrency"], workers, true)
        }
        _ => {}
    }
    let mut result = argv[..argv.len() - inner.len() + extra].to_vec();
    result.extend(args);
    result
}

pub fn prepare(args: &[String], env: &mut Env, workers: usize, kind: &str) -> Vec<String> {
    let git_hook = matches!(kind, "git-pre-commit" | "git-pre-push");
    env.insert("DEV_LIMIT_WORKERS".into(), workers.to_string());
    for key in [
        "TURBO_CONCURRENCY",
        "VITEST_MAX_FORKS",
        "VITEST_MAX_THREADS",
        "JEST_MAX_WORKERS",
    ] {
        env.insert(key.into(), configured(env, key, workers).to_string());
    }
    // Do not set a competing default under a parent jobserver. Direct
    // positive CLI counts are bounded separately, preserving special values.
    let jobserver = ["CARGO_MAKEFLAGS", "MAKEFLAGS", "MFLAGS"]
        .iter()
        .any(|key| env.get(*key).is_some_and(|s| s.contains("--jobserver-")));
    if !jobserver {
        let jobs = env
            .entry("CARGO_BUILD_JOBS".into())
            .or_insert_with(|| workers.to_string());
        if positive(jobs).is_some_and(|n| n > workers) {
            *jobs = workers.to_string();
        }
    }
    let command = cap_command(args, workers, env);
    if git_hook
        || matches!(kind, "nested-suite" | "jest-script")
        || history_runner(args, kind).as_deref() == Some("jest")
        || (is_bounded(kind) && args.iter().any(|s| s.contains("jest")))
    {
        let preload = crate::asset("dev_limit_jest.cjs");
        // Optional when running just the binary. A nonexistent --require would
        // abort every Node process, even those that do not run Jest.
        let Some(path) = preload.to_str().filter(|_| preload.is_file()) else {
            return command;
        };
        let path = path.replace('\\', "\\\\").replace('"', "\\\"");
        let option = format!("--require=\"{path}\"");
        let previous = env.entry("NODE_OPTIONS".into()).or_default();
        if !previous.contains(&option) {
            *previous = format!("{previous} {option}").trim().into();
        }
    }
    command
}
