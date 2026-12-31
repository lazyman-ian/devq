mod dashboard;
mod terminal;

use crate::{
    child, history, host, monotonic,
    output::{text, wait_reason, Style},
    scheduler, wall, Policy,
};
use anyhow::{ensure, Result};
use serde_json::{json, Value as V};
use std::{
    fs::OpenOptions,
    io::{self, ErrorKind, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
    time::Duration,
};
use terminal::Terminal;

pub(crate) fn held(path: &Path) -> Option<bool> {
    conflicts(path, libc::LOCK_SH)
}
fn conflicts(path: &Path, mode: i32) -> Option<bool> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
    };
    if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } == 0 {
        Some(false)
    } else {
        (io::Error::last_os_error().kind() == ErrorKind::WouldBlock).then_some(true)
    }
}

fn view(base: &Path, policy: &Policy, mut v: V, snap: Option<(u64, u64)>) -> V {
    let cores = policy.adaptive["cores"].as_u64().unwrap() as usize;
    let ram = policy.adaptive["ram_mib"].as_u64().filter(|&n| n > 0);
    host_view(&mut v, cores, ram, snap);
    let available = snap.map(|s| s.0);
    v["workers"] = json!(policy.workers);
    queue_view(base, policy, v, cores, available)
}

pub(crate) fn host_view(v: &mut V, cores: usize, ram: Option<u64>, snap: Option<(u64, u64)>) {
    let available = snap.map(|s| s.0);
    let used = ram
        .zip(available)
        .and_then(|(total, free)| total.checked_sub(free));
    v["used_cores"] = json!(v["cpu_pct"]
        .as_f64()
        .map(|pct| (pct * cores as f64).round() / 100.));
    v["used_mib"] = json!(used);
    v["ram_pct"] = json!(used
        .zip(ram)
        .map(|(n, total)| (n as f64 * 1000. / total as f64).round() / 10.));
    v["available_mib"] = json!(available);
    v["swapout_mib_total"] = json!(snap.map(|s| s.1));
    if v["memory"].is_null() && snap.is_some() {
        v["memory_source"] = json!("vm-swap");
    }
}

fn queue_view(base: &Path, policy: &Policy, mut v: V, cores: usize, available: Option<u64>) -> V {
    v["admitting"] = json!(held(&base.with_file_name("dev-limit-admission.lock")));
    v["machine_lock"] = json!(held(&base.with_file_name("dev-limit-shared.lock")));
    if v["machine_lock"] == false {
        v["machine_shared"] = json!(conflicts(
            &base.with_file_name(crate::commands::MACHINE),
            libc::LOCK_EX
        ));
    }
    for (scope, file) in crate::commands::mobile::SCOPES {
        v["mobile_locks"][scope] = json!(held(&base.with_file_name(file)));
    }

    let state = scheduler::pool::snapshot(base, cores);
    let usage = state.as_ref().map(|(u, _, _)| u);
    v["pool"] = json!({"busy":usage.map(|u|u.active),"cores":cores,"ram_mib":policy.adaptive["ram_mib"],
            "reserved_cores":usage.map(|u|u.reserved_cores())});
    v["reserved_mib"] = json!(usage.map(|u| u.mib));
    v["room_cores"] = json!(usage.and_then(|u| u.room_cores(&v, &policy.adaptive)));
    if let Some(reserve) = policy.cfg["reserve_mib"].as_u64() {
        v["reserve_mib"] = json!(reserve);
        if let (Some(used), Some(available)) = (usage, available) {
            v["room_mib"] = json!(used.room_mib(available, reserve));
        }
    }
    let (waiting, jobs) = state.map_or((V::Null, V::Null), |(_, waiting, jobs)| {
        (waiting, V::Array(jobs))
    });
    v["waiting"] = waiting;
    v["pool"]["jobs"] = jobs;
    v
}

fn coverage(window: &V) -> &'static str {
    if window["limited"] == true {
        " (partial)"
    } else {
        ""
    }
}

fn wait_details(window: &V, buf: &mut String) {
    let reasons = &window["unstarted_reasons"];
    for group in ["started", "unstarted"] {
        let parts = &window["waits"][group];
        if !parts.is_object() {
            continue; // Existing daily snapshots may predate the breakdown.
        }
        if group == "unstarted" {
            if !reasons
                .as_object()
                .is_some_and(|m| m.values().any(|v| v.as_u64().is_some_and(|n| n > 0)))
            {
                continue;
            }
            *buf += &format!(
                "\n  Unstarted   preflight {}   interrupted {}   timeout {}   other {}",
                reasons["preflight"], reasons["interrupted"], reasons["timeout"], reasons["other"]
            );
        }
        if parts["partial"] != true
            && ["lock_ms", "pressure_ms", "memory_ms", "fairness_ms"]
                .iter()
                .all(|field| parts[*field] == 0)
        {
            continue;
        }
        let partial = if parts["partial"] == true {
            " (partial attribution)"
        } else {
            ""
        };
        *buf += &format!("\n  {group} waits{partial}   lock {}ms   pressure {}ms   memory {}ms (swap {}ms)   fairness {}ms",
            text(&parts["lock_ms"]), text(&parts["pressure_ms"]), text(&parts["memory_ms"]), text(&parts["swap_ms"]), text(&parts["fairness_ms"]));
        let split = &parts["pressure_by_reason"];
        if split.is_object() && parts["pressure_ms"].as_u64().unwrap_or_default() > 0 {
            *buf += &format!("\n    pressure   busy {}ms   CPU room {}ms   thermal/sensors {}ms   slots {}ms   unknown {}ms",
                split["busy"], split["cpu-wait"], split["pressure"], split["slots"], split["unknown"]);
        }
    }
    let locks = &window["lock_contention"];
    if locks["wait_spans"].as_u64().unwrap_or_default() > 0
        || locks["untraced_wait_jobs"].as_u64().unwrap_or_default() > 0
        || locks["truncated_traces"].as_u64().unwrap_or_default() > 0
    {
        *buf += &format!(
            "\n  Lock waits   matched {} of {} intervals ({} partial)   untraced jobs {}   truncated traces {}",
            locks["matched_spans"], locks["wait_spans"], locks["partial_spans"],
            locks["untraced_wait_jobs"], locks["truncated_traces"]
        );
        if let Some(first) = locks["top"].as_array().and_then(|a| a.first()) {
            *buf += &format!(
                "\n    longest overlap   {}   {} #{} held {:.1}ms   waiter #{} overlapped {:.1}ms",
                text(&first["scope"]),
                text(&first["holder_tool"]),
                first["holder_id"],
                first["held_ms"].as_f64().unwrap_or_default(),
                first["waiter_id"],
                first["overlap_ms"].as_f64().unwrap_or_default()
            );
            for side in ["holder", "waiter"] {
                if let Some(rule) = first[format!("{side}_rule")].as_str() {
                    *buf += &format!("   {side} rule {rule}");
                }
            }
            if first["different_worktrees"] == true {
                *buf += "   different worktrees";
            }
        }
    }
}

// Keep each historical metric together on narrow terminals, including
// the swap component of memory time. These rows contain no ANSI codes.
fn wait_rows(window: &V, buf: &mut String, columns: usize) {
    let mut rows = String::new();
    wait_details(window, &mut rows);
    for row in rows.lines().filter(|s| !s.is_empty()) {
        let mut fields = row.split("   ");
        let label = fields.next().unwrap();
        buf.push('\n');
        buf.push_str(label);
        let mut width = label.chars().count();
        for field in fields {
            let n = field.chars().count();
            if width + 3 + n > columns {
                *buf += "\n    ";
                width = 4;
            } else {
                *buf += "   ";
                width += 3;
            }
            *buf += field;
            width += n;
        }
    }
}

fn meter(style: Style, used: &V, total: &V) -> String {
    let (Some(value), Some(capacity)) = (used.as_f64(), total.as_f64().filter(|n| *n > 0.)) else {
        return String::new();
    };
    const WIDTH: usize = 12;
    let n = ((value / capacity).clamp(0., 1.) * WIDTH as f64).round() as usize;
    let filled = "█".repeat(n);
    let empty = "░".repeat(WIDTH - n);
    format!("{}{}   ", style.title(&filled), style.muted(&empty))
}

fn pressure(style: Style, level: &str) -> String {
    match level {
        "nominal" | "normal" => style.ok(level),
        "critical" => style.error(level),
        "warning" | "serious" | "fair" => style.warn(level),
        _ => style.muted(level),
    }
}

fn percent(value: &V) -> String {
    value
        .as_f64()
        .map_or_else(|| "?".into(), |v| format!("{v:.1}%"))
}

fn duration(value: &V) -> String {
    match value.as_u64() {
        Some(ms) if ms >= 60_000 => format!("{}m {:02}s", ms / 60_000, ms / 1000 % 60),
        Some(ms) if ms >= 1000 => format!("{:.1}s", ms as f64 / 1000.),
        Some(ms) => format!("{ms}ms"),
        None => "—".into(),
    }
}

fn locks(v: &V, style: Style) -> (String, String) {
    let lock = |key: &str| match v[key].as_bool() {
        Some(true) => style.warn("busy"),
        Some(false) => "free".into(),
        _ => style.muted("unknown"),
    };
    let machine = if v["machine_lock"] == false
        && (v["machine_shared"] == true
            || crate::commands::mobile::SCOPES
                .iter()
                .any(|(scope, _)| v["mobile_locks"][scope] == true))
    {
        "shared".into()
    } else {
        lock("machine_lock")
    };
    (lock("admitting"), machine)
}

fn clock(stamp: f64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(stamp as i64, 0)
        .single()
        .map(|t| t.format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

fn human(v: &V, style: Style, columns: usize) -> String {
    let pool = &v["pool"];
    let waiting = &v["waiting"];
    let active = format!("{} active", text(&pool["busy"]));
    let pending = format!("{} waiting", text(&waiting["count"]));
    let active = if pool["busy"].is_number() {
        style.ok(&active)
    } else {
        style.muted(&active)
    };
    let pending = if waiting["count"].as_u64().is_some_and(|n| n > 0) {
        style.warn(&pending)
    } else {
        style.muted(&pending)
    };
    let mut buf = format!("{}   {active}   {pending}", style.title("devq   pool"));
    let gap = if columns < 58 { "\n  " } else { "   " };
    let indent = if columns < 58 {
        "\n                "
    } else {
        "   "
    };
    buf += &format!("{gap}workers ≤{}", text(&v["workers"]));
    let running = dashboard::running(v, style, columns, None);
    if !running.is_empty() {
        buf += "\n\n";
        buf += &running.join("\n");
    }
    for (i, head) in waiting["jobs"].as_array().into_iter().flatten().enumerate() {
        let label = if i == 0 { "Oldest" } else { "Waiting" };
        buf += &format!("\n\n{}   {}", style.title(label), text(&head["command"]));
        buf += &format!(
            "\n  Waited        {}   {}\n  Need / room   {} / {} cores{indent}{} / {} MiB",
            duration(&head["wait_ms"]),
            style.warn(wait_reason(head["reason"].as_str().unwrap_or("?"))),
            text(&head["required_cores"]),
            text(&head["room_cores"]),
            text(&head["request_mib"]),
            text(&head["room_mib"])
        );
    }

    let bar = |used: &V, total: &V| {
        if style.terminal && columns >= 72 {
            meter(style, used, total)
        } else {
            String::new()
        }
    };
    buf += &format!(
        "\n\n{}\n  CPU           {}{} / {} cores{indent}{}\n  RAM           {}{} / {} MiB{indent}{}\n  Available     {} MiB RAM",
        style.title("Host usage"),
        bar(&v["used_cores"], &pool["cores"]),
        text(&v["used_cores"]), text(&pool["cores"]), percent(&v["cpu_pct"]),
        bar(&v["used_mib"], &pool["ram_mib"]),
        text(&v["used_mib"]), text(&pool["ram_mib"]), percent(&v["ram_pct"]),
        text(&v["available_mib"]),
    );
    buf += &format!(
        "\n\n{}\n  CPU           {}{} / {} cores{indent}room {} cores\n  RAM           {}{} / {} MiB{indent}room {} MiB",
        style.title("Reserved / host capacity"),
        bar(&pool["reserved_cores"], &pool["cores"]),
        text(&pool["reserved_cores"]),
        text(&pool["cores"]),
        text(&v["room_cores"]),
        bar(&v["reserved_mib"], &pool["ram_mib"]),
        text(&v["reserved_mib"]),
        text(&pool["ram_mib"]),
        text(&v["room_mib"])
    );
    let memory = v["memory"]
        .as_str()
        .or_else(|| v["memory_source"].as_str())
        .unwrap_or("?");
    buf += &format!(
        "\n  Pressure      thermal {}{indent}memory {}",
        pressure(style, v["thermal"].as_str().unwrap_or("?")),
        pressure(style, memory)
    );
    let (admission, machine) = locks(v, style);
    buf += &format!("\n  Locks         admission {admission}{indent}machine {machine}");
    if v["devices_busy"] == true {
        buf += &format!("\n  Devices       {}", style.warn("busy"));
    }
    for (scope, _) in crate::commands::mobile::SCOPES {
        if v["mobile_locks"][scope] == true {
            buf += &format!("\n  Mobile        {scope} {}", style.warn("busy"));
        }
    }
    if let Some(stamp) = v["timestamp"].as_f64() {
        let clock = clock(stamp);
        buf += &format!(
            "\n  {clock}      swap out {} MiB/s",
            text(&v["swapout_mib_s"])
        );
    }

    let fresh = &v["recent_hour"];
    if let Some(n) = fresh["started"]["count"].as_u64() {
        buf += &format!(
            "\n\n{}{}   {n} started",
            style.title("Last hour"),
            coverage(fresh)
        );
        if n > 0 {
            buf += &format!(
                "{gap}wait P95 {}   max {}",
                duration(&fresh["started"]["p95_ms"]),
                duration(&fresh["max_ms"])
            );
            if let Some(quiet) = fresh["quiet_jobs"].as_u64().filter(|&n| n > 0) {
                buf += &format!("{gap}{quiet} quiet");
            }
        }
        wait_rows(fresh, &mut buf, columns);
    }
    let report = &v["latest_review"];
    let last = &report["last_24h"];
    if let Some(n) = last["pool"]["count"].as_u64() {
        let wait = last["pool"]["p95_ms"]
            .as_f64()
            .map_or_else(|| "—".to_owned(), |ms| format!("{}s", ms / 1000.));
        buf += &format!(
            "\n\n{} {}{}   prior 24h\n  Wait P95      pool {wait} (n={n})",
            style.title("Review"),
            text(&report["date"]),
            coverage(last)
        );
    }
    for (key, label) in [
        ("started", "Started"),
        ("started_after_locks", "After locks"),
        ("unstarted", "Unstarted"),
    ] {
        let group = &last[key];
        if let Some(n) = group["count"].as_u64().filter(|&n| n > 0) {
            buf += &format!("\n  {label:<14}{} (n={n})", duration(&group["p95_ms"]));
        }
    }
    wait_rows(last, &mut buf, columns);
    buf
}
struct Reading {
    time: f64,
    stamp: f64,
    cpu: Option<host::Ticks>,
    swap: Option<u64>,
}
impl Reading {
    fn rates(&self, prev: Option<&Self>) -> (Option<f64>, Option<f64>) {
        if let Some(prev) = prev {
            let dt = self.time - prev.time;
            if dt > 0. && dt <= 5. && (self.stamp - prev.stamp - dt).abs() < 1. {
                let swap = self
                    .swap
                    .zip(prev.swap)
                    .and_then(|(a, b)| a.checked_sub(b))
                    .map(|s| (s as f64 * 100. / dt).round_ties_even() / 100.);
                return (host::cpu_percent(prev.cpu, self.cpu), swap);
            }
        }
        (None, None)
    }
}
fn options(flags: &[String], interactive: bool, agent: bool) -> Result<(bool, bool)> {
    let watch = flags.iter().any(|x| x == "--watch");
    let once = flags.iter().any(|x| x == "--once");
    let json = flags.iter().any(|x| x == "--json");
    ensure!(
        !(watch && once) && flags.len() == watch as usize + once as usize + json as usize,
        "usage: devq status [--once|--watch] [--json]"
    );
    let json = json || agent;
    Ok((watch || (interactive && !once && !json), json))
}

pub fn show(base: &Path, policy: &Policy, flags: &[String]) -> Result<i32> {
    show_from(base, flags, |metrics, snap| {
        Ok(view(base, policy, metrics, snap))
    })
}

pub(crate) fn show_from(
    base: &Path,
    flags: &[String],
    frame: impl Fn(V, Option<(u64, u64)>) -> Result<V>,
) -> Result<i32> {
    let style = Style::for_stream(&io::stdout());
    let owns_screen = style.terminal && terminal::foreground(libc::STDOUT_FILENO);
    let interactive = owns_screen && terminal::foreground(libc::STDIN_FILENO);
    let (watch, json) = options(flags, interactive, crate::output::agent())?;
    if watch {
        child::install_handlers()?
    }
    let mut terminal = (watch && !json && owns_screen)
        .then(Terminal::enter)
        .transpose()?;
    let mut trends = dashboard::Trends::default();
    let ascii = std::env::var("DEVQ_ASCII").as_deref() == Ok("1");
    let mut last = None;
    let (mut deadline, mut review) = (0., V::Null);
    let paths = history::log_paths(base);
    let mut recent = history::RecentHour::new(&paths, terminal.is_some());
    let mut day = terminal.as_ref().map(|_| history::RecentDay::new(&paths));
    let mut next_recent = 0.;
    while child::received().is_none() {
        let start = monotonic();
        let stamp = wall();
        if terminal.is_none() && (last.is_none() || start >= deadline) {
            review = history::latest_review(&paths);
            deadline = start + 30.;
        }
        if start >= next_recent || recent.summary.is_null() {
            recent.refresh(stamp);
            if let Some(day) = &mut day {
                day.refresh(stamp);
            }
            next_recent = start + 10.;
        }
        // Take a short CPU sample for a single report or the first screen.
        // Streaming JSON keeps its original unknown first interval. Never
        // sleep while holding a queue lock.
        let mut metrics = if !watch || (terminal.is_some() && last.is_none()) {
            host::sample(None, || {
                std::thread::sleep(Duration::from_millis(50));
                Ok(())
            })?
            .1
        } else {
            json!({"memory":host::memory_level(),"thermal":host::thermal_level()})
        };
        let snap = host::vm_snapshot();
        if watch {
            let reading = Reading {
                time: monotonic(),
                stamp: wall(),
                cpu: host::cpu_ticks(),
                swap: snap.map(|s| s.1),
            };
            let (cpu, swap) = reading.rates(last.as_ref());
            metrics["timestamp"] = json!(reading.stamp);
            if last.is_some() || terminal.is_none() {
                metrics["cpu_pct"] = json!(cpu);
            }
            metrics["swapout_mib_s"] = json!(swap);
            last = Some(reading);
        }
        let mut v = frame(metrics, snap)?;
        // Move both reports into the frame without cloning their nested objects.
        v["latest_review"] = review.take();
        v["recent_hour"] = recent.summary.take();
        if let Some(day) = &mut day {
            v["recent_day"] = day.summary.take();
        }
        let mut stdout = io::stdout().lock();
        if let Some(screen) = &mut terminal {
            let size = style.size();
            let frame = trends.render(&v, style, size, screen.keys());
            let frame = if ascii {
                dashboard::ascii(&frame)
            } else {
                frame
            };
            screen.paint(&mut stdout, size, frame)?;
        } else if json {
            writeln!(stdout, "{v}")?;
        } else {
            writeln!(stdout, "{}", human(&v, style, style.size().0))?;
        }
        stdout.flush()?;
        drop(stdout);
        if !watch {
            break;
        }
        review = v["latest_review"].take();
        recent.summary = v["recent_hour"].take();
        if let Some(day) = &mut day {
            day.summary = v["recent_day"].take();
        }
        // poll, unlike thread::sleep, exits immediately on our interrupt signals.
        let remain = Duration::from_secs_f64((start + 2. - monotonic()).clamp(0., 2.));
        if let Some(screen) = &mut terminal {
            if screen.wait(remain)? {
                break;
            }
        } else if child::received().is_none() {
            unsafe {
                libc::poll(std::ptr::null_mut(), 0, remain.as_millis() as i32);
            }
        }
    }
    Ok(0)
}

fn preview(v: &V, style: Style) -> String {
    let direct = v["lane"] == "direct";
    let mut line = format!(
        "{}   {}   {}",
        style.title("devq   why"),
        style.ok(&text(&v["lane"])),
        text(&v["kind"])
    );
    if let Some(tool) = v["tool"]
        .as_str()
        .filter(|&s| s != "other" && v["kind"] != s)
    {
        line += &format!("   {tool}");
    }
    let reason = match v["reason"].as_str().unwrap_or("?") {
        "git-direct" => "Git operation bypasses the pool",
        "interactive-debug" => "Interactive debugging bypasses the pool",
        "load-balanced" => "Balance workers against current load",
        "resource-history" => "Resource use in previous runs",
        "family-history" => "History from similar commands",
        "operation-history" => "History for this operation",
        "repository-history" => "History from this repository",
        "tool-history" => "History for this tool",
        other => other,
    };
    line += &format!("\n  Reason        {reason}");
    if direct {
        return line;
    }
    line += &format!("\n  Limits        workers ≤{}", text(&v["worker_ceiling"]));
    if let Some(ms) = v["max_wait_ms"].as_u64() {
        line += &format!("   max wait {ms}ms");
    }
    if let Some(locks) = v["locks"].as_array().filter(|l| !l.is_empty()) {
        line += &format!(
            "\n  Locks         {}",
            style.warn(&locks.iter().map(text).collect::<Vec<_>>().join(" then "))
        );
    }
    if let Some(rule) = v["machine_lock_rule"].as_str() {
        line += &format!("   machine rule {rule}");
    }
    if let Some(names) = v["plugins"].as_array().filter(|names| !names.is_empty()) {
        line += &format!(
            "\n  Plugins       {}",
            names.iter().map(text).collect::<Vec<_>>().join(", ")
        );
    }
    if v["pressure_test"] == true {
        line += &format!(
            "\n  Pressure test {}",
            style.warn("Wait for an empty pool and reserve all pool CPU")
        );
    }
    if let Some(p) = v.get("prediction") {
        let unit = if v["required_cores"] == 1 {
            "core"
        } else {
            "cores"
        };
        line += &format!(
            "\n  CPU           {} {unit} at arrival",
            text(&v["required_cores"])
        );
        if p["scaled_workers"].is_number() {
            line += &format!(
                "   {} after 2s at lower parallelism",
                text(&v["settled_cores"])
            );
        } else if v["required_cores"] != v["settled_cores"] {
            line += &format!(
                "   {} after 4s   {} observed burst",
                text(&v["settled_cores"]),
                text(&p["demand_cores"])
            );
        }
        if let Some(trial) = v.get("short_cpu_trial") {
            line += &format!(
                "\n  CPU trial     {} live cores after {}ms of CPU wait   reserve {} cores",
                trial["required_cores"], trial["after_cpu_wait_ms"], trial["original_cores"]
            );
        }
        line += &format!(
            "\n  RAM           {} MiB requested   {} MiB protected",
            text(&v["request_mib"]),
            text(&v["reserve_mib"])
        );
        let unit = if p["samples"] == 1 { "run" } else { "runs" };
        line += &format!("\n  History       {} {unit}", text(&p["samples"]));
        if let Some(source) = p["prior_source"].as_str() {
            line += &format!("   {source} prior (n={})", text(&p["prior_samples"]));
        }
        if p["samples"].as_u64().is_some_and(|n| n > 0) {
            line += &format!(
                "   {} MiB peak   {} cores   {}s",
                text(&p["peak_mib"]),
                text(&p["cpu_cores"]),
                text(&p["seconds"])
            );
        }
    }
    if let Some(cores) = v.get("cores") {
        line += &format!(
            "\n  Host          {cores} cores   {} MiB RAM",
            text(&v["ram_mib"])
        );
    }
    line
}

pub fn decision(v: &V, human: bool) -> Result<i32> {
    if !human {
        return crate::emit(v);
    }
    let mut stdout = io::stdout().lock();
    let style = Style::for_stream(&stdout);
    writeln!(stdout, "{}", preview(v, style))?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn implicit_watch_is_only_for_interactive_human_output() {
        for interactive in [true, false] {
            for agent in [true, false] {
                let parse = |args: &[&str]| {
                    options(
                        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                        interactive,
                        agent,
                    )
                };
                assert_eq!(parse(&[]).unwrap(), (interactive && !agent, agent));
                assert_eq!(parse(&["--once"]).unwrap(), (false, agent));
                assert_eq!(parse(&["--json"]).unwrap(), (false, true));
                assert_eq!(parse(&["--once", "--json"]).unwrap(), (false, true));
                assert_eq!(parse(&["--watch"]).unwrap(), (true, agent));
                assert_eq!(parse(&["--json", "--watch"]).unwrap(), (true, true));
                assert!(parse(&["--once", "--watch"]).is_err());
                assert!(parse(&["--once", "--once"]).is_err());
                assert!(parse(&["--other"]).is_err());
            }
        }
    }
    fn human(v: &V) -> String {
        super::human(v, Style::default(), 80)
    }
    #[test]
    fn a_missing_snapshot_does_not_look_like_an_empty_queue() {
        let busy_gate = json!({"waiting":null,"pool":{"busy":null},"admitting":true});
        assert!(human(&busy_gate).contains("? waiting"));
        assert!(human(&json!({"waiting":{"count":0}})).contains("0 waiting"));
    }

    #[test]
    fn reservations_show_known_fractions_and_leave_missing_readings_blank() {
        let plain = Style::default();
        assert_eq!(meter(plain, &json!(2.5), &json!(10)), "███░░░░░░░░░   ");
        assert_eq!(meter(plain, &json!(0), &json!(8)), "░░░░░░░░░░░░   ");
        assert_eq!(meter(plain, &V::Null, &json!(8)), "");
        assert_eq!(meter(plain, &json!(0), &json!(0)), "");
    }

    #[test]
    fn oldest_wait_and_unknown_room_are_visible_before_the_resource_summary() {
        let report = json!({"waiting":{"count":2,"jobs":[
            {"reason":"cpu-wait","wait_ms":65000,"required_cores":3,"room_cores":null,
            "request_mib":2048,"room_mib":3000}]}});
        let compact = super::human(&report, Style::default(), 44);
        let (head, _) = compact.split_once("Reserved / host").unwrap();
        assert!(head.contains("2 waiting"));
        assert!(head.contains("1m 05s   CPU budget"));
        assert!(head.contains("3 / ? cores\n                2048 / 3000 MiB"));
        assert!(compact.lines().all(|s| s.chars().count() <= 44));
    }

    #[test]
    fn both_windows_label_partial_waits_and_unstarted_outcomes() {
        let reasons = json!({"preflight":1,"interrupted":2,"timeout":3,"other":0});
        let window = json!({"limited":true,"started":{"count":1,"p95_ms":120},
            "pool":{"count":7,"p95_ms":120},
            "waits":{"started":{"memory_ms":110,"swap_ms":25,"partial":true},"unstarted":{}},
            "unstarted_reasons":reasons});
        let report = human(
            &json!({"recent_hour":window,"latest_review":{"date":"2026-11-30","last_24h":window}}),
        );
        assert_eq!(report.matches("(partial)").count(), 2);
        assert_eq!(report.matches("memory 110ms (swap 25ms)").count(), 2);
        assert_eq!(report.matches("preflight 1").count(), 2);
        assert_eq!(report.matches("interrupted 2").count(), 2);
        assert_eq!(report.matches("timeout 3").count(), 2);
    }

    #[test]
    fn show_reason_totals_and_longest_conflict_without_naming_missing_holders() {
        let mut w = json!({"waits":{"started":{"pressure_ms":12,"pressure_by_reason":
            {"busy":1,"cpu-wait":2,"pressure":3,"slots":4,"unknown":2}}},
            "lock_contention":{"wait_spans":1,"matched_spans":1,"untraced_wait_jobs":2,
                "partial_spans":1,"truncated_traces":3,
                "top":[{"scope":"machine","holder_tool":"jest","holder_id":123,"waiter_id":456,
                "held_ms":251.25,"overlap_ms":120.}] }});
        let mut out = String::new();
        wait_details(&w, &mut out);
        assert!(
            out.contains("busy 1ms   CPU room 2ms   thermal/sensors 3ms   slots 4ms   unknown 2ms")
        );
        assert!(out.contains("machine   jest #123 held 251.2ms   waiter #456 overlapped 120.0ms"));
        assert!(out.contains("matched 1 of 1 intervals (1 partial)"));
        assert!(!out.contains("holder rule"));
        w["lock_contention"]["top"][0]["holder_rule"] = json!("browser");
        w["lock_contention"]["top"][0]["waiter_rule"] = json!("explicit");
        let mut labelled = String::new();
        wait_details(&w, &mut labelled);
        assert!(labelled.contains("holder rule browser   waiter rule explicit"));
        w["lock_contention"]["top"] = json!([]);
        w["lock_contention"]["wait_spans"] = json!(0);
        w["lock_contention"]["matched_spans"] = json!(0);
        out.clear();
        wait_details(&w, &mut out);
        assert!(out.contains("untraced jobs 2"));
        assert!(out.contains("truncated traces 3"));
        assert!(!out.contains("longest overlap"));
    }

    #[test]
    fn pooled_status_does_not_mix_prior_lane_percentiles() {
        let d = tempfile::tempdir().unwrap();
        let p = Policy::parse(json!({})).unwrap();
        let machine = d.path().join("dev-limit-shared.lock");
        std::os::unix::fs::symlink("missing", &machine).unwrap();
        let mut state = view(&d.path().join("queue"), &p, json!({}), None);
        state["latest_review"] = json!({"last_24h":{"light":{"count":5,"p95_ms":200}}});
        assert_eq!(state["machine_lock"], V::Null);
        assert_eq!(state["pool"]["busy"], 0);
        assert_eq!(state["reserved_mib"], 0);
        assert!(state["used_mib"].is_null() && state["used_cores"].is_null());
        assert!(state["room_cores"].is_null() && state["ram_pct"].is_null());
        assert!(!human(&state).contains("light"));
        state["memory"] = V::Null;
        state["memory_source"] = json!("vm-swap");
        assert!(human(&state).contains("memory vm-swap"));
        state["latest_review"]["last_24h"] = json!({"pool":{"count":2,"p95_ms":300}});
        assert!(human(&state).contains("pool 0.3s (n=2)"));
    }
    #[test]
    fn watch_requires_fresh_samples() {
        let first = Reading {
            time: 1.,
            stamp: 100.,
            cpu: Some([0; 4]),
            swap: Some(2),
        };
        let mut r = Reading {
            time: 3.,
            stamp: 102.,
            cpu: Some([20, 0, 80, 0]),
            swap: Some(8),
        };
        assert_eq!(r.rates(None), (None, None));
        assert_eq!(r.rates(Some(&first)), (Some(20.), Some(3.)));
        r.stamp += 100.;
        assert_eq!(r.rates(Some(&first)), (None, None));
    }
}
