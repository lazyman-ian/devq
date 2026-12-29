//! Compare intervals with a common finish-time boundary. The dated daily
//! review in --once is independent of both rolling windows.
use super::{cells, duration, pair, section, text, Style, V};

fn wait(ms: &V) -> String {
    match ms.as_u64() {
        Some(n) if n >= 86_400_000 => format!("{}d", n / 86_400_000),
        Some(n) if n >= 3_600_000 => format!("{}h {:02}m", n / 3_600_000, n / 60_000 % 60),
        _ => duration(ms),
    }
}

fn label(name: &str, window: &V, s: Style) -> String {
    if window["limited"] == true {
        s.warn(&format!("{name}*"))
    } else {
        name.to_owned()
    }
}

fn table(hour: &V, day: &V, s: Style, width: usize) -> Vec<String> {
    let partial = hour["limited"] == true || day["limited"] == true;
    let note = if partial { "* partial" } else { "" };
    let wide = width >= 48;
    let mut rows = vec![section(s, "History", note, width)];
    // Reserve matching columns for both windows. Drop max first in narrow panes.
    let (started, p95, max, stopped) = if wide {
        let gap = (width - 48) / 4;
        (9 + gap, 10 + gap, 9 + gap, 10 + gap)
    } else {
        (8, 9, if width >= 38 { 9 } else { 0 }, 8)
    };
    let pad = width.saturating_sub(started + p95 + max + stopped);
    let line = |name: &str, n: &str, p: &str, m: &str, u: &str| {
        let spaces = " ".repeat(pad.saturating_sub(cells(name).count()));
        let max = if max == 0 {
            String::new()
        } else {
            format!("{m:>max$}")
        };
        let count = format!("{n:>started$}");
        let skipped = format!("{u:>stopped$}");
        let count = if !name.is_empty() && n != "0" {
            s.ok(&count)
        } else {
            count
        };
        let skipped = if !name.is_empty() && u != "0" {
            s.warn(&skipped)
        } else {
            skipped
        };
        format!("{name}{spaces}{count}{p:>p95$}{max}{skipped}")
    };
    rows.push(s.muted(&line(
        "",
        "Started",
        "P95 wait",
        if wide { "Longest" } else { "Max" },
        if wide { "No start" } else { "No run" },
    )));
    for (short, long, w) in [("1h", "Last hour", hour), ("24h", "Last 24h", day)] {
        let name = label(if wide { long } else { short }, w, s);
        rows.push(line(
            &name,
            &text(&w["started"]["count"]),
            &wait(&w["started"]["p95_ms"]),
            &wait(&w["max_ms"]),
            &text(&w["unstarted"]),
        ));
    }
    rows
}

// Two rows give 16 levels on a wide terminal. Each bar is one full hour,
// including zeroes. Do not imply an all-clear when the log tail is partial.
fn chart(day: &V, s: Style, width: usize, stacked: bool) -> Vec<String> {
    let Some(buckets) = day["buckets"].as_array().filter(|b| b.len() == 24) else {
        return Vec::new();
    };
    let peak = buckets.iter().filter_map(V::as_u64).max().unwrap_or(0);
    let repeat = if !stacked && width >= 48 { 2 } else { 1 };
    let margin = " ".repeat(if stacked {
        0
    } else {
        (width - 24 * repeat) / 2
    });
    let plot = |offset: u64| {
        let mut out = margin.clone();
        for count in buckets {
            let n = count.as_u64().unwrap_or(0);
            let height = (n * if stacked { 8 } else { 16 }).div_ceil(peak.max(1));
            let c = if offset == 0 && height == 0 {
                if day["limited"] == true {
                    '·'
                } else if peak == 0 {
                    '─'
                } else {
                    ' '
                }
            } else {
                [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█']
                    [height.saturating_sub(offset).min(8) as usize]
            };
            out.extend(std::iter::repeat_n(c, repeat));
        }
        if peak == 0 {
            s.muted(&out)
        } else {
            s.ok(&out)
        }
    };
    if stacked {
        let title = if width < 36 { "Done/h" } else { "Finished/h" };
        return vec![pair(&s.muted(title), &plot(0), width)];
    }
    vec![
        section(s, "Finished/h", &format!("peak {peak}"), width),
        plot(8),
        plot(0),
        format!(
            "{margin}{}",
            s.muted(&format!(
                "24h ago{:^span$}now",
                "12h",
                span = 24 * repeat - 10
            ))
        ),
    ]
}

pub(super) fn rows(hour: &V, day: &V, s: Style, width: usize, available: usize) -> Vec<String> {
    if hour["started"]["count"].is_null() || day["started"]["count"].is_null() {
        return Vec::new();
    }
    if width < 29 || available < 4 {
        return [("1h", hour), ("24h", day)]
            .map(|(name, w)| {
                let name = if w["limited"] == true {
                    s.warn(&format!("{name} partial"))
                } else {
                    name.to_owned()
                };
                let count = text(&w["started"]["count"]);
                pair(
                    &format!("{name}  {count} started"),
                    &format!("P95 {}", wait(&w["started"]["p95_ms"])),
                    width,
                )
            })
            .into();
    }
    let mut rows = if width >= 76 {
        let (left, right) = super::columns(width);
        let mut rows = table(hour, day, s, left);
        for (row, column) in rows.iter_mut().zip(chart(day, s, right, false)) {
            *row = format!("{row}    {column}");
        }
        rows
    } else {
        let mut rows = table(hour, day, s, width);
        if available >= 5 && width >= 34 {
            rows.extend(chart(day, s, width, true));
        }
        rows
    };
    if rows.len() < available {
        rows.extend(
            super::waits(hour, width)
                .into_iter()
                .take(available - rows.len()),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chart_runs_from_oldest_to_newest_at_both_resolutions() {
        let mut bins = [0; 24];
        bins[0] = 1;
        bins[23] = 16;
        let mut day = json!({"buckets":bins});
        let s = Style::default();
        let full = chart(&day, s, 48, false);
        assert!(full[0].contains("Finished/h"));
        assert!(full[1].starts_with("  ") && full[1].ends_with("██"));
        assert!(full[2].starts_with("▁▁  ") && full[2].ends_with("██"));
        assert!(full[3].starts_with("24h ago") && full[3].ends_with("now"));
        day["limited"] = json!(true);
        let small = chart(&day, s, 36, true);
        assert!(small[0].contains("Finished/h"));
        assert!(small[0].contains("▁·") && small[0].ends_with("·█"));
    }

    #[test]
    fn both_windows_fit_even_when_partial_and_maxima_are_long() {
        let day = json!({"started":{"count":32768,"p95_ms":3600123}, "limited":true,
            "unstarted":10000,"max_ms":86401000u64,"buckets":vec![0;24]});
        for width in 29..=116 {
            let rows = rows(&day, &day, Style::default(), width, 5);
            assert!(rows[0].contains("* partial"));
            assert!(rows[2].contains("32768") && rows[3].contains("24h*"));
            assert!(rows[3].contains("1h 00m") && rows[3].contains("10000"));
            assert!(
                rows.iter().all(|r| cells(r).count() <= width),
                "{width} {rows:?}"
            );
        }
        let short = rows(&day, &day, Style::default(), 48, 2);
        assert_eq!(short.len(), 2);
        assert!(short[1].contains("24h partial"));
    }
}
