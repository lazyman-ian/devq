//! A bounded label for live queue state. Never join argv, shell source or
//! option values. Only include a numeric flag for a tool that understands it.
use super::{basename, executable, first, mobile, node_entry, python_args, wrapped_command};

const MAX: usize = 112;

fn name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-+:".contains(&b))
}

// Also validate records from other processes before emitting terminal text.
pub fn valid(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-+: =".contains(&b))
}

pub fn waiting(argv: &[String]) -> String {
    describe(argv, false)
}

pub fn running(argv: &[String]) -> String {
    describe(argv, true)
}

fn describe(mut argv: &[String], running: bool) -> String {
    let mut words = Vec::new();
    while let Some((program, mut args)) = argv.split_first() {
        let mut tool = executable(program);
        if !name(tool) || program.contains("://") {
            break;
        }
        if matches!(tool, "pnpm" | "npm" | "yarn" | "bun") && matches!(first(args), "-C" | "--dir")
        {
            args = args.get(2..).unwrap_or_default();
        }
        if let Some(inner) = wrapped_command(tool, args) {
            if tool != "env" {
                words.push(tool);
                if tool != "npx" {
                    words.push("exec");
                }
            }
            argv = inner;
            continue;
        }
        words.push(tool);
        if tool == "xcrun" {
            argv = mobile::xcrun_tool(args);
            continue;
        }
        if tool.starts_with("python") {
            args = python_args(args);
            if first(args) == "-m" {
                words.push("-m");
                argv = &args[1..];
                continue;
            }
            tool = "python";
        }
        let end = args
            .iter()
            .position(|a| a == "--" || tool == "go" && matches!(a.as_str(), "-args" | "--args"));
        let args = &args[..end.unwrap_or(args.len())];
        let arg = first(args);
        let actions: &[&str] = match tool {
            "node" if matches!(arg, "-e" | "--eval" | "-p" | "--print") => {
                words.push(arg);
                break;
            }
            "node" if args.iter().any(|s| s == "--test") => &["--test"],
            "node" | "python" | "ruby" | "sh" | "bash" | "zsh" => {
                if matches!(arg, "-c" | "-lc" | "-e") {
                    words.push(arg);
                } else if !arg.starts_with('-') && !arg.contains("://") && name(basename(arg)) {
                    words.push(basename(arg));
                    if tool == "node" {
                        tool = node_entry(arg);
                    }
                }
                &[]
            }
            "pnpm" | "npm" | "yarn" | "bun" => {
                if arg == "run" {
                    words.push(arg);
                    let task = first(&args[1..]);
                    if name(task) {
                        words.push(task);
                    }
                } else if matches!(arg, "install" | "ci" | "start" | "dev")
                    || super::gate_script(arg) && name(arg)
                {
                    words.push(arg);
                }
                break;
            }
            "cargo" => &[
                "build", "test", "check", "clippy", "bench", "run", "doc", "fix", "install",
            ],
            "swift" | "go" => &["build", "test", "vet", "run", "package"],
            "xcodebuild" => &[
                "build",
                "test",
                "build-for-testing",
                "test-without-building",
                "install",
                "analyze",
                "archive",
                "clean",
            ],
            "gradle" | "gradlew" | "make" | "turbo" => &[
                "run", "check", "build", "test", "clean", "lint", "verify", "assemble",
            ],
            "vitest" | "playwright" | "maestro" => &["test", "run", "--run"],
            "simctl" | "adb" | "devicectl" => &[
                "list",
                "boot",
                "install",
                "uninstall",
                "launch",
                "io",
                "devices",
                "logcat",
            ],
            "cmake" => &["--build"],
            "git" => &["commit", "push", "fetch", "pull", "status"],
            _ => &[],
        };
        if let Some(op) = args.iter().find(|a| actions.contains(&a.as_str())) {
            words.push(op);
        }
        if running {
            worker_flags(&mut words, tool, args);
        }
        break;
    }
    let mut label = words.join(" ");
    if label.len() > MAX {
        label.truncate(MAX - 3);
        label.push_str("...");
    }
    if label.is_empty() {
        "command".into()
    } else {
        label
    }
}

fn worker_flags<'a>(words: &mut Vec<&'a str>, tool: &str, args: &'a [String]) {
    let flags: &[&str] = match tool {
        "go" => &["-p"],
        "swift" => &["--jobs", "-j", "--num-workers"],
        "cargo" | "make" | "ninja" => &["-j", "--jobs"],
        "cmake" | "ctest" => &["-j", "--parallel"],
        "xcodebuild" => &[
            "-jobs",
            "-parallel-testing-worker-count",
            "-maximum-parallel-testing-workers",
        ],
        "gradle" | "gradlew" => &["--max-workers"],
        "pytest" => &["-n", "--numprocesses", "--maxprocesses"],
        "jest" | "jest-cli" | "vitest" => &["--maxWorkers", "--max-workers", "-w"],
        "playwright" => &["--workers", "-j"],
        "turbo" => &["--concurrency"],
        "node" => &["--test-concurrency"],
        _ => return,
    };
    let count = |s: &str| (1..=9).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    for (i, a) in args.iter().enumerate() {
        if matches!(tool, "jest" | "jest-cli")
            && matches!(a.as_str(), "--runInBand" | "--run-in-band" | "-i")
        {
            words.push(a);
        } else if flags.contains(&a.as_str()) {
            if let Some(value) = args.get(i + 1).filter(|s| count(s)) {
                words.extend([a.as_str(), value.as_str()]);
            }
        } else if flags.iter().any(|f| {
            a.strip_prefix(f)
                .is_some_and(|v| v.strip_prefix('=').is_some_and(count) || f.len() == 2 && count(v))
        }) {
            words.push(a);
        }
    }
}

#[test]
fn command_labels_only_include_the_operation_script_name_and_worker_flags() {
    for (cmd, label) in [
        (
            "env KEY=hidden /usr/bin/go test -p=3 ./hidden -args -p=8",
            "go test -p=3",
        ),
        ("cargo test -j2 -- --jobs 8", "cargo test -j2"),
        (
            "pnpm -C private run test:unit --token hidden",
            "pnpm run test:unit",
        ),
        (
            "npx playwright test --workers=4 hidden.spec.ts",
            "npx playwright test --workers=4",
        ),
        (
            "swift test --jobs 4 --num-workers 2",
            "swift test --jobs 4 --num-workers 2",
        ),
        (
            "xcrun xcodebuild -jobs 4 -scheme private build",
            "xcrun xcodebuild build -jobs 4",
        ),
        ("python3 -m pytest -n 2 hidden.py", "python3 -m pytest -n 2"),
        ("node /private/scripts/verify.mjs hidden", "node verify.mjs"),
        (
            "node --test-concurrency=3 --test private.js",
            "node --test --test-concurrency=3",
        ),
        ("node -e hidden --test-concurrency=17", "node -e"),
        ("bash -lc hidden", "bash -lc"),
        ("curl --token hidden --jobs=4", "curl"),
        ("jest --maxWorkers=secret --runInBand", "jest --runInBand"),
        ("pnpm install private", "pnpm install"),
    ] {
        let args: Vec<_> = cmd.split_whitespace().map(String::from).collect();
        assert_eq!(running(&args), label);
    }
    let args = ["go".into(), "test".into(), "-p=99".into()];
    assert_eq!(waiting(&args), "go test");
    for script in [
        "\x1b[2Jbad.js",
        "a\nb.js",
        "KEY=secret",
        "https://example.com/key",
    ] {
        assert_eq!(running(&["node".into(), script.into()]), "node");
    }
}
