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
            "node" if arg.starts_with('-') => &["--test"],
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
        operation(&mut words, tool, args, actions, running);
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

// Skip option operands before looking for either an action or a worker flag.
// A scheme named "test", for example, is not a test action.
fn takes_value(tool: &str, flag: &str) -> bool {
    match tool {
        "xcodebuild" => matches!(
            flag,
            "-scheme"
                | "-target"
                | "-project"
                | "-workspace"
                | "-configuration"
                | "-sdk"
                | "-destination"
                | "-arch"
                | "-testPlan"
                | "-derivedDataPath"
                | "-resultBundlePath"
                | "-archivePath"
                | "-xcconfig"
                | "-toolchain"
                | "-clonedSourcePackagesDirPath"
        ),
        "go" => matches!(
            flag,
            "-C" | "-exec"
                | "-tags"
                | "-ldflags"
                | "-gcflags"
                | "-mod"
                | "-modfile"
                | "-overlay"
                | "-toolexec"
        ),
        "swift" => matches!(
            flag,
            "--package-path"
                | "--configuration"
                | "-c"
                | "--scratch-path"
                | "-Xswiftc"
                | "-Xcc"
                | "-Xlinker"
                | "-Xcxx"
        ),
        "cargo" => matches!(
            flag,
            "-C" | "-Z"
                | "--config"
                | "--color"
                | "--bin"
                | "--example"
                | "--package"
                | "-p"
                | "--features"
                | "--manifest-path"
                | "--target"
        ),
        "make" => matches!(
            flag,
            "-C" | "--directory"
                | "-f"
                | "--file"
                | "--makefile"
                | "-I"
                | "--include-dir"
                | "-o"
                | "--old-file"
                | "--assume-old"
                | "-W"
                | "--what-if"
                | "--new-file"
                | "--assume-new"
                | "-E"
                | "--eval"
        ),
        "gradle" | "gradlew" => matches!(
            flag,
            "-p" | "--project-dir"
                | "-b"
                | "--build-file"
                | "-c"
                | "--settings-file"
                | "-g"
                | "--gradle-user-home"
                | "-I"
                | "--init-script"
                | "-x"
                | "--exclude-task"
                | "--include-build"
                | "--project-cache-dir"
        ),
        "git" => matches!(flag, "-C" | "-c" | "--git-dir" | "--work-tree"),
        "ninja" => matches!(flag, "-C" | "-f" | "-t"),
        "vitest" | "playwright" => matches!(flag, "-c" | "--config" | "--project"),
        "adb" => matches!(flag, "-s" | "-t" | "-H" | "-P" | "-L"),
        "node" => matches!(flag, "-r" | "--require" | "--import" | "--loader"),
        _ => false,
    }
}

fn operation<'a>(
    words: &mut Vec<&'a str>,
    tool: &str,
    args: &'a [String],
    actions: &[&str],
    running: bool,
) {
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
        _ => &[],
    };
    let count = |s: &str| (1..=9).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let start = words.len();
    let mut action = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(a) = args.next() {
        if takes_value(tool, a) {
            args.next();
            continue;
        }
        // Node scripts and run subcommands can receive options without a "--".
        // The first program operand ends the launcher's option region.
        if !a.starts_with('-') {
            if tool == "node" || action == Some("run") && matches!(tool, "go" | "swift" | "cargo") {
                break;
            }
            if action.is_none() && matches!(tool, "go" | "swift") && !actions.contains(&a) {
                break;
            }
        }
        if action.is_none() && actions.contains(&a) {
            action = Some(a);
            words.insert(start, a);
            if !running {
                break;
            }
        } else if !running {
            continue;
        } else if matches!(tool, "jest" | "jest-cli")
            && matches!(a, "--runInBand" | "--run-in-band" | "-i")
        {
            words.push(a);
        } else if flags.contains(&a) {
            if let Some(value) = args.next().filter(|s| count(s)) {
                words.extend([a, value]);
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
fn run_commands_hide_options_owned_by_the_launched_program() {
    for (cmd, label) in [
        ("go run main.go -p 8080", "go run"),
        ("go -C test run -p 3 ./app -p=40", "go run -p 3"),
        ("go run -tags prod -p=2 main.go -p=88", "go run -p=2"),
        ("go tool custom -p=42", "go"),
        ("swift run --jobs 2 App -j 99", "swift run --jobs 2"),
        ("node app.js --test --test-concurrency=7", "node app.js"),
        ("node --test tests.js --test-concurrency=9", "node --test"),
    ] {
        let args: Vec<_> = cmd.split_whitespace().map(String::from).collect();
        assert_eq!(running(&args), label, "{cmd}");
    }
}

#[test]
fn option_values_do_not_choose_the_displayed_action() {
    for (cmd, label) in [
        ("xcodebuild -scheme test build", "xcodebuild build"),
        (
            "xcodebuild -project build -target clean test",
            "xcodebuild test",
        ),
        ("xcodebuild -scheme archive", "xcodebuild"),
        ("cargo -C test build", "cargo build"),
        ("go -C build test", "go test"),
        ("make -C test build", "make build"),
        ("make --directory clean -f build test", "make test"),
        ("make -I test -W build clean", "make clean"),
        ("gradlew --project-dir test build", "gradlew build"),
        ("gradle -x test assemble", "gradle assemble"),
        ("vitest --config test run", "vitest run"),
        ("adb -s install devices", "adb devices"),
    ] {
        let args: Vec<_> = cmd.split_whitespace().map(String::from).collect();
        assert_eq!(waiting(&args), label, "{cmd}");
        assert_eq!(running(&args), label, "{cmd}");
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
        ("make -j 3 -C test build", "make build -j 3"),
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
