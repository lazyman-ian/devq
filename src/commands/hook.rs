//! Shell inspection only. Never run, expand or rewrite the caller's command.
use super::{assignment, basename, executable, first, gate_script, has, node_entry};
use regex::Regex;
use std::iter::Peekable;
use std::str::Chars;
use std::sync::LazyLock;

type Context<'a> = Option<(
    &'a crate::plugins::Registry,
    &'a std::path::Path,
    &'a [&'a dyn crate::foreground::Plugin],
)>;

// Even with a scheme action, -showBuildSettings only prints settings.
const XCODE_QUERIES: &[&str] = &[
    "-help",
    "-version",
    "-showsdks",
    "-list",
    "-showBuildSettings",
    "-showdestinations",
    "-showTestPlans",
];

fn package_check(name: &str, args: &[String], depth: usize, ctx: Context<'_>) -> bool {
    if name == "npx" {
        let inner: Vec<_> = args
            .iter()
            .filter(|a| !matches!(a.as_str(), "--yes" | "-y"))
            .cloned()
            .collect();
        return segment(&inner, depth + 1, ctx);
    }
    // Look only at the script name, not packages to install or test paths.
    let mut args = args;
    while let Some((arg, rest)) = args.split_first() {
        args = rest;
        match arg.as_str() {
            "--filter" | "-F" | "--dir" | "--cwd" | "-C" | "--prefix" | "--workspace" => {
                args = args.get(1..).unwrap_or_default()
            }
            "-w" if name == "npm" => args = args.get(1..).unwrap_or_default(),
            "workspace" if name == "yarn" => args = args.get(1..).unwrap_or_default(),
            "recursive" if name == "pnpm" => {}
            "exec" => {
                if first(args) == "--" {
                    args = &args[1..];
                }
                return segment(args, depth + 1, ctx);
            }
            "run" | "run-script" => {}
            _ if arg.starts_with('-') => {}
            _ => {
                return gate_script(arg)
                    && !arg
                        .split([':', '_', '-'])
                        .any(|word| matches!(word, "watch" | "watchAll"))
            }
        }
    }
    false
}

fn finite_script(script: &str) -> bool {
    static FINITE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(^|[-_])(verify|e2e|build|test|gate)([-_.]|$)").unwrap());
    matches!(script, "prepush.sh" | "pre-push.sh") || FINITE.is_match(script)
}

pub(super) fn finite_segment(words: &[String], depth: usize) -> bool {
    segment(words, depth, None)
}

fn segment(words: &[String], depth: usize, ctx: Context<'_>) -> bool {
    let words = super::skip_assignments(words);
    if depth > 4 || words.is_empty() {
        return false;
    }
    let name = executable(&words[0]);
    let mut args = &words[1..];
    if matches!(name, "devq" | "dev-limit" | "dev_limit.py") {
        return false;
    }
    if ctx.is_some_and(|(plugins, cwd, _)| {
        plugins.requires_hook(words, || super::command_worktree(&words.join(" "), cwd))
    }) {
        return true;
    }
    match name {
        "env" | "command" | "time" => {
            while let Some(arg) = args.first() {
                if !arg.starts_with('-') && !assignment(arg) {
                    break;
                }
                if arg == "--" {
                    args = &args[1..];
                    break;
                }
                // Only command's own options can turn execution into a lookup.
                if name == "command"
                    && arg.strip_prefix('-').is_some_and(|opts| {
                        opts.contains(['v', 'V'])
                            && opts.bytes().all(|b| matches!(b, b'p' | b'v' | b'V'))
                    })
                {
                    return false;
                }
                let n = if matches!(arg.as_str(), "-u" | "--unset") {
                    2
                } else {
                    1
                };
                args = args.get(n..).unwrap_or_default();
            }
            return segment(args, depth + 1, ctx);
        }
        "xcodebuild" if has(args, XCODE_QUERIES) => return false,
        "xcrun" if first(super::mobile::xcrun_tool(args)) == "xcodebuild" => {
            return segment(super::mobile::xcrun_tool(args), depth + 1, ctx);
        }
        "gradle" | "gradlew" if has(args, &["--continuous", "-t"]) => return false,
        "gradle" | "gradlew" if args.len() == 1 && has(args, &["--status", "--stop"]) => {
            return false
        }
        _ => {}
    }
    if let Some(kind) = super::mobile::classify(name, args) {
        return !matches!(kind, super::mobile::QUERY | super::mobile::DEBUG);
    }
    if has(
        args,
        &[
            "--help",
            "-h",
            "--version",
            "--list",
            "--watch",
            "--watch=true",
            "--watchAll",
            "--watchAll=true",
        ],
    ) {
        return false;
    }
    if ctx.is_some_and(|(_, cwd, extensions)| {
        (name == "node" && extensions.iter().any(|p| p.nested_suite(name, args)))
            || super::scripts::inspect(cwd, words).is_some()
    }) {
        return true;
    }
    match name {
        "bash" | "sh" | "zsh" => {
            let mut flags = args.iter();
            while let Some(arg) = flags.next() {
                let Some(opts) = arg.strip_prefix('-') else {
                    return finite_script(basename(arg));
                };
                if matches!(opts, "o" | "O") {
                    flags.next();
                } else if opts.bytes().all(|b| b.is_ascii_alphabetic()) {
                    if opts.contains('n') {
                        return false;
                    }
                    if opts.contains('c') {
                        return flags
                            .next()
                            .is_some_and(|cmd| needs_queue_at(cmd, depth + 1, ctx));
                    }
                }
            }
            false
        }
        _ if name.ends_with(".sh") || name.ends_with(".bash") || name.ends_with(".zsh") => {
            finite_script(name)
        }
        "pnpm" | "npm" | "yarn" | "bun" | "npx" => package_check(name, args, depth, ctx),
        "go" | "cargo" => {
            if name == "cargo" && first(args).starts_with('+') {
                args = &args[1..];
            }
            while first(args).starts_with("-C=")
                || matches!(first(args), "-q" | "-v" | "--quiet" | "--verbose")
            {
                args = &args[1..];
            }
            if first(args) == "-C" {
                args = args.get(2..).unwrap_or_default();
            }
            matches!(
                first(args),
                "build" | "test" | "check" | "bench" | "clippy" | "vet"
            )
        }
        _ if name.starts_with("python") => {
            has(args, &["-m"]) && has(args, &["pytest", "unittest", "build"])
        }
        "node" => match node_entry(first(args)) {
            "jest" | "jest-cli" => true,
            "vitest" => depth < 4 && has(&args[1..], &["run", "--run"]),
            _ => has(args, &["--test"]),
        },
        "playwright" | "maestro" => has(args, &["test"]),
        "vitest" => has(args, &["run", "--run"]),
        "turbo" => !has(
            args,
            &[
                "watch", "daemon", "prune", "info", "login", "logout", "link", "unlink",
            ],
        ),
        "swift" | "next" => has(args, &["build", "test"]),
        "jest" | "xcodebuild" | "make" | "ninja" | "ctest" | "gradle" | "gradlew" | "pytest" => {
            true
        }
        _ => false,
    }
}

fn punctuation(c: char) -> bool {
    matches!(c, ';' | '&' | '|' | '(' | ')' | '\n')
}

// The hook splits on unquoted shell operators, while bounded targets use
// literal words (including &&). Match shlex POSIX quotes and backslashes.
struct Lexer<'a> {
    chars: Peekable<Chars<'a>>,
    operators: bool,
}

impl<'a> Lexer<'a> {
    fn new(text: &'a str, operators: bool) -> Self {
        Self {
            chars: text.chars().peekable(),
            operators,
        }
    }

    fn word(&mut self) -> Result<Option<String>, ()> {
        let mut token = String::new();
        let mut started = false;
        while let Some(&c) = self.chars.peek() {
            if self.operators && punctuation(c) {
                if !started {
                    while let Some(p) = self.chars.next_if(|&p| punctuation(p)) {
                        token.push(p);
                    }
                    started = true;
                }
                break;
            }
            self.chars.next();
            match c {
                ' ' | '\t' | '\r' | '\n' => {
                    if started {
                        break;
                    }
                    continue;
                }
                '#' if self.operators => {
                    self.chars.by_ref().find(|&ch| ch == '\n');
                    if started {
                        break;
                    }
                    continue;
                }
                '\'' | '"' => loop {
                    let ch = self.chars.next().ok_or(())?;
                    if ch == c {
                        break;
                    }
                    if c == '"' && ch == '\\' {
                        let escaped = self.chars.next().ok_or(())?;
                        if !matches!(escaped, '"' | '\\') {
                            token.push('\\');
                        }
                        token.push(escaped);
                    } else {
                        token.push(ch);
                    }
                },
                '\\' => token.push(self.chars.next().ok_or(())?),
                _ => token.push(c),
            }
            started = true;
        }
        Ok(started.then_some(token))
    }
}

// Only simple literal command chains can share resource history. Preserve
// operator order and keep ambiguous expansions on exact matching.
pub(super) fn chain(text: &str) -> Option<Vec<Vec<String>>> {
    if text.len() > 16384 || text.contains(['$', '`', '<', '>', '#', '(', ')']) {
        return None;
    }
    let mut lexer = Lexer::new(text.trim(), true);
    let mut parts = vec![vec![]];
    while let Some(token) = lexer.word().ok()? {
        if !token.is_empty() && token.chars().all(punctuation) {
            if !matches!(token.as_str(), "&&" | "||" | ";" | "|" | "\n")
                || parts.last()?.is_empty()
                || parts.len() >= 31
            {
                return None;
            }
            parts.push(vec![token]);
            parts.push(vec![]);
        } else {
            parts.last_mut()?.push(token);
        }
    }
    (!parts.last()?.is_empty()).then_some(parts)
}

pub(crate) fn literal_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut lexer = Lexer::new(text, false);
    while let Some(word) = lexer.word().ok()? {
        words.push(word);
    }
    Some(words)
}

// Skip only leading, quoted cat documents with literal destinations. An
// unquoted delimiter, pipeline, shell reader or computed target stays visible.
fn after_documents(mut command: &str) -> &str {
    static START: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"^[ \t]*cat[ \t]+(?:>>?[ \t]*[A-Za-z0-9_./-]+[ \t]+)?<<[ \t]*(['"])([A-Za-z_][A-Za-z0-9_]*)(['"])(?:[ \t]+>>?[ \t]*[A-Za-z0-9_./-]+)?[ \t]*$"#
    ).unwrap()
    });
    if !command.contains("<<") {
        return command;
    }
    while let Some((line, body)) = command.split_once('\n') {
        let Some(m) = START.captures(line) else { break };
        if m[1] != m[3] {
            break;
        }
        let mut rest = body;
        let found = body.split_inclusive('\n').any(|part| {
            rest = &rest[part.len()..];
            part.strip_suffix('\n').unwrap_or(part) == &m[2]
        });
        if !found {
            break;
        }
        command = rest;
    }
    command
}

fn needs_queue_at(command: &str, depth: usize, ctx: Context<'_>) -> bool {
    let mut lexer = Lexer::new(after_documents(command), true);
    let mut segment = Vec::new();
    loop {
        match lexer.word() {
            Ok(Some(token)) if !token.is_empty() && token.chars().all(punctuation) => {
                if self::segment(&segment, depth, ctx) {
                    return true;
                }
                segment.clear();
            }
            Ok(Some(token)) => segment.push(token),
            Ok(None) => return self::segment(&segment, depth, ctx),
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
pub fn needs_queue(command: &str) -> bool {
    needs_queue_at(command, 0, None)
}

pub fn requires_queue(
    command: &str,
    cwd: &std::path::Path,
    registry: &crate::plugins::Registry,
) -> bool {
    requires_with(command, cwd, registry, &[])
}

pub(crate) fn requires_with(
    command: &str,
    cwd: &std::path::Path,
    registry: &crate::plugins::Registry,
    extensions: &[&dyn crate::foreground::Plugin],
) -> bool {
    needs_queue_at(command, 0, Some((registry, cwd, extensions)))
}

#[test]
fn package_gate_preserves_delimiters_and_watch_words() {
    let gate = Regex::new(
        r"^(verify|validate|check|test|e2e|build|typecheck|lint|coverage|accept)(?:[:_-].*)?$",
    )
    .unwrap();
    let watch = Regex::new(r"[:_-]watch(?:All)?(?:[:_-]|$)").unwrap();
    for prefix in [
        "verify",
        "validate",
        "check",
        "test",
        "e2e",
        "build",
        "typecheck",
        "lint",
        "coverage",
        "accept",
        "TEST",
        "tests",
        "",
    ] {
        for suffix in [
            "",
            ":",
            ":ci",
            "-watch",
            "_watchAll-fast",
            ":ci:watch_all",
            ":watching",
            ".test",
            ":跑",
            ":x\ny",
        ] {
            let arg = format!("{prefix}{suffix}");
            assert_eq!(gate_script(&arg), gate.is_match(&arg), "{arg:?}");
            let expected = gate.is_match(&arg) && !watch.is_match(&arg);
            assert_eq!(
                package_check("pnpm", std::slice::from_ref(&arg), 0, None),
                expected,
                "{arg:?}"
            );
        }
    }
}
