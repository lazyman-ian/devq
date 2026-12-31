use super::{cells, duration, memory, pair, text, wait_reason, Style, V};

fn shorten(label: &str, width: usize) -> String {
    if label.len() <= width {
        label.to_owned()
    } else {
        // Command summaries contain only single-cell ASCII.
        format!("{}...", &label[..width.saturating_sub(3)])
    }
}

// The live display has a finite row budget. A single report lists every
// slot and puts long commands on their own line instead of cutting them off.
pub(in crate::status) fn running(
    v: &V,
    s: Style,
    width: usize,
    limit: Option<usize>,
) -> Vec<String> {
    let Some(jobs) = v["pool"]["jobs"].as_array().filter(|a| !a.is_empty()) else {
        return Vec::new();
    };
    let budget = limit.unwrap_or(jobs.len());
    let shown = if jobs.len() > budget {
        budget.saturating_sub(1).max(1)
    } else {
        jobs.len()
    };
    let mut continuations = budget.saturating_sub(jobs.len());
    let wide = width >= 92;
    let resources = width >= 62;
    let live = limit.is_some();
    let title = if wide {
        "Worker cap  Reserved CPU  Reserved RAM    Elapsed"
    } else if resources {
        "Worker cap  Cores      RAM  Elapsed"
    } else if width >= 40 {
        "Cap    Elapsed"
    } else {
        "Cap"
    };
    let columns = width.saturating_sub(title.len() + 8);
    let heading = if width >= 26 {
        "Slot  Running command"
    } else {
        "Slot  Command"
    };
    let mut rows = vec![pair(&s.title(heading), &s.muted(title), width)];
    for job in &jobs[..shown] {
        let slot = format!("{:>4}  ", text(&job["slot"]));
        let label = job["command"].as_str().unwrap_or("?");
        let workers = text(&job["workers"]);
        let age = duration(&job["elapsed_ms"]);
        let cpu = text(&job["reserved_cores"]);
        let ram = memory(&job["reserved_mib"]);
        let numbers = if wide {
            format!("{workers:>10}  {cpu:>6} cores  {ram:>12}  {age:>9}")
        } else if resources {
            format!("{workers:>10}  {cpu:>5} {ram:>8}  {age:>7}")
        } else if width >= 40 {
            format!("{workers:>3}  {age:>9}")
        } else {
            workers
        };
        let columns = columns.min(width.saturating_sub(numbers.len() + 8));
        let slot = s.ok(&slot);
        if label.len() <= columns {
            rows.push(pair(&format!("{slot}{label}"), &numbers, width));
        } else if !live {
            rows.push(format!("{slot}{label}"));
            rows.push(format!("{numbers:>width$}"));
        } else if let Some(split) = label[..columns]
            .rfind(" -")
            .or_else(|| label[..columns].rfind(' '))
            .filter(|_| continuations > 0)
        {
            // Keep switches and their values readable on the next line.
            continuations -= 1;
            rows.push(pair(&format!("{slot}{}", &label[..split]), &numbers, width));
            rows.push(format!(
                "      {}",
                shorten(&label[split + 1..], width.saturating_sub(6))
            ));
        } else {
            rows.push(pair(
                &format!("{slot}{}", shorten(label, columns)),
                &numbers,
                width,
            ));
        }
        if !live && !resources {
            rows.push(format!("      Reserved  {cpu} cores   {ram}"));
        }
    }
    if shown < jobs.len() {
        rows.push(s.muted(&format!("      +{} more running", jobs.len() - shown)));
    }
    rows
}

pub(super) fn waiting(v: &V, s: Style, width: usize, limit: usize) -> Vec<String> {
    let Some(jobs) = v["waiting"]["jobs"].as_array() else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for (i, job) in jobs.iter().take(limit).enumerate() {
        let reason = wait_reason(job["reason"].as_str().unwrap_or("?"));
        let age = duration(&job["wait_ms"]);
        let command = job["command"].as_str().unwrap_or("?");
        let label = if i == 0 {
            s.title("Waiting")
        } else {
            "       ".into()
        };
        let room = width.saturating_sub(14 + age.len() + reason.len());
        if room >= 12 {
            rows.push(pair(
                &format!("{label}  {}", shorten(command, room)),
                &format!("{age}   {}", s.warn(reason)),
                width,
            ));
        } else {
            let command = shorten(command, width.saturating_sub(11 + age.len()));
            rows.push(pair(&format!("{label}  {command}"), &age, width));
            rows.push(s.warn(reason));
        }
        if i == 0 {
            let cpu = format!(
                "{} / {} cores",
                text(&job["required_cores"]),
                text(&job["room_cores"])
            );
            let ram = format!(
                "{} / {}",
                memory(&job["request_mib"]),
                memory(&job["room_mib"])
            );
            let line = format!("Need / room  {cpu}   {ram}");
            if cells(&line).count() <= width {
                rows.push(line);
            } else {
                rows.push(format!("Need / room  {cpu}"));
                rows.push(format!("             {ram}"));
            }
        }
    }
    if jobs.len() > limit {
        rows.push(s.muted(&format!("         +{} more waiting", jobs.len() - limit)));
    }
    rows
}
