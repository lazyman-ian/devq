//! Classify foreground checks and apply native worker budgets before exec.
mod hook;
pub(crate) mod limits;
pub mod mobile;
pub(crate) mod package;
pub(crate) mod requirements;
pub mod scripts;
pub(crate) mod summary;
mod targets;
#[cfg(test)]
mod tests;

use hook::finite_segment;
pub(crate) use hook::literal_words;
pub use hook::requires_queue;
pub use limits::prepare;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::env;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use targets::bounded_target;

pub(crate) use hook::requires_with;
pub(crate) fn apply_grant(
    args: &[String],
    env: &mut std::collections::HashMap<String, String>,
    workers: usize,
    kind: &str,
) -> Vec<String> {
    limits::prepare(args, env, workers, kind)
}

fn gate_script(task: &str) -> bool {
    !task.contains('\n')
        && matches!(
            task.split([':', '_', '-']).next(),
            Some(
                "verify"
                    | "validate"
                    | "check"
                    | "test"
                    | "e2e"
                    | "build"
                    | "typecheck"
                    | "lint"
                    | "coverage"
                    | "accept"
            )
        )
}

static INTEGRATION_TARGET: LazyLock<Regex> = LazyLock::new(|| {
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

// Keep the wrapper, directory, script and operation. Normalize only
// target lists of known tools. Environment values and unknown commands
// remain part of the digest and never appear in timing rows.
fn operation(args: &[String]) -> Option<usize> {
    let mut a = skip_assignments(args);
    if basename(first(a)) == "env" {
        a = skip_assignments(&a[1..]);
    }
    match basename(first(a)) {
        "pnpm" | "npm" | "yarn" | "bun" => {
            a = &a[1..];
            if matches!(first(a), "-C" | "--dir") {
                a = a.get(2..)?;
            }
            if matches!(first(a), "exec" | "run") {
                a = &a[1..];
            }
            if first(a) == "--" {
                a = &a[1..];
            }
        }
        "npx" => {
            a = &a[1..];
            if matches!(first(a), "-y" | "--yes") {
                a = &a[1..];
            }
        }
        _ => {}
    }
    let n = match executable(first(a)) {
        "eslint" | "prettier" | "jest" | "pytest" | "swiftlint" => 1,
        "vitest" if matches!(first(&a[1..]), "run" | "--run") => 2,
        "playwright" if first(&a[1..]) == "test" => 2,
        "cargo" | "swift" | "go" | "ruff"
            if matches!(
                first(&a[1..]),
                "build" | "test" | "check" | "clippy" | "vet"
            ) =>
        {
            2
        }
        "node" | "python" | "python3" | "bash" | "sh"
            if a.get(1).is_some_and(|x| !x.starts_with('-')) =>
        {
            2
        }
        task if a.len() < args.len() && gate_script(task) => 1,
        _ => return None,
    };
    // Preserve selectors such as --project and --config. Only discard
    // positional targets after the last option and its possible value.
    let rest = &a[n..];
    let opts = rest
        .iter()
        .rposition(|s| s.starts_with('-'))
        .map_or(0, |i| {
            if rest[i].contains('=')
                || matches!(
                    rest[i].as_str(),
                    "--" | "--runInBand" | "--runTestsByPath" | "--fix"
                )
            {
                i + 1
            } else {
                (i + 2).min(rest.len())
            }
        });
    Some(args.len() - rest.len() + opts)
}

pub fn workload_group(args: &[String], tool: &str) -> Option<Vec<String>> {
    if tool == "shell" && args.len() == 3 && matches!(args[1].as_str(), "-c" | "-lc") {
        let mut parts = hook::chain(&args[2])?;
        let mut known = false;
        for part in parts.iter_mut().step_by(2) {
            if let Some(n) = operation(part) {
                part.truncate(n);
                known = true;
            }
        }
        return known.then(|| {
            vec![
                args[0].clone(),
                args[1].clone(),
                serde_json::to_string(&parts).unwrap(),
            ]
        });
    }
    if matches!(
        basename(first(args)),
        "env" | "npm" | "pnpm" | "yarn" | "bun" | "npx"
    ) {
        let n = operation(args)?;
        return Some(args[..n].to_vec());
    }
    None
}

pub fn is_bounded(kind: &str) -> bool {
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

fn wrapped_command<'a>(name: &str, args: &'a [String]) -> Option<&'a [String]> {
    let inner = match name {
        "env" => {
            let inner = skip_assignments(args);
            if first(inner).starts_with('-') {
                return None;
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
        "npx" if matches!(first(args), "-y" | "--yes") => &args[1..],
        "npx" => args,
        _ => return None,
    };
    (!inner.is_empty()).then_some(inner)
}

pub fn classify(argv: &[String], bounded: bool) -> String {
    classify_with(argv, bounded, &[])
}
pub(crate) fn classify_with(
    mut argv: &[String],
    bounded: bool,
    extensions: &[&dyn crate::foreground::Plugin],
) -> String {
    // Inspect paths relative to this invocation, including changes while queued.
    let cwd = Path::new(".");
    let mut package = false;
    let (mut name, mut args) = loop {
        if argv.is_empty() {
            return "other".into();
        }
        if bounded {
            if let Some(kind) = bounded_target(argv, cwd, 0, false) {
                return kind.into();
            }
        }
        let name = executable(&argv[0]);
        let args = &argv[1..];
        let Some(inner) = wrapped_command(name, args) else {
            break (name, args);
        };
        package |= name != "env";
        argv = inner;
    };
    if extensions.iter().any(|p| p.nested_suite(name, args)) {
        return "nested-suite".into();
    }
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
            if args.iter().any(|a| INTEGRATION_TARGET.is_match(a)) {
                "integration-or-gate"
            } else {
                "suite"
            }
        }
        "pnpm" | "npm" | "yarn" | "bun" | "turbo" | "npx" | "git" => "project",
        _ if finite_segment(argv, 0) => "project",
        _ if (matches!(name, "node" | "ruby") || name.starts_with("python"))
            && !first(args).starts_with('-')
            && args.iter().any(|a| INTEGRATION_TARGET.is_match(a)) =>
        {
            "integration-or-gate"
        }
        _ => "other",
    };
    kind.into()
}

pub fn history_runner(args: &[String], kind: &str, shared: bool) -> Option<String> {
    static PROTECTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(?:^|[./_=-])(?:contract|contracts|coverage|precommit|pre-commit)(?:[./_=-]|$)",
        )
        .unwrap()
    });
    if shared || !matches!(kind, "suite" | "project" | "other") {
        return None;
    }
    // Most commands cannot supply a learned runner. Avoid compiling both
    // exclusion expressions unless there is a candidate to protect.
    let runner = bounded_target(args, Path::new("."), 0, true)
        .filter(|r| matches!(*r, "jest" | "vitest"))?;
    if args
        .iter()
        .any(|a| INTEGRATION_TARGET.is_match(a) || PROTECTED.is_match(a))
    {
        return None;
    }
    Some(runner.to_owned())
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

pub(crate) fn command_worktree(text: &str, cwd: &Path) -> Option<PathBuf> {
    static GOES_TO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bcd\s+([^\s;&|]+)|(?:^|\s)-C\s+([^\s;&|]+)").unwrap());
    let mut targets = (text.contains("cd") || text.contains("-C"))
        .then(|| GOES_TO.captures_iter(text))
        .into_iter()
        .flatten()
        .filter_map(|c| {
            c.get(1)
                .or_else(|| c.get(2))
                .map(|m| m.as_str().trim_matches(['\'', '"']))
        });
    let worktree = |target: &str| {
        if target.contains('$') || target.starts_with(['~', '-']) {
            return None;
        }
        let path = resolve(&cwd.join(target))?;
        path.ancestors()
            .find(|d| d.join(".git").exists())
            .map(Path::to_owned)
    };
    let root = worktree(targets.next().unwrap_or("."))?;
    for target in targets {
        if worktree(target)? != root {
            return None;
        }
    }
    Some(root)
}

pub(crate) fn evaluate(
    registry: &crate::plugins::Registry,
    args: &[String],
    cwd: &Path,
    trace: bool,
) -> crate::plugins::Effects {
    registry.evaluate(args, || command_worktree(&args.join(" "), cwd), trace)
}

pub const MACHINE: &str = "dev-limit-shared.lock";
// Internal lock mode, never a file name. Shares the existing machine inode.
pub const BROWSER: &str = "browser-shared";

fn isolated_browser(args: &[String], cwd: &Path, root: &Path, markers: &[String]) -> bool {
    let [program, rest @ ..] = args else {
        return false;
    };
    // Port overrides and remote browser endpoints can point two otherwise
    // independent worktrees at the same service.
    if env::vars_os().any(|(key, value)| {
        !value.is_empty()
            && key.to_str().is_some_and(|k| {
                matches!(
                    k,
                    "GITHUB_ACTIONS"
                        | "PORT"
                        | "PW_TEST_CONNECT_WS_ENDPOINT"
                        | "PWDEBUG"
                        | "PLAYWRIGHT_WS_ENDPOINT"
                        | "BROWSER_WS_ENDPOINT"
                ) || k.ends_with("_PORT")
                    || k.ends_with("_CDP_ENDPOINT")
            })
    }) {
        return false;
    }
    let playwright = match (basename(program), rest) {
        ("node", [script, sep, tool, tail @ ..])
            if sep == "--" && basename(tool) == "playwright" =>
        {
            // Only the actual allocator registered in the user's port rule
            // can guarantee independent ports for a wrapped browser launch.
            let Ok(path) = cwd.join(script).canonicalize() else {
                return false;
            };
            if !markers
                .iter()
                .any(|m| root.join(m) == path && m.ends_with(".mjs"))
            {
                return false;
            }
            tail
        }
        (name, rest) if crate::plugins::marker_present(root, ".devq/isolated-browser") => {
            match (name, rest) {
                ("playwright", a) => a,
                ("npx", [tool, a @ ..]) if tool == "playwright" => a,
                ("pnpm" | "npm" | "yarn" | "bun", [exec, tool, a @ ..])
                    if exec == "exec" && tool == "playwright" =>
                {
                    a
                }
                _ => return false,
            }
        }
        _ => return false,
    };
    first(playwright) == "test"
        && !playwright.iter().any(|a| {
            a.starts_with("--ui")
                || a.starts_with("--debug")
                || a.starts_with("--config")
                || a.starts_with("-c")
                || a.starts_with("--output")
                || a.starts_with("--headed")
                || a.starts_with("--browser")
                || a == "-C"
                || a.starts_with("--user-data-dir")
        })
}

pub fn lock_scope(name: &str) -> &'static str {
    if name == BROWSER {
        BROWSER
    } else if name == MACHINE {
        "machine"
    } else {
        mobile::scope(name).unwrap_or("worktree")
    }
}

// Closed vocabulary shared by the preview, timing writer and report reader.
// A private path or a matching argument must never become a report label.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MachineRule {
    Explicit,
    GitPush,
    NestedSuite,
    Browser,
    Device,
    CompoundDevice,
    SharedService,
    MobileFallback,
}

#[derive(Default, Clone, PartialEq)]
pub struct LockPlan {
    pub names: Vec<String>,
    pub machine_rule: Option<MachineRule>,
}

impl LockPlan {
    pub fn describe(&self, details: &mut serde_json::Value) {
        if let Some(rule) = self.machine_rule {
            details["machine_lock_rule"] = serde_json::json!(rule);
        }
    }
}

fn might_share(text: &str) -> bool {
    [
        "e2e",
        "accept",
        "playwright",
        "maestro",
        "agent-device",
        "simctl",
        "prepush",
        "pre-push",
        "push-gate",
        "drive:",
        "adb",
        "git push",
        "expo run",
    ]
    .iter()
    .any(|s| text.contains(s))
}
#[cfg(test)]
#[test]
fn prefilter_covers_each_literal_in_shared_pattern() {
    for alternative in SHARED.as_str().split('|') {
        let literal = alternative
            .trim_start_matches(r"\b")
            .trim_end_matches(r"\b");
        assert!(
            SHARED.is_match(literal) && might_share(literal),
            "{alternative}"
        );
    }
}

fn shared_rules(text: &str) -> impl Iterator<Item = MachineRule> + '_ {
    // Compiling the shared-resource regex at each process start is costly.
    // The common negative path needs no regex or Unicode boundary checks.
    might_share(text)
        .then(|| SHARED.find_iter(text))
        .into_iter()
        .flatten()
        .map(|m| match m.as_str() {
            "playwright" => MachineRule::Browser,
            "maestro" | "agent-device" | "simctl" | "adb" | "expo run" => MachineRule::Device,
            "prepush" | "pre-push" | "push-gate" | "git push" => MachineRule::GitPush,
            _ => MachineRule::SharedService,
        })
}

// Playwright and device suites have the same scheduling kind. Do not
// confuse a scheme or test argument called "playwright" with the launcher.
fn device_rule(mut args: &[String]) -> MachineRule {
    while let Some((program, tail)) = args.split_first() {
        let name = executable(program);
        if name == "playwright"
            || (name.starts_with("python")
                && matches!(python_args(tail), [flag, module, ..] if flag == "-m" && module == "playwright"))
        {
            return MachineRule::Browser;
        }
        let Some(inner) = wrapped_command(name, tail) else {
            break;
        };
        args = inner;
    }
    MachineRule::Device
}

#[cfg(any(test, feature = "fixtures"))]
pub fn exclusive_locks(
    args: &[String],
    kind: &str,
    mode: Option<&str>,
    cwd: &Path,
    effects: &crate::plugins::Effects,
) -> LockPlan {
    requirements::resolve(args, kind, mode, cwd, effects, false).locks
}

pub(crate) fn worktree_lock(root: &Path) -> String {
    let key = format!("{:x}", Sha256::digest(root.as_os_str().as_bytes()));
    format!("dev-limit-worktree-{}.lock", &key[..16])
}

fn private_ports() -> &'static Regex {
    static OWN_PORTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:push-gate|pre-?push|git push|test:(?:e2e|accept))\b").unwrap()
    });
    &OWN_PORTS
}

pub(crate) fn executable_file(path: &Path) -> bool {
    path.is_file() && executable_access(path)
}

pub(crate) fn executable_access(path: &Path) -> bool {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_path stays live for the whole call and includes a NUL terminator.
    unsafe {
        libc::faccessat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            libc::X_OK,
            libc::AT_EACCESS,
        ) == 0
    }
}

pub(crate) fn git_operation(args: &[String]) -> Option<usize> {
    let i = git_program(args)?;
    args.get(i)?;
    Some(i)
}
fn git_program(args: &[String]) -> Option<usize> {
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
    Some(i)
}
pub fn git_route(args: &[String]) -> Option<String> {
    let i = git_operation(args)?;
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
