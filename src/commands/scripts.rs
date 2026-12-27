//! Bounded, literal inspection only. Never source or expand a script.
use super::{basename, skip_assignments, LazyLock, Path, Regex};
use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Work {
    Check,
    Pressure,
}

fn contents(body: &str) -> Option<Work> {
    static LOAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:(?:while|for|until)\b[^#]*;\s*)?(?:do\s+)?(?:/usr/bin/)?yes\s*(?:1?>\s*/dev/null)\s*&(?:[^&]|$)"
    ).unwrap()
    });
    static TEST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:[A-Za-z_]\w*=[\w./-]+\s+)*(?:exec\s+)?(?:[\w./-]+/)?(?:jest|pytest|vitest\s+run|(?:cargo|swift|go)\s+(?:test|build)|(?:pnpm|npm|yarn|bun)\s+(?:run\s+)?(?:test|build|verify)|node\s+--test)(?:\s|$)"
    ).unwrap()
    });
    let mut check = false;
    for line in body.lines().map(str::trim_start) {
        if line.starts_with('#') {
            continue;
        }
        if line.contains("<<") {
            break;
        }
        if LOAD.is_match(line) || (line.starts_with("stress-ng ") && line.contains("--timeout")) {
            return Some(Work::Pressure);
        }
        if !line.contains("--watch") && TEST.is_match(line) {
            check = true;
        }
    }
    check.then_some(Work::Check)
}

pub fn inspect(cwd: &Path, words: &[String]) -> Option<Work> {
    let mut args = skip_assignments(words);
    if matches!(basename(args.first()?), "env" | "time" | "command") {
        args = skip_assignments(&args[1..]);
    }
    let name = basename(args.first()?);
    if name == "stress-ng"
        && args
            .iter()
            .any(|s| s == "--timeout" || s.starts_with("--timeout="))
    {
        return Some(Work::Pressure);
    }
    let path = if matches!(name, "sh" | "bash" | "zsh") {
        let mut tail = args[1..].iter();
        loop {
            let a = tail.next()?;
            if a == "--" {
                break tail.next()?;
            }
            let Some(opts) = a.strip_prefix('-') else {
                break a;
            };
            if matches!(opts, "o" | "O") {
                tail.next()?;
                continue;
            }
            if opts.is_empty()
                || !opts.bytes().all(|c| c.is_ascii_alphabetic())
                || opts.contains(['n', 's'])
            {
                return None;
            }
            if opts.contains('c') {
                let body = tail.next()?;
                if body.len() > 32768 {
                    return None;
                }
                if contents(body) == Some(Work::Pressure) {
                    return Some(Work::Pressure);
                }
                let mut dir = cwd.to_owned();
                let mut detected = None;
                for inner in super::hook::chain(body)?.iter().step_by(2) {
                    let inner = skip_assignments(inner);
                    let Some(program) = inner.first() else {
                        continue;
                    };
                    let file = match basename(program) {
                        "cd" if inner.len() == 2 => {
                            dir = dir.join(&inner[1]);
                            continue;
                        }
                        "sh" | "bash" | "zsh" => inner.get(1).filter(|s| !s.starts_with('-')),
                        s if s.ends_with(".sh") || s.ends_with(".bash") || s.ends_with(".zsh") => {
                            Some(program)
                        }
                        _ => None,
                    };
                    if let Some(work) = file.and_then(|file| inspect_file(&dir, file)) {
                        if work == Work::Pressure {
                            return Some(work);
                        }
                        detected = Some(work);
                    }
                }
                return detected;
            }
        }
    } else if name.ends_with(".sh") || name.ends_with(".bash") || name.ends_with(".zsh") {
        &args[0]
    } else {
        return None;
    };
    inspect_file(cwd, path)
}

fn inspect_file(cwd: &Path, path: &str) -> Option<Work> {
    if path.is_empty() || path.contains(['$', '\u{0}', '\n', '*', '\x60']) {
        return None;
    }
    let path = cwd.join(path);
    if !matches!(path.extension()?.to_str()?, "sh" | "bash" | "zsh") {
        return None;
    }
    let stat = path.symlink_metadata().ok()?;
    if !stat.is_file() || stat.len() > 32768 || stat.len() == 0 {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut body = String::new();
    file.take(32769).read_to_string(&mut body).ok()?;
    if body.len() > 32768 || body.contains('\0') {
        return None;
    }
    contents(&body)
}
