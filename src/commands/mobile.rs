//! Recognize device operations from argv alone. Never enumerate devices or
//! resolve names here. Different selectors can refer to the very same phone.
use super::{first, has};

pub const SCOPES: [(&str, &str); 3] = [
    ("ios-simulator", "dev-limit-ios-simulator.lock"),
    ("ios-device", "dev-limit-ios-device.lock"),
    ("android-device", "dev-limit-android-device.lock"),
];

pub fn lock(kind: &str) -> Option<&'static str> {
    SCOPES
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, file)| *file)
}

pub fn scope(file: &str) -> Option<&'static str> {
    SCOPES.iter().find(|(_, f)| *f == file).map(|(k, _)| *k)
}

pub const QUERY: &str = "device-list";
pub const DEBUG: &str = "device-debug";

// Only skip options whose arity is known. In particular, xcrun --find
// never runs the named tool, and adb -d before logcat is a selector.
fn skip_flags<'a>(mut args: &'a [String], switches: &[&str], values: &[&str]) -> &'a [String] {
    while let Some((flag, rest)) = args.split_first() {
        args = if switches.contains(&flag.as_str()) {
            rest
        } else if values.contains(&flag.as_str()) {
            rest.get(1..).unwrap_or_default()
        } else {
            break;
        };
    }
    args
}

pub(super) fn xcrun_tool(args: &[String]) -> &[String] {
    skip_flags(
        args,
        &[
            "-r",
            "--run",
            "-v",
            "--verbose",
            "-l",
            "--log",
            "-n",
            "--no-cache",
            "-k",
            "--kill-cache",
        ],
        &["--sdk", "-sdk", "--toolchain", "-toolchain"],
    )
}

fn android(args: &[String]) -> Option<&'static str> {
    let args = skip_flags(
        args,
        &["-d", "-e", "-a", "--exit-on-write-error"],
        &["-s", "-t", "-H", "-P", "-L"],
    );
    let (command, rest) = args.split_first()?;
    let rest = if command == "shell" {
        skip_flags(rest, &["-T", "-t", "-tt", "-x", "-n"], &["-e"])
    } else {
        rest
    };
    match command.as_str() {
        "devices" | "get-state" | "get-serialno" | "get-devpath" | "version" => Some(QUERY),
        "shell" if rest.is_empty() => Some(DEBUG),
        "logcat"
            if !has(
                rest,
                &["-d", "-t", "-c", "-g", "-G", "-p", "-P", "-S", "--help"],
            ) =>
        {
            Some(DEBUG)
        }
        "logcat" if has(rest, &["-d", "-t"]) && !has(rest, &["-c", "-G", "-P"]) => Some(QUERY),
        "install"
        | "install-multiple"
        | "install-multi-package"
        | "uninstall"
        | "push"
        | "pull"
        | "reboot"
        | "sync" => Some("android-device"),
        "shell" | "exec-out"
            if matches!(first(rest), "input" | "screencap" | "uiautomator")
                || (matches!(first(rest), "am" | "pm")
                    && matches!(
                        first(&rest[1..]),
                        "start"
                            | "start-activity"
                            | "force-stop"
                            | "instrument"
                            | "clear"
                            | "install"
                            | "uninstall"
                    )) =>
        {
            Some("android-device")
        }
        _ => None,
    }
}

fn simulator(args: &[String]) -> Option<&'static str> {
    let (command, rest) = args.split_first()?;
    match command.as_str() {
        "list" | "listapps" | "get_app_container" | "getenv" | "appinfo" => Some(QUERY),
        // Arguments after the device and bundle ID belong to the app.
        "launch"
            if skip_flags(
                rest,
                &[
                    "-w",
                    "--wait-for-debugger",
                    "--terminate-running-process",
                    "--checked-allocations",
                ],
                &["-a"],
            )
            .iter()
            .take_while(|v| v.starts_with('-') && *v != "--")
            .any(|v| matches!(v.as_str(), "--console" | "--console-pty")) =>
        {
            Some(DEBUG)
        }
        "spawn" if rest.get(1..3).is_some_and(|args| args == ["log", "stream"]) => Some(DEBUG),
        "io" if rest.get(1).is_some_and(|v| v == "screenshot") => Some("ios-simulator"),
        "boot" | "bootstatus" | "shutdown" | "erase" | "create" | "delete" | "clone"
        | "install" | "uninstall" | "launch" | "terminate" | "openurl" | "push" | "privacy"
        | "addmedia" | "location" | "status_bar" | "ui" => Some("ios-simulator"),
        _ => None,
    }
}

fn device_args(args: &[String]) -> &[String] {
    skip_flags(
        args,
        &[
            "-q",
            "--quiet",
            "-v",
            "--verbose",
            "--omit-deprecated-fields-in-json",
        ],
        &[
            "-t",
            "--timeout",
            "-j",
            "--json-output",
            "-l",
            "--log-output",
        ],
    )
}

fn apple_device(args: &[String]) -> Option<&'static str> {
    let (command, rest) = device_args(args).split_first()?;
    match command.as_str() {
        "list" => return Some(QUERY),
        "device" => (),
        _ => return None,
    }
    let (action, rest) = device_args(rest).split_first()?;
    let rest = device_args(rest);
    match action.as_str() {
        "info" => Some(QUERY),
        "process" if first(rest) == "launch" && has(rest, &["--console"]) => Some(DEBUG),
        "process" if first(rest) == "awaitTermination" => Some(DEBUG),
        "process"
            if matches!(
                first(rest),
                "launch"
                    | "terminate"
                    | "resume"
                    | "signal"
                    | "suspend"
                    | "openURL"
                    | "sendMemoryWarning"
            ) =>
        {
            Some("ios-device")
        }
        "capture" if first(rest) == "screenshot" => Some("ios-device"),
        "install" | "uninstall" | "copy" | "reboot" => Some("ios-device"),
        _ => None,
    }
}

fn xcode_test(args: &[String]) -> Option<&'static str> {
    if !has(args, &["test", "test-without-building"]) {
        return None;
    }
    let mut scope = None;
    for pair in args.windows(2).filter(|pair| pair[0] == "-destination") {
        let platform = pair[1]
            .split(',')
            .find_map(|s| s.trim().strip_prefix("platform="));
        let next = match platform {
            Some(
                "iOS Simulator" | "tvOS Simulator" | "watchOS Simulator" | "visionOS Simulator",
            ) => "ios-simulator",
            Some("iOS" | "tvOS" | "watchOS" | "visionOS") => "ios-device",
            Some("macOS") => continue,
            _ => return Some("device-e2e"),
        };
        if scope.is_some_and(|prior| prior != next) {
            return Some("device-e2e");
        }
        scope = Some(next);
    }
    scope
}

pub fn classify<'a>(mut tool: &'a str, mut args: &'a [String]) -> Option<&'static str> {
    if tool == "xcrun" {
        (tool, args) = xcrun_tool(args).split_first()?;
    }
    if !matches!(
        tool,
        "simctl" | "devicectl" | "adb" | "emulator" | "lldb" | "xcodebuild" | "gradle" | "gradlew"
    ) {
        return None;
    }
    let args = if tool == "adb" {
        args
    } else {
        args.split(|arg| arg == "--").next()?
    };
    if has(args, &["--help", "-h", "--version"]) {
        return None;
    }
    match tool {
        "simctl" => simulator(args),
        "devicectl" => apple_device(args),
        "adb" => android(args),
        "emulator" if args == ["-list-avds"] => Some(QUERY),
        "emulator" if first(args) == "-avd" || first(args).starts_with('@') => Some(DEBUG),
        "lldb" if !has(args, &["-b", "--batch"]) => Some(DEBUG),
        "xcodebuild" => xcode_test(args),
        "gradle" | "gradlew"
            if args.iter().any(|arg| {
                let task = arg.rsplit(':').next().unwrap_or_default();
                (task.starts_with("connected")
                    && (task.ends_with("AndroidTest") || task == "connectedCheck"))
                    || ["install", "uninstall"].iter().any(|prefix| {
                        task.strip_prefix(prefix)
                            .is_some_and(|variant| variant.starts_with(char::is_uppercase))
                    })
            }) =>
        {
            Some("android-device")
        }
        _ => None,
    }
}
