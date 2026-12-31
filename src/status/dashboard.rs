//! One foreground session. Trends are bounded, and never written to disk.
mod history;
mod jobs;
use super::{duration, locks, pressure, text, wait_reason, Style, V};
pub(super) use jobs::running;
use std::collections::VecDeque;

const SAMPLES: usize = 60;
#[derive(Default)]
pub(super) struct Trends {
    points: VecDeque<[Option<f64>; 4]>,
}

// Some terminals give box drawing and block elements two cells. Map each
// glyph to one ASCII cell without changing the layout or ANSI palette.
pub(super) fn ascii(frame: &str) -> String {
    frame
        .chars()
        .map(|c| match c {
            '●' => '*',
            '·' => '.',
            '─' | '—' => '-',
            '▁' => '_',
            '▂' => ':',
            '▃' => '=',
            '▄' => '+',
            '▅' => '*',
            '▆' => '#',
            '▇' => '%',
            '█' => '@',
            '▉'..='▏' => '|',
            _ if c.is_ascii() => c,
            _ => '?',
        })
        .collect()
}

// Only our SGR escapes and single-cell glyphs occur in these rows. Clip before
// the terminal can wrap, without splitting a style sequence or leaking a color.
fn cells(row: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut sgr = false;
    row.char_indices().filter(move |&(_, ch)| {
        if sgr {
            sgr = ch != 'm';
            false
        } else {
            sgr = ch == '\x1b';
            !sgr
        }
    })
}

fn fit(row: &str, width: usize) -> String {
    match cells(row).nth(width) {
        Some((i, _)) => {
            let reset = if row[..i].contains('\x1b') {
                "\x1b[0m"
            } else {
                ""
            };
            format!("{}{reset}", &row[..i])
        }
        None => row.into(),
    }
}

fn pair(left: &str, right: &str, width: usize) -> String {
    let used = cells(left).count() + cells(right).count();
    if used + 2 > width {
        left.into()
    } else {
        format!("{left}{}{right}", " ".repeat(width - used))
    }
}

fn section(s: Style, label: &str, note: &str, width: usize) -> String {
    let title = s.title(label);
    let room = width.saturating_sub(label.chars().count() + 1);
    let note = if note.is_empty() || note.len() + 4 > room {
        String::new()
    } else {
        format!("  {note}")
    };
    format!("{title} {}{note}", s.muted(&"─".repeat(room - note.len())))
}

fn memory(value: &V) -> String {
    match value.as_u64() {
        None => "?".into(),
        Some(n) if n < 1024 => format!("{n} MiB"),
        Some(n) if n % 1024 == 0 => format!("{} GiB", n / 1024),
        Some(n) => format!("{:.1} GiB", n as f64 / 1024.),
    }
}

// Eighth-cell precision keeps small, non-zero claims visible on large hosts.
fn bar(style: Style, used: &V, total: &V, width: usize) -> String {
    let (Some(n), Some(d)) = (used.as_f64(), total.as_f64().filter(|&d| d > 0.)) else {
        return style.muted(&"·".repeat(width));
    };
    let units = (n / d * (8 * width) as f64).ceil() as usize;
    let mut fill = "█".repeat((units / 8).min(width));
    let mut count = fill.chars().count();
    if count < width && !units.is_multiple_of(8) {
        fill.push([' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'][units % 8]);
        count += 1;
    }
    format!(
        "{}{}",
        style.title(&fill),
        style.muted(&"─".repeat(width - count))
    )
}

// At 100 usable cells the 24 history bars can each occupy two cells,
// leaving at least 48 for the comparison table.
fn columns(width: usize) -> (usize, usize) {
    let right = if width >= 100 {
        48
    } else {
        (width - 52).clamp(24, 34)
    };
    (width - right - 4, right)
}

fn resources(v: &V, s: Style, width: usize) -> Vec<String> {
    let pool = &v["pool"];
    let wide = width >= 72;
    let span = if wide { (width - 4) / 2 } else { width };
    let meter_width = span.saturating_sub(if wide { 27 } else { 32 });
    let meter = |name: &str, used: &V, total: &V, value: String| {
        let line = if meter_width >= 4 {
            format!("{name}  {}", bar(s, used, total, meter_width))
        } else {
            name.into()
        };
        pair(&line, &value, span)
    };
    let host = [
        meter(
            if wide { "CPU" } else { "Host CPU" },
            &v["used_cores"],
            &pool["cores"],
            format!(
                "{:>6}  {:>11}",
                super::percent(&v["cpu_pct"]),
                format!("{} cores", text(&v["used_cores"]))
            ),
        ),
        meter(
            if wide { "RAM" } else { "Host RAM" },
            &v["used_mib"],
            &pool["ram_mib"],
            format!(
                "{:>6}  {:>11}",
                super::percent(&v["ram_pct"]),
                memory(&v["used_mib"])
            ),
        ),
    ];
    let reserved = [
        meter(
            if wide { "CPU" } else { "devq CPU" },
            &pool["reserved_cores"],
            &pool["cores"],
            format!(
                "{} / {} cores",
                text(&pool["reserved_cores"]),
                text(&pool["cores"])
            ),
        ),
        meter(
            if wide { "RAM" } else { "devq RAM" },
            &v["reserved_mib"],
            &pool["ram_mib"],
            format!(
                "{} / {}",
                memory(&v["reserved_mib"]),
                memory(&pool["ram_mib"])
            ),
        ),
    ];
    let available = pair("Available RAM", &memory(&v["available_mib"]), span);
    let room = pair(
        "Pool room",
        &format!(
            "{} cores   {}",
            text(&v["room_cores"]),
            memory(&v["room_mib"])
        ),
        span,
    );
    let mut rows = if wide {
        let mut lines = vec![format!(
            "{}    {}",
            section(s, "Host usage", "", span),
            section(s, "Reserved by devq", "", span)
        )];
        for (left, right) in host.into_iter().zip(reserved) {
            lines.push(format!("{left}    {right}"));
        }
        lines.push(format!("{available}    {room}"));
        lines
    } else {
        let mut lines = Vec::new();
        lines.extend(host);
        lines.extend(reserved);
        lines.extend([available, room]);
        lines
    };
    let level = |key: &str| pressure(s, v[key].as_str().unwrap_or("?"));
    let thermal = level("thermal");
    let memory = level(if v["memory"].is_null() {
        "memory_source"
    } else {
        "memory"
    });
    let swap = v["swapout_mib_s"]
        .as_f64()
        .map_or_else(|| "?".into(), |n| format!("{n} MiB/s"));
    let pressure = format!("Thermal {thermal}   Memory {memory}");
    let swap = format!("Swap out {swap}");
    if cells(&pressure).count() + swap.len() + 2 <= width {
        rows.push(pair(&pressure, &swap, width));
    } else {
        rows.extend([pressure, swap]);
    }
    let (admission, machine) = locks(v, s);
    rows.push(format!("Locks  machine {machine}  admission {admission}"));
    if v["devices_busy"] == true {
        rows.push(format!("Busy    {}", s.warn("devices")));
    }
    let mobile: Vec<_> = crate::commands::mobile::SCOPES
        .iter()
        .filter_map(|(scope, _)| (v["mobile_locks"][scope] == true).then_some(*scope))
        .collect();
    if !mobile.is_empty() {
        rows.push(format!("Busy    {}", s.warn(&mobile.join("  "))));
    }
    rows
}

fn waits(hour: &V, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let waits = &hour["waits"]["started"];
    let mut totals = Vec::new();
    for (key, label) in [
        ("lock_ms", "locks"),
        ("pressure_ms", "pressure"),
        ("memory_ms", "memory"),
        ("fairness_ms", "fairness"),
    ] {
        if waits[key].as_u64().is_some_and(|n| n > 0) {
            totals.push(format!("{label} {}", duration(&waits[key])));
        }
    }
    if !totals.is_empty() {
        let partial = if waits["partial"] == true {
            " (partial)"
        } else {
            ""
        };
        let mut line = format!("1h waits{partial}");
        for total in totals {
            if line.len() + 3 + total.len() > width {
                rows.push(line);
                line = String::new();
            }
            line += &format!("   {total}");
        }
        rows.push(line);
    }
    rows
}

impl Trends {
    fn activity(&self, s: Style, width: usize) -> Vec<String> {
        let mut rows = vec![section(s, "Activity", "2s per sample", width)];
        let show_peak = width >= 52;
        let span = width
            .saturating_sub(if show_peak { 34 } else { 20 })
            .min(SAMPLES);
        for (i, label) in ["Host CPU", "Host RAM", "Active", "Waiting"]
            .into_iter()
            .enumerate()
        {
            let values = self.points.iter().rev().take(span).map(|p| p[i]);
            let peak = values.clone().flatten().reduce(f64::max);
            let scale = if i < 2 {
                100.
            } else {
                peak.unwrap_or_default().max(1.)
            };
            let graph: String = values
                .rev()
                .map(|n| match n {
                    None => '?',
                    Some(0.) => '─',
                    Some(v) => ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█']
                        [((v / scale * 8.).ceil() as usize).clamp(1, 8) - 1],
                })
                .collect();
            let val = |n: f64| {
                if i < 2 {
                    format!("{n:.1}%")
                } else {
                    n.to_string()
                }
            };
            let now = self.points.back().unwrap()[i].map_or_else(|| "?".into(), val);
            let dots = s.muted(&"·".repeat(span - graph.chars().count()));
            let plot = if peak.unwrap_or_default() == 0. {
                s.muted(&graph)
            } else {
                match i {
                    0 | 1 => s.title(&graph),
                    2 => s.ok(&graph),
                    _ => s.warn(&graph),
                }
            };
            let row = format!("{label:<8} {now:>7}    {dots}{plot}");
            rows.push(if show_peak {
                let top = peak.map_or_else(|| "?".into(), val);
                pair(&row, &format!("{} {top:>6}", s.muted("peak")), width)
            } else {
                row
            });
        }
        rows
    }

    pub(super) fn render(&mut self, v: &V, s: Style, size: (usize, usize), keys: bool) -> String {
        let (cols, height) = size;
        let width = cols.saturating_sub(2).min(116);
        let waiting = &v["waiting"];
        let busy = &v["pool"]["busy"];
        if self.points.len() == SAMPLES {
            self.points.pop_front();
        }
        self.points.push_back([
            v["cpu_pct"].as_f64(),
            v["ram_pct"].as_f64(),
            busy.as_f64(),
            waiting["count"].as_f64(),
        ]);

        let clock = super::clock(v["timestamp"].as_f64().unwrap_or_default());
        let active = format!("{} active", text(busy));
        let pending = format!("{} waiting", text(&waiting["count"]));
        let live = if width >= 47 {
            s.ok("  ● LIVE  ")
        } else {
            String::new()
        };
        let header = format!(
            "{}{live}  {}  {}",
            s.title("devq"),
            if busy.is_number() {
                s.ok(&active)
            } else {
                active
            },
            if waiting["count"].as_u64().is_some_and(|n| n > 0) {
                s.warn(&pending)
            } else {
                pending
            }
        );
        let clock = if width >= 65 {
            format!(
                "{}    {clock}",
                s.muted(&format!("max {} workers", text(&v["workers"])))
            )
        } else {
            clock
        };
        let mut blocks = vec![vec![pair(&header, &clock, width)]];
        let pending = jobs::waiting(v, s, width, if height >= 24 { 3 } else { 1 });
        // Keep the host and reservation meters even with long command names.
        // Leave the rest of a normal screen for trends and recent waits.
        let meters = if width >= 72 { 3 } else { 4 };
        let available = height.saturating_sub(3 + meters + pending.len());
        let budget = height.saturating_sub(15).max(3).min(available).max(2);
        let running = running(v, s, width, Some(budget));
        if !running.is_empty() {
            blocks.push(running);
        }
        if !pending.is_empty() {
            blocks.push(pending);
        }
        let resource_index = blocks.len();
        blocks.push(resources(v, s, width));
        let mut room = height.saturating_sub(1 + blocks.iter().map(Vec::len).sum::<usize>());
        let activity = self.activity(s, width);
        if room >= activity.len() {
            room -= activity.len();
            blocks.push(activity);
        }
        if room >= 2 {
            let history = history::rows(&v["recent_hour"], &v["recent_day"], s, width, room);
            if !history.is_empty() {
                blocks.push(history);
            }
        }
        let quit = if keys { "q  Quit" } else { "Ctrl-C  Quit" };
        let footer = pair(
            &s.title(quit),
            &s.muted("Full report  devq status --once"),
            width,
        );
        // Remove spacing first. Keep the exit key visible and never strand a
        // section heading on the last available line.
        let gaps = height.saturating_sub(1 + blocks.iter().map(Vec::len).sum::<usize>());
        let full_spacing = gaps >= blocks.len();
        let mut rows = Vec::new();
        for (index, block) in blocks.into_iter().enumerate() {
            let remaining = height.saturating_sub(rows.len() + 1);
            if remaining < block.len().min(2) {
                break;
            }
            rows.extend(block.into_iter().take(remaining));
            if full_spacing
                || gaps > 0 && index + 1 == resource_index
                || gaps > 1 && index == 0 && resource_index > 1
            {
                rows.push(String::new());
            }
        }
        rows.push(footer);
        rows.into_iter()
            .map(|row| {
                if row.is_empty() {
                    row
                } else {
                    format!(" {}", fit(&row, width))
                }
            })
            .collect::<Vec<_>>()
            .join(super::terminal::ROW_BREAK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot() -> V {
        json!({"pool":{"busy":2,"cores":18,"reserved_cores":2.25,"ram_mib":131072},
            "workers":15, "waiting":{"count":1,"jobs":[{"reason":"cpu-wait","wait_ms":65000,
                "required_cores":3,"room_cores":null,"request_mib":2048,"room_mib":3072}]},
            "cpu_pct":12.5, "swapout_mib_s":0.5, "reserved_mib":640, "room_mib":44580,
            "memory":"critical", "thermal":"serious", "machine_lock":false, "admitting":true,
            "mobile_locks":{"ios-device":true},
            "recent_hour":{"limited":true,"started":{"count":62,"p95_ms":6100},"max_ms":80000,
                "waits":{"started":{"lock_ms":126561,"pressure_ms":15118,"partial":true}},
                "unstarted":1,"lock_contention":{"top":[{"holder_id":123456789}]}},
            "recent_day":{"started":{"count":1809,"p95_ms":11800},"max_ms":131200,"unstarted":22,
                "buckets":[12,8,5,1,0,0,0,0,4,30,46,60,24,132,170,170,161,230,125,96,188,160,125,62]},
            "latest_review":{"date":"2001-01-02"}})
    }

    #[test]
    fn live_jobs_and_host_load_are_visible_together_even_in_a_split_pane() {
        let mut v = snapshot();
        v["pool"]["jobs"] = json!([
            {"slot":1, "command":"go test -p=2", "workers":2, "elapsed_ms":3200,
                "reserved_cores":2, "reserved_mib":512},
            {"slot":3, "command":"cargo check", "workers":1, "elapsed_ms":1000,
                "reserved_cores":0.25, "reserved_mib":128}
        ]);
        v["waiting"]["jobs"][0]["command"] = json!("pnpm verify");
        v["used_cores"] = json!(2.25);
        v["used_mib"] = json!(98304);
        v["ram_pct"] = json!(75.);
        for size in [(108, 30), (80, 24), (48, 18)] {
            let frame = Trends::default().render(&v, Style::default(), size, true);
            for item in [
                "go test -p=2",
                "cargo check",
                "pnpm verify",
                "CPU budget",
                "12.5%",
                "75.0%",
                "96 GiB",
                "640 MiB",
                "q  Quit",
            ] {
                assert!(frame.contains(item), "{item} missing from {frame}");
            }
            if size.0 >= 80 {
                let row = frame.lines().find(|r| r.contains("go test")).unwrap();
                assert!(row.contains("512 MiB") && row.contains("3.2s"), "{row}");
            }
        }
    }

    #[test]
    fn worker_limits_fit_a_standard_terminal_and_keep_column_labels_when_resized() {
        let mut v = snapshot();
        let command = "swift test --num-workers 3 --jobs 3";
        v["pool"]["jobs"] = json!([{ "slot": 1, "command": command, "workers": 3,
            "elapsed_ms": 4200, "reserved_cores": 2.25, "reserved_mib": 640 }]);
        for cols in 70..=120 {
            let frame = Trends::default().render(&v, Style::default(), (cols, 24), true);
            let header = frame
                .lines()
                .find(|r| r.contains("Running command"))
                .unwrap();
            assert!(
                header.contains("Worker cap") && header.contains("RAM"),
                "{cols} {header}"
            );
            assert!(
                frame.contains("--jobs 3") && frame.contains("4.2s"),
                "{cols} {frame}"
            );
            if cols >= 80 {
                assert!(frame.contains(command), "{cols} {frame}");
            }
        }
    }

    #[test]
    fn a_busy_queue_keeps_both_host_and_pool_values_and_reports_hidden_jobs() {
        let mut v = snapshot();
        v["pool"]["busy"] = json!(12);
        v["pool"]["jobs"] = json!(vec![
            json!({
                "command":"xcodebuild test -jobs 3 -maximum-parallel-testing-workers 3",
                "slot":1, "workers":3, "elapsed_ms":4000, "reserved_cores":1, "reserved_mib":128
            });
            12
        ]);
        v["used_cores"] = json!(2.25);
        v["used_mib"] = json!(98304);
        v["ram_pct"] = json!(75.);
        for size in [(80, 24), (48, 18), (38, 14)] {
            let frame = Trends::default().render(&v, Style::default(), size, true);
            for item in [
                "xcodebuild",
                "more running",
                "12.5%",
                "75.0%",
                "640 MiB",
                "q  Quit",
            ] {
                assert!(frame.contains(item), "{item} missing from {frame}");
            }
        }
    }

    #[test]
    fn prioritizes_live_waits_and_keeps_long_diagnostics_out_of_the_frame() {
        let mut trends = Trends::default();
        let frame = trends.render(&snapshot(), Style::default(), (100, 24), true);
        for item in [
            "2 active",
            "1 waiting",
            "max 15 workers",
            "1m 05s",
            "CPU budget",
            "3 / ? cores",
            "2 GiB / 3 GiB",
            "640 MiB / 128 GiB",
            "43.5 GiB",
            "2.25 / 18 cores",
            "critical",
            "serious",
            "0.5 MiB/s",
            "machine shared",
            "ios-device",
            "12.5%",
            "Last hour*",
            "Last 24h",
            "* partial",
            "P95 wait",
            "6.1s",
            "11.8s",
            "1m 20s",
            "2m 11s",
            "Finished/h",
            "peak 230",
            "1h waits (partial)",
            "locks 2m 06s",
            "pressure 15.1s",
            "q  Quit",
            "devq status --once",
        ] {
            assert!(frame.contains(item), "{item} missing from {frame}");
        }
        assert!(!frame.contains("123456789") && !frame.contains("2001-01-02"));
        assert!(frame.find("CPU budget") < frame.find("Reserved by devq"));
    }

    #[test]
    fn ascii_fallback_preserves_layout_and_styles() {
        let frame = Trends::default().render(&snapshot(), Style::default(), (80, 24), true);
        let plain = ascii(&frame);
        assert!(plain.is_ascii() && plain.contains("* LIVE") && plain.contains("max 15 workers"));
        assert_eq!(plain.len(), frame.chars().count());
        assert_eq!(
            ascii("\x1b[32m▁▂▃▄▅▆▇█\x1b[0m ▏—◇"),
            "\x1b[32m_:=+*#%@\x1b[0m |-?"
        );
    }

    #[test]
    fn completed_wait_totals_do_not_double_count_swap() {
        let hour = json!({"started":{"count":1,"p95_ms":750},"max_ms":750,
            "waits":{"started":{"memory_ms":500,"swap_ms":200,"fairness_ms":250}}});
        let rows = waits(&hour, 80);
        assert_eq!(
            rows.last().unwrap(),
            "1h waits   memory 500ms   fairness 250ms"
        );
    }

    #[test]
    fn missing_readings_stay_unknown_and_zero_is_a_real_sample() {
        let mut trends = Trends::default();
        let missing = trends.render(
            &json!({"memory_source":"vm-swap"}),
            Style::default(),
            (100, 24),
            false,
        );
        for item in [
            "? active",
            "? waiting",
            "vm-swap",
            "Ctrl-C  Quit",
            "peak      ?",
        ] {
            assert!(missing.contains(item), "{missing}");
        }
        assert!(!missing.contains("0.0%") && !missing.contains("Last hour"));
        let zero = trends.render(
            &json!({"cpu_pct":0,"waiting":{"count":0},"pool":{"busy":0},
            "recent_hour":{"started":{"count":0}, "unstarted":0},
            "recent_day":{"started":{"count":0}, "unstarted":0, "buckets":vec![0;24]}}),
            Style::default(),
            (100, 24),
            true,
        );
        assert!(zero.contains("?─") && zero.contains("0.0%") && zero.contains("Last 24h"));
        assert!(zero.contains("peak 0") && !zero.contains("Oldest"));
    }

    #[test]
    fn trends_follow_samples_and_discard_old_peaks() {
        let mut trends = Trends::default();
        let mut render = |cpu: f64| {
            trends.render(
                &json!({"cpu_pct":cpu, "waiting":{"count":1},
            "pool":{"busy":1}}),
                Style::default(),
                (105, 24),
                true,
            )
        };
        render(100.);
        let next = render(12.5);
        assert!(next.contains("█▁") && next.contains("peak 100.0%"));
        for _ in 2..SAMPLES {
            render(25.);
        }
        let last = render(50.);
        assert!(last.contains("▂▄") && last.contains("peak  50.0%"));
        assert!(!last.contains("100.0%"));
        assert_eq!(trends.points.len(), SAMPLES);
    }

    #[test]
    fn resizing_keeps_whole_rows_and_the_exit_key_visible() {
        let mut trends = Trends::default();
        let mut v = snapshot();
        v["waiting"]["jobs"][0]["reason"] = json!("pressure");
        for size in [
            (120, 30),
            (80, 24),
            (48, 22),
            (38, 14),
            (32, 8),
            (20, 4),
            (12, 1),
            (105, 25),
        ] {
            let frame = trends.render(&v, Style::default(), size, true);
            let lines: Vec<_> = frame.split("\x1b[K\r\n").collect();
            assert!(lines.len() <= size.1 && lines.last().unwrap().contains("q  Quit"));
            assert!(lines.iter().all(|line| cells(line).count() < size.0));
            if size.0 >= 38 {
                assert!(
                    frame.contains("1 waiting")
                        && frame.contains("Thermal pressure or missing sensors")
                );
                assert!(frame.contains("Host CPU"));
            }
        }
        assert_eq!(fit("ab█", 2), "ab");
        assert_eq!(fit("\x1b[32mab█\x1b[0m", 2), "\x1b[32mab\x1b[0m");
    }

    #[test]
    fn reservation_bars_distinguish_missing_zero_small_and_oversubscribed() {
        let draw = |used: u64, total: u64| bar(Style::default(), &json!(used), &json!(total), 4);
        assert_eq!(draw(0, 0), "····");
        assert_eq!(draw(0, 100), "────");
        assert_eq!(draw(1, 100), "▏───");
        assert_eq!(draw(3, 8), "█▌──");
        assert_eq!(draw(120, 100), "████");
    }
}
