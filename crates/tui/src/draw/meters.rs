// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bars, gauges, and graphs.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Gauge, Paragraph};

use ztop_core::model::{CpuTimes, Memory};

use crate::config::{self, Theme};
use crate::draw::gauge_style;
use crate::draw::text::{bytes_text, metric_bytes};
use crate::ui::Ui;

pub(crate) fn draw_cpu_row(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let Some(sample) = &ui.sample else {
        return;
    };
    let percents = &sample.cpu.busy_percent;
    if percents.is_empty() {
        frame.render_widget(Paragraph::new("CPU n/a"), area);
        return;
    }
    // One wider "Avg" meter, then the per-core meters, CORES_PER_ROW to
    // a row. Past MAX_CORE_ROWS rows the rest are left to the average:
    // a sample claiming a million cores once meant a million layout
    // constraints (audit F-30).
    let rows = Layout::vertical(vec![Constraint::Length(1); usize::from(cpu_rows(ui))]).split(area);
    let shown = percents.len().min(CORES_PER_ROW * MAX_CORE_ROWS);
    let mean = sample.cpu.mean_busy_percent().unwrap_or(0.0);
    for (row, area) in rows.iter().enumerate() {
        let first = row * CORES_PER_ROW;
        let cores = first..(first + CORES_PER_ROW).min(shown);
        let mut constraints = vec![Constraint::Length(10)];
        constraints.extend(vec![Constraint::Fill(1); cores.len()]);
        let split = Layout::horizontal(constraints).split(*area);
        if row == 0 {
            render_meter(
                frame,
                ui,
                split[0],
                mean / 100.0,
                format!("Avg {:.0}%", mean),
                Style::new().green(),
                &ui.avg_history,
            );
        } else if row + 1 == rows.len() && shown < percents.len() {
            let left = percents.len() - shown;
            let more = format!("+{left} more");
            let label = if more.len() <= 10 {
                more
            } else {
                format!("+{left}")
            };
            frame.render_widget(Paragraph::new(label), split[0]);
        }
        for (slot, core) in cores.enumerate() {
            if sample.cpu.is_offline(core) {
                frame.render_widget(Paragraph::new(format!("{core} off")), split[slot + 1]);
                continue;
            }
            let states = sample
                .cpu
                .state_percent
                .get(core)
                .copied()
                .unwrap_or_default();
            let width = split[slot + 1].width as usize;
            let line = core_bar_line(ui, &states, percents[core], core, width);
            frame.render_widget(Paragraph::new(line), split[slot + 1]);
        }
    }
}

/// How many cores share one CPU meter row.
const CORES_PER_ROW: usize = 16;

/// The most CPU meter rows the header gives the cores.
pub(crate) const MAX_CORE_ROWS: usize = 8;

/// The CPU meter's row count: one per [`CORES_PER_ROW`] cores, at least
/// one and at most [`MAX_CORE_ROWS`].
pub(crate) fn cpu_rows(ui: &Ui) -> u16 {
    let cores = ui.sample.as_ref().map_or(0, |s| s.cpu.busy_percent.len());
    cores.div_ceil(CORES_PER_ROW).clamp(1, MAX_CORE_ROWS) as u16
}

/// Render one header meter in the configured style: the solid bar (the
/// default and the only style the recorded snapshots capture), plain
/// text, a history sparkline, or an LED strip. Every non-bar style leads
/// with the same label the bar carries, and colors only in the color
/// theme.
pub(crate) fn render_meter(
    frame: &mut Frame,
    ui: &Ui,
    area: ratatui::layout::Rect,
    ratio: f64,
    label: String,
    accent: Style,
    history: &[f64],
) {
    let line = match ui.config.meter_style {
        config::MeterStyle::Bar => {
            let gauge = Gauge::default()
                .ratio(ratio.clamp(0.0, 1.0))
                .label(label)
                .gauge_style(gauge_style(ui, accent));
            frame.render_widget(gauge, area);
            return;
        }
        config::MeterStyle::Text => Line::from(label),
        config::MeterStyle::Graph => {
            let width = area.width as usize;
            let room = width.saturating_sub(label.chars().count());
            let mut spans = vec![Span::from(label)];
            for value in history.iter().rev().take(room) {
                spans.push(Span::from(spark_char(*value).to_string()));
            }
            Line::from(spans)
        }
        config::MeterStyle::Led => {
            let width = area.width as usize;
            let label_width = label.chars().count();
            let filled = ((ratio.clamp(0.0, 1.0) * width as f64).round() as usize)
                .min(width.saturating_sub(label_width));
            Line::from(vec![
                Span::from(label),
                Span::from("|".repeat(filled)),
                Span::from("·".repeat(width.saturating_sub(label_width + filled))),
            ])
        }
    };
    let styled = match ui.config.theme {
        Theme::Color => line.style(accent),
        Theme::Mono => line,
    };
    frame.render_widget(Paragraph::new(styled), area);
}

/// The eighth-block character for a 0..1 value: the sparkline glyph.
fn spark_char(value: f64) -> char {
    const GLYPHS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let index = (value.clamp(0.0, 1.0) * 7.0).round() as usize;
    GLYPHS[index.min(7)]
}

/// One band of a split core meter: the fill character and its cell count.
type Band = (char, usize);

/// The band characters and counts for one core's meter: the busy fill
/// (`percent` of `width` cells) split by state — user `█`, nice `▓`,
/// system `▒`, io-wait `░`, and the remaining states (irq, soft-irq,
/// steal, guest) as `·`. Bands are cut from cumulative shares of the
/// interval, so the total never exceeds the fill and the rare, narrow
/// bands drop first on small cells. All-zero shares (a capture recorded
/// before the split existed) fall back to one plain user band.
fn core_bands(states: &CpuTimes, percent: f64, width: usize) -> Vec<Band> {
    if width == 0 {
        return Vec::new();
    }
    let filled = (((percent / 100.0) * width as f64).round() as usize).min(width);
    let all_zero = [
        states.user,
        states.nice,
        states.system,
        states.io_wait,
        states.irq,
        states.soft_irq,
        states.steal,
        states.guest,
    ]
    .iter()
    .all(|share| *share <= 0.0);
    if all_zero {
        return if filled > 0 {
            vec![('█', filled)]
        } else {
            Vec::new()
        };
    }
    let shares = [
        (states.user.max(0.0), '█'),
        (states.nice.max(0.0), '▓'),
        (states.system.max(0.0), '▒'),
        (states.io_wait.max(0.0), '░'),
        (
            states.irq.max(0.0)
                + states.soft_irq.max(0.0)
                + states.steal.max(0.0)
                + states.guest.max(0.0),
            '·',
        ),
    ];
    let mut bands = Vec::new();
    let mut covered = 0.0f64;
    let mut used = 0usize;
    for (share, ch) in shares {
        let end = ((((covered + share) / 100.0) * width as f64).round() as usize)
            .min(filled)
            .max(used);
        if end > used {
            bands.push((ch, end - used));
            used = end;
        }
        covered += share;
    }
    bands
}

/// The per-core meter line: the label, then the state bands, padded to
/// the cell with spaces. In the color theme each band carries its own
/// color (user green, nice yellow, system red, io-wait cyan, the rare
/// states magenta); mono keeps the characters alone, so the split stays
/// legible without color too.
fn core_bar_line(
    ui: &Ui,
    states: &CpuTimes,
    percent: f64,
    core: usize,
    width: usize,
) -> Line<'static> {
    let label = format!("{core} {:.0}%", percent);
    let mut spans = vec![Span::raw(label.clone())];
    // The non-bar styles replace the state bands with their own fill;
    // the bar keeps the per-state characters exactly as before.
    match ui.config.meter_style {
        config::MeterStyle::Text => return Line::from(spans),
        config::MeterStyle::Graph => {
            let history = ui.cpu_history.get(core).map(Vec::as_slice).unwrap_or(&[]);
            let room = width.saturating_sub(label.chars().count());
            for value in history.iter().rev().take(room) {
                spans.push(Span::from(spark_char(*value).to_string()));
            }
            return Line::from(spans);
        }
        config::MeterStyle::Led => {
            let filled = ((percent / 100.0).clamp(0.0, 1.0) * width as f64).round() as usize;
            let strip = width.saturating_sub(label.chars().count());
            let filled = filled.min(strip);
            spans.push(Span::from("|".repeat(filled)));
            spans.push(Span::from("·".repeat(strip.saturating_sub(filled))));
            return Line::from(spans);
        }
        config::MeterStyle::Bar => {}
    }
    let colors = [
        Color::Green,
        Color::Yellow,
        Color::Red,
        Color::Cyan,
        Color::Magenta,
    ];
    let mut used = label.chars().count();
    for (index, (ch, cells)) in core_bands(states, percent, width).into_iter().enumerate() {
        let text = ch.to_string().repeat(cells);
        spans.push(match ui.config.theme {
            Theme::Color => Span::styled(text, Style::new().fg(colors[index])),
            Theme::Mono => Span::raw(text),
        });
        used += cells;
    }
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    Line::from(spans)
}

/// The memory gauge: the used/total ratio and the label for the gauge's
/// width. The breakdown joins the label only as far as the width allows
/// (keeping a few columns for the bar to show itself), so a narrow
/// terminal drops the trailing parts instead of hiding the meter.
pub(crate) fn memory_gauge(memory: &Memory, width: usize) -> (f64, String) {
    match (metric_bytes(&memory.used), metric_bytes(&memory.total)) {
        (Some(used), Some(total)) if total > 0.0 => {
            let mut label = format!("{} / {}", bytes_text(used), bytes_text(total));
            for part in breakdown_parts(memory) {
                let separator = if label.contains(" · ") { " " } else { " · " };
                let candidate = format!("{label}{separator}{part}");
                if candidate.chars().count() > width.saturating_sub(4) {
                    break;
                }
                label = candidate;
            }
            (used / total, label)
        }
        _ => (0.0, "n/a".to_string()),
    }
}

/// The Linux memory breakdown parts for the gauge label: buffers, shared
/// and cache, only when the platform reports them. macOS reports none, so
/// its label stays the plain used/total pair.
fn breakdown_parts(memory: &Memory) -> Vec<String> {
    [
        ("buf", metric_bytes(&memory.buffers)),
        ("shmem", metric_bytes(&memory.shared)),
        ("cache", metric_bytes(&memory.cache)),
        ("comp", metric_bytes(&memory.compressed)),
    ]
    .into_iter()
    .filter_map(|(name, bytes)| bytes.map(|value| format!("{name} {}", bytes_text(value))))
    .collect()
}

pub(crate) fn swap_gauge(memory: &Memory) -> (f64, String) {
    match (
        metric_bytes(&memory.swap_used),
        metric_bytes(&memory.swap_total),
    ) {
        (Some(used), Some(total)) if total > 0.0 => (
            used / total,
            format!("{} / {}", bytes_text(used), bytes_text(total)),
        ),
        _ => (0.0, "no swap".to_string()),
    }
}
