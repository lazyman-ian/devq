//! Classify foreground checks and apply native worker budgets before exec.
mod hook;
mod limits;
pub mod mobile;
mod targets;
#[cfg(test)]
mod tests;

use hook::heavy_segment;
pub use hook::hook_result;
pub use limits::prepare;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::env;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use targets::light_target;

static HEAVY_SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(verify|validate|check|test|e2e|build|typecheck|lint|coverage|accept)(?:[:_-].*)?$",
    )
    .unwrap()
});
static HEAVY_TARGET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)(?:^|[./_-])(?:integration|e2e|acceptance|playwright|testcontainers?|docker|maestro|simctl|push-gate|prepush|pre-push)(?:[./_-]|$)"
).unwrap()
});
static SHARED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"e2e|accept|playwright|maestro|agent-device|simctl|prepush|pre-push|push-gate|drive:|\badb\b|\bgit push\b|\bexpo run\b"
).unwrap()
});

fn basename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or("")
}

fn executable(path: &str) -> &str {
    let name = basename(path);
    if let Some((tool, version)) = name.split_once('@') {
        if matches!(tool, "playwright" | "vitest" | "jest" | "turbo")
            && !version.is_empty()
            && !version.contains('\n')
        {
            return tool;
        }
    }
    name
}

fn node_entry(path: &str) -> &'static str {
    for (tail, tool) in [
        ("node_modules/vitest/vitest.mjs", "vitest"),
        ("node_modules/jest/bin/jest.js", "jest"),
        ("node_modules/jest-cli/bin/jest.js", "jest-cli"),
        ("node_modules/eslint/bin/eslint.js", "eslint"),
    ] {
        if path
            .strip_suffix(tail)
            .is_some_and(|s| s.is_empty() || s.ends_with('/'))
        {
            return tool;
        }
    }
    ""
}

fn first(args: &[String]) -> &str {
    args.first().map(String::as_str).unwrap_or("")
}

fn has(args: &[String], values: &[&str]) -> bool {
    args.iter().any(|arg| values.contains(&arg.as_str()))
}

fn assignment(word: &str) -> bool {
    let Some((key, _)) = word.split_once('=') else {
        return false;
    };
    let mut bytes = key.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn skip_assignments(mut args: &[String]) -> &[String] {
    while assignment(first(args)) {
        args = &args[1..];
    }
    args
}

fn python_flag(arg: &str) -> bool {
    matches!(arg, "-B" | "-u" | "-Bu" | "-uB")
}

fn python_args(mut args: &[String]) -> &[String] {
    while python_flag(first(args)) {
        args = &args[1..];
    }
    args
}

pub fn shared(args: &[String]) -> bool {
    SHARED.is_match(&args.join(" "))
}

pub fn is_light(kind: &str) -> bool {
    matches!(
        kind,
        "single-test"
            | "single-check"
            | "small-tests"
            | "small-checks"
            | "reviewed-helper"
            | "device-list"
            | "jest-script"
    )
}

pub fn classify(mut argv: &[String], bounded: bool) -> String {
    // Inspect paths relative to this invocation, including changes while queued.
    let cwd = Path::new(".");
    let mut package = false;
    let (mut name, mut args) = loop {
        if argv.is_empty() {
            return "other".into();
        }
        if bounded {
            if let Some(kind) = light_target(argv, cwd, 0, false) {
                return kind.into();
            }
        }
        let name = executable(&argv[0]);
        let args = &argv[1..];
        let inner = match name {
            "env" => {
                let inner = skip_assignments(args);
                if first(inner).starts_with('-') {
                    break (name, args);
                }
                inner
            }
            "pnpm" | "yarn" | "bun" | "npm" if first(args) == "exec" => {
                if first(&args[1..]) == "--" {
                    &args[2..]
                } else {
                    &args[1..]
                }
            }
            "npx" => {
                if matches!(first(args), "-y" | "--yes") {
                    &args[1..]
                } else {
                    args
                }
            }
            _ => break (name, args),
        };
        if inner.is_empty() {
            break (name, args);
        }
        package |= name != "env";
        argv = inner;
    };
    if matches!(name, "pre-commit" | "pre-push") {
        return format!("git-{name}");
    }
    if name == "push-gate.sh"
        || (matches!(name, "bash" | "sh" | "node")
            && matches!(basename(first(args)), "push-gate.sh" | "jest.js"))
    {
        return "nested-suite".into();
    }
    if let Some(kind) = mobile::classify(name, args) {
        // Package launchers can fetch or run additional work before the tool.
        if (kind != mobile::QUERY || bounded) && (kind != mobile::DEBUG || !package) {
            return kind.into();
        }
    }
    if name.starts_with("python") {
        args = python_args(args);
        if args.len() >= 2 && args[0] == "-m" {
            name = &args[1];
            args = &args[2..];
        }
    }
    if name == "xcrun" && first(args) == "devicectl" && !has(args, &["simctl"]) {
        name = "devicectl";
        args = &args[1..];
    }
    let kind = match name {
        "sh" | "bash" | "zsh" if matches!(first(args), "-c" | "-lc") => "compound",
        "eslint" | "ruff" | "swiftlint" | "prettier" | "tsc" | "oxlint" | "py_compile" => "checks",
        "node" if basename(first(args)) == "vitest.mjs" => "suite",
        "node" if matches!(basename(first(args)), "eslint.js" | "tsc" | "tsc.js") => "checks",
        "sh" | "bash" | "zsh" if basename(first(args)) == "prepush.sh" => "nested-suite",
        "xcrun" if first(mobile::xcrun_tool(args)) == "xcodebuild" => "build",
        "xcodebuild" | "xcodebuildmcp" | "make" | "ninja" | "gradlew" | "gradle" | "swift"
        | "swiftc" | "build" => "build",
        "maestro" | "playwright" | "agent-device" => "device-e2e",
        "xcrun" if has(args, &["simctl"]) => "device-e2e",
        "devicectl"
            if args.len() >= 2
                && args[0] == "device"
                && !matches!(args[1].as_str(), "info" | "help")
                && !has(args, &["--help", "-h", "--version"]) =>
        {
            "device-e2e"
        }
        "jest" | "vitest" | "pytest" | "ctest" | "unittest" | "node"
            if name != "node" || has(args, &["--test"]) =>
        {
            if args.iter().any(|a| HEAVY_TARGET.is_match(a)) {
                "integration-or-gate"
            } else {
                "suite"
            }
        }
        "pnpm" | "npm" | "yarn" | "bun" | "turbo" | "npx" | "git" => "project",
        _ if heavy_segment(argv, 0) => "project",
        _ if (matches!(name, "node" | "ruby") || name.starts_with("python"))
            && !first(args).starts_with('-')
            && args.iter().any(|a| HEAVY_TARGET.is_match(a)) =>
        {
            "integration-or-gate"
        }
        _ => "other",
    };
    kind.into()
}

pub fn history_runner(args: &[String], kind: &str) -> Option<String> {
    static PROTECTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(?:^|[./_=-])(?:contract|contracts|coverage|precommit|pre-commit)(?:[./_=-]|$)",
        )
        .unwrap()
    });
    if !matches!(kind, "suite" | "project" | "other")
        || shared(args)
        || args
            .iter()
            .any(|a| HEAVY_TARGET.is_match(a) || PROTECTED.is_match(a))
    {
        return None;
    }
    light_target(args, Path::new("."), 0, true)
        .filter(|r| matches!(*r, "jest" | "vitest"))
        .map(String::from)
}

pub fn can_demote(args: &[String], kind: &str) -> bool {
    if history_runner(args, kind).is_some() {
        return true;
    }
    let Some((program, rest)) = args.split_first() else {
        return false;
    };
    let name = basename(program);
    let python = name.starts_with("python");
    let rest = if python { python_args(rest) } else { rest };
    let helper = kind == "other"
        && (python || matches!(name, "node" | "ruby"))
        && !has(rest, &["--run"])
        && !first(rest).starts_with('-')
        && Path::new(first(rest)).is_file();
    let checks = kind == "checks"
        && matches!(
            name,
            "eslint" | "ruff" | "swiftlint" | "prettier" | "py_compile"
        );
    (helper || checks)
        && !shared(args)
        && !args[1..].iter().any(|a| {
            let stem = Path::new(a)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            HEAVY_TARGET.is_match(a) || HEAVY_SCRIPT.is_match(stem)
        })
}

/// Only fixed labels may be logged. Do not return arbitrary filenames or arguments.
pub fn tool_family(mut argv: &[String]) -> String {
    while let Some((program, mut args)) = argv.split_first() {
        let name = basename(program);
        if name.starts_with("python") {
            let mut rest = args.iter().map(String::as_str).filter(|a| !python_flag(a));
            return match rest.next() {
                Some("-m") => rest
                    .next()
                    .filter(|name| matches!(*name, "unittest" | "pytest" | "ruff" | "py_compile"))
                    .unwrap_or("python-module"),
                Some(arg) if !arg.starts_with('-') => "python-script",
                _ => "python-inline",
            }
            .into();
        }
        if matches!(name, "pnpm" | "npm" | "yarn" | "bun" | "npx" | "env") {
            if name == "pnpm" && matches!(first(args), "-C" | "--dir") {
                args = args.get(2..).unwrap_or_default();
            }
            if name == "env" {
                args = skip_assignments(args);
            } else if name == "npx" || first(args) == "exec" {
                if name != "npx" {
                    args = &args[1..];
                }
                if matches!(first(args), "--" | "-y" | "--yes") {
                    args = &args[1..];
                }
            } else {
                if first(args) == "run" {
                    args = &args[1..];
                }
                return match first(args) {
                    task @ ("install" | "test" | "build" | "verify" | "typecheck" | "lint"
                    | "check") => format!("package-{task}"),
                    _ => "package-other".into(),
                };
            }
            if args.is_empty() || args.len() >= 128 {
                return "wrapper".into();
            }
            argv = args;
            continue;
        }
        return match name {
            "node" if has(args, &["--test"]) => "node-test",
            "node" => "node-script",
            "bash" | "zsh" | "sh" => "shell",
            "git" | "pytest" | "jest" | "vitest" | "eslint" | "prettier" | "turbo" | "swift"
            | "swiftlint" | "tsc" | "xcodebuild" | "xcrun" | "make" | "go" | "ruff" | "ruby"
            | "pre-commit" | "pre-push" | "adb" | "simctl" | "devicectl" | "emulator" | "lldb"
            | "gradle" | "gradlew" => name,
            _ => "other",
        }
        .into();
    }
    "other".into()
}

// Resolve existing links while allowing a not-yet-created worktree subdirectory.
fn resolve(path: &Path) -> Option<PathBuf> {
    if let Ok(root) = fs::canonicalize(path) {
        return Some(root);
    }
    let mut result = PathBuf::new();
    for component in std::path::absolute(path).ok()?.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            _ => {
                result.push(component.as_os_str());
                if result.is_symlink() {
                    result = fs::canonicalize(result).ok()?;
                }
            }
        }
    }
    Some(result)
}

fn command_worktree(text: &str, cwd: &Path) -> Option<PathBuf> {
    static GOES_TO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bcd\s+([^\s;&|]+)|(?:^|\s)-C\s+([^\s;&|]+)").unwrap());
    let mut targets: Vec<_> = GOES_TO
        .captures_iter(text)
        .filter_map(|c| {
            c.get(1)
                .or_else(|| c.get(2))
                .map(|m| m.as_str().trim_matches(['\'', '"']))
        })
        .collect();
    if targets.is_empty() {
        targets.push(".");
    }
    let mut root = None;
    for target in targets {
        if target.contains('$') || target.starts_with(['~', '-']) {
            return None;
        }
        let path = resolve(&cwd.join(target))?;
        let worktree = path.ancestors().find(|d| d.join(".git").exists())?;
        if root.as_deref().is_some_and(|prior| prior != worktree) {
            return None;
        }
        root = Some(worktree.to_owned());
    }
    root
}

pub fn effects(
    registry: &crate::plugins::Registry,
    args: &[String],
    cwd: &Path,
) -> crate::plugins::Effects {
    if registry.is_empty() {
        return Default::default();
    }
    registry.matches(args, command_worktree(&args.join(" "), cwd).as_deref())
}

pub const MACHINE: &str = "dev-limit-shared.lock";

pub fn lock_scope(name: &str) -> &'static str {
    if name == MACHINE {
        "machine"
    } else {
        mobile::scope(name).unwrap_or("worktree")
    }
}

pub fn exclusive_locks(
    args: &[String],
    kind: &str,
    mode: Option<&str>,
    cwd: &Path,
    isolated_ports: bool,
) -> Vec<String> {
    static OWN_PORTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:push-gate|pre-?push|git push|test:(?:e2e|accept))\b").unwrap()
    });
    let text = args.join(" ");
    let push = kind == "git-pre-push";
    let force = mode == Some("--heavy");
    let device = mobile::lock(kind);
    let compound_device = kind == "compound"
        && (text.contains("devicectl")
            || (text.contains("xcodebuild")
                && text.contains("-destination")
                && text.contains("test")));
    let needs_resource = force
        || device.is_some()
        || compound_device
        || matches!(kind, "device-e2e" | mobile::DEBUG);
    if kind == "git-pre-commit"
        || !(push || kind == "nested-suite" || needs_resource || SHARED.is_match(&text))
    {
        return Vec::new();
    }
    let resource = if force {
        MACHINE
    } else {
        device.unwrap_or(MACHINE)
    };
    // Opt in only if the repository already assigns independent ports per
    // worktree. The marker never disables a device or explicit machine lock.
    let Some(root) = isolated_ports
        .then(|| command_worktree(&text, cwd))
        .flatten()
    else {
        return vec![resource.into()];
    };
    let key = format!("{:x}", Sha256::digest(root.as_os_str().as_bytes()));
    let mut locks = vec![format!("dev-limit-worktree-{}.lock", &key[..16])];
    if !push && (needs_resource || SHARED.is_match(&OWN_PORTS.replace_all(&text, ""))) {
        locks.push(resource.into());
    }
    locks
}

fn executable_file(path: &Path) -> bool {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_path stays live for the whole call and includes a NUL terminator.
    path.is_file() && unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

pub fn git_route(args: &[String]) -> Option<String> {
    let executable = args.first()?;
    if basename(executable) != "git" {
        return None;
    }
    let path = if executable.contains('/') {
        let path = PathBuf::from(executable);
        if !executable_file(&path) {
            return None;
        }
        path
    } else {
        env::split_paths(&env::var_os("PATH")?)
            .map(|p| p.join("git"))
            .find(|p| executable_file(p))?
    };
    // Only recognize system Git and standard Homebrew installs. Classification
    // never executes a repository hook or probes a program on PATH.
    let binary = path.canonicalize().ok()?;
    if binary != Path::new("/usr/bin/git")
        && !["/opt/homebrew/bin/git", "/usr/local/bin/git"]
            .iter()
            .any(|p| fs::canonicalize(p).as_ref().ok() == Some(&binary))
    {
        return None;
    }
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        match arg.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--config-env" => i += 2,
            "--no-pager" | "--paginate" | "-p" | "--no-optional-locks" | "--no-replace-objects" => {
                i += 1
            }
            _ if ["--git-dir=", "--work-tree=", "--config-env=", "-C", "-c"]
                .iter()
                .any(|s| arg.starts_with(s)) =>
            {
                i += 1
            }
            _ => break,
        }
    }
    let op = args.get(i)?.as_str();
    match op {
        "status" | "diff" | "log" | "show" | "rev-parse" | "ls-files" | "ls-tree" | "branch"
        | "tag" | "add" | "restore" | "reset" | "fetch" | "remote" | "blame" | "grep"
        | "reflog" | "describe" | "rev-list" | "merge-base" | "show-ref" | "cat-file"
        | "config" => Some("git-direct".into()),
        // Commit and push can start arbitrary work through repository hooks.
        _ => None,
    }
}
