use memchr::{memchr, memmem::Finder, memrchr};
use serde::de::DeserializeOwned;
use serde_json::Value as V;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const BLOCK: usize = 128 * 1024;
const TAIL: u64 = 4 * 1024 * 1024;

pub fn log_paths(base: &Path) -> Vec<PathBuf> {
    vec![
        crate::home().join(".local/state/dev-limit/timings.jsonl"),
        base.with_file_name("dev-limit-timings.jsonl"),
    ]
}

pub(super) fn private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

pub fn record(paths: &[PathBuf], row: &V) {
    let mut line = serde_json::to_vec(row).expect("serializable timing record");
    line.push(b'\n');
    for path in paths {
        let write = || -> io::Result<()> {
            if let Some(parent) = path.parent() {
                private_dir(parent)?;
            }
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            file.write_all(&line)
        };
        if write().is_ok() {
            return;
        }
    }
    eprintln!("devq: timing log unavailable");
}

// CPython permits NaN and Infinity as unquoted numbers. Keep the wait statistics
// when another field contains one, but never treat such a value as a measurement.
pub(super) fn parse<T: DeserializeOwned>(line: &[u8]) -> Option<T> {
    if let Ok(row) = serde_json::from_slice(line) {
        return Some(row);
    }
    let mut fixed = Vec::with_capacity(line.len());
    let mut start = 0;
    let mut i = 0;
    let mut quoted = false;
    while i < line.len() {
        if quoted && line[i] == b'\\' {
            i += 2;
            continue;
        }
        if line[i] == b'"' {
            quoted = !quoted;
        } else if !quoted {
            let tail = &line[i..];
            let len = if tail.starts_with(b"NaN") {
                3
            } else if tail.starts_with(b"Infinity") {
                8
            } else if tail.starts_with(b"-Infinity") {
                9
            } else {
                0
            };
            if len > 0 {
                fixed.extend_from_slice(&line[start..i]);
                fixed.extend_from_slice(b"[null]");
                i += len;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    if start == 0 {
        return None;
    }
    fixed.extend_from_slice(&line[start..]);
    serde_json::from_slice(&fixed).ok()
}

fn decode(line: &[u8], visit: &mut impl FnMut(V)) -> bool {
    let Some(V::Object(mut map)) = parse(line) else {
        return line.trim_ascii().is_empty();
    };
    map.entry("partial_tree").or_insert(V::Bool(true));
    visit(V::Object(map));
    true
}

fn scan(file: File, needles: &[Finder<'_>], visit: &mut impl FnMut(V)) -> io::Result<bool> {
    let mut reader = BufReader::with_capacity(BLOCK, file);
    let mut buf = Vec::with_capacity(BLOCK);
    if needles.is_empty() {
        let mut complete = true;
        while reader.read_until(b'\n', &mut buf)? > 0 {
            complete &= decode(&buf, visit);
            buf.clear();
        }
        return Ok(complete);
    }

    let len = reader.get_ref().metadata()?.len();
    reader.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    // Finish any record spanning a block edge. The fast path skips unrelated
    // records without decoding JSON, while preserving order across two keys.
    let mut offsets = Vec::new();
    loop {
        buf.clear();
        if reader.by_ref().take(BLOCK as u64).read_to_end(&mut buf)? == 0 {
            return Ok(true);
        }
        if !buf.ends_with(b"\n") {
            reader.read_until(b'\n', &mut buf)?;
        }
        offsets.clear();
        for finder in needles {
            let mut offset = 0;
            while offset < buf.len() {
                let Some(hit) = finder.find(&buf[offset..]) else {
                    break;
                };
                let pos = offset + hit;
                let start = memrchr(b'\n', &buf[offset..pos]).map_or(offset, |n| offset + n + 1);
                let end = memchr(b'\n', &buf[pos..]).map_or(buf.len(), |n| pos + n);
                offsets.push((start, end));
                offset = end + 1;
            }
        }
        if needles.len() > 1 {
            offsets.sort_unstable();
            offsets.dedup();
        }
        for &(a, b) in &offsets {
            decode(&buf[a..b], visit);
        }
    }
}

// On a full scan, report whether all nonempty lines decoded. Forecast
// lookups only visit matching keys and never use the coverage result.
pub(super) fn visit_rows(
    paths: &[PathBuf],
    keys: &[&str],
    mut visit: impl FnMut(V),
) -> io::Result<bool> {
    let needles: Vec<_> = keys.iter().map(|s| Finder::new(s.as_bytes())).collect();
    let mut complete = true;
    for path in paths {
        let read = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .and_then(|f| scan(f, &needles, &mut visit));
        match read {
            Ok(ok) => complete &= ok,
            // A daily review must not replace a valid snapshot with a partial scan.
            Err(err) if err.kind() != io::ErrorKind::NotFound && keys.is_empty() => {
                return Err(err);
            }
            Err(_) => {}
        }
    }
    Ok(complete)
}
