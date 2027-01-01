//! Presentation only. A pipe can be a person reading a log, and an agent
//! can have a PTY. Choose the data format independently of terminal styling.
use anyhow::Result;
use serde_json::Value;
use std::{
    env,
    io::{self, IsTerminal, Write},
    path::Path,
};

pub fn agent() -> bool {
    env::var("DEVQ_OUTPUT").as_deref() == Ok("agent")
}

#[derive(Clone, Copy, Default)]
pub struct Style {
    pub terminal: bool,
    color: bool,
}

impl Style {
    pub fn for_stream(stream: &impl IsTerminal) -> Self {
        let terminal =
            stream.is_terminal() && !agent() && env::var("TERM").as_deref() != Ok("dumb");
        let color = terminal
            && env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
            && env::var("CLICOLOR").as_deref() != Ok("0");
        Self { terminal, color }
    }

    // Query on each watch frame so resizing doesn't need a signal handler.
    pub fn size(self) -> (usize, usize) {
        let mut size = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TIOCGWINSZ writes one winsize and does not retain the pointer.
        if self.terminal
            && unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) } == 0
        {
            let cols = if size.ws_col == 0 {
                80
            } else {
                size.ws_col as usize
            };
            let rows = if size.ws_row == 0 {
                24
            } else {
                size.ws_row as usize
            };
            (cols, rows)
        } else {
            (80, 24)
        }
    }

    // Select slots from the user's ANSI palette. Leave background and
    // ordinary text at the terminal defaults, including on light themes.
    fn paint(self, code: &str, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.into()
        }
    }

    pub fn title(self, text: &str) -> String {
        self.paint("1;36", text)
    }
    pub fn ok(self, text: &str) -> String {
        self.paint("32", text)
    }
    pub fn warn(self, text: &str) -> String {
        self.paint("33", text)
    }
    pub fn error(self, text: &str) -> String {
        self.paint("31", text)
    }
    pub fn muted(self, text: &str) -> String {
        self.paint("2", text)
    }
}

pub fn error(err: &anyhow::Error) {
    eprintln!(
        "{} {err:#}",
        Style::for_stream(&io::stderr()).error("devq:")
    );
}

pub fn text(v: &Value) -> String {
    match v {
        Value::Null => "?".into(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}

pub fn wait_reason(reason: &str) -> &str {
    match reason {
        "cpu-wait" => "CPU budget",
        "busy" => "Host busy",
        "pressure" => "Thermal pressure or missing sensors",
        "memory-wait" => "RAM budget",
        "memory-warning" => "Memory pressure",
        "memory-critical" => "Critical memory pressure",
        "memory-unknown" => "Unknown memory headroom",
        "recent-swapout" => "Recent swap activity",
        "fairness" => "Earlier job has priority",
        "slots" => "Pool slot pending",
        "lock" => "Resource lock",
        "quota" => "Quota",
        "turn" => "Earlier job has priority",
        "reserved" => "CPU or RAM budget",
        "sample" => "Host sample",
        other => other,
    }
}

pub fn queued(reason: &str, workers: usize, details: &Value) {
    if agent() {
        return;
    }
    let style = Style::for_stream(&io::stderr());
    let mut summary = String::new();
    if let Some(samples) = details.get("samples") {
        let mib = &details["request_mib"];
        summary = if style.terminal {
            let unit = if samples == 1 { "sample" } else { "samples" };
            format!("   {mib} MiB   {samples} {unit}")
        } else {
            format!(", samples={samples} request={mib} MiB")
        };
    }
    if style.terminal {
        eprintln!(
            "{}   workers ≤{workers}{summary}   {reason}",
            style.title("devq   queued  ")
        );
    } else {
        eprintln!("devq: pool queue ({reason}), worker ceiling={workers}{summary}");
    }
}

pub fn admitted(slot: usize, workers: usize, decision: &str) {
    if agent() {
        return;
    }
    let style = Style::for_stream(&io::stderr());
    if style.terminal {
        eprintln!(
            "{}   workers {workers}   slot {slot}   {decision}",
            style.ok("devq   admitted")
        );
    } else {
        eprintln!("devq: pool slot={slot} workers={workers} decision={decision}");
    }
}

pub fn waiting() -> String {
    Style::for_stream(&io::stderr()).warn("devq: waiting")
}

pub fn pool_wait(reason: &str, ms: u64, d: &Value) {
    let style = Style::for_stream(&io::stderr());
    let need = format!(
        "need / room {} / {} cores, {} / {} MiB",
        d["required_cores"],
        text(&d["room_cores"]),
        d["request_mib"],
        text(&d["room_mib"])
    );
    if style.terminal {
        eprintln!(
            "{}   {}   waited {ms}ms\n  {need}",
            style.warn("devq   waiting "),
            wait_reason(reason)
        );
    } else {
        eprintln!(
            "devq: waiting ({reason}), waited={ms}ms, {need}, active={} reserved={} cores / {} MiB",
            d["active"], d["reserved_cores"], d["reserved_mib"]
        );
    }
}

pub fn help() -> Result<i32> {
    let mut out = io::stdout().lock();
    let style = Style::for_stream(&out);
    for line in include_str!("help.txt").lines() {
        if let Some(rest) = line.strip_prefix("devq ") {
            writeln!(out, "{} {rest}", style.title("devq"))?;
        } else if matches!(
            line,
            "Usage" | "Inspect" | "Automation" | "Examples" | "Mobile development" | "Options"
        ) {
            writeln!(out, "{}", style.title(line))?;
        } else {
            writeln!(out, "{line}")?;
        }
    }
    Ok(0)
}

pub fn plugins(dir: &Path, list: &Value, check: bool) -> Result<i32> {
    let mut out = io::stdout().lock();
    let style = Style::for_stream(&out);
    let entries = list.as_array().unwrap();
    let count = entries.iter().filter(|p| p["enabled"] == true).count();
    writeln!(
        out,
        "{}   {count} of {} enabled",
        style.title(if check {
            "devq   plugins check"
        } else {
            "devq   plugins"
        }),
        entries.len()
    )?;
    writeln!(out, "  {}", dir.display())?;
    for entry in entries {
        let state = if entry["enabled"] == true {
            style.ok("enabled ")
        } else {
            style.muted("disabled")
        };
        let name = entry["name"].as_str().unwrap();
        let rules = &entry["rules"];
        let unit = if rules == 1 { "rule" } else { "rules" };
        writeln!(
            out,
            "  {state}   {name}   v{}   {rules} {unit}",
            entry["version"]
        )?;
    }
    Ok(0)
}
