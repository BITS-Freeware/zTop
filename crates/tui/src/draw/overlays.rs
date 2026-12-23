// SPDX-License-Identifier: MIT OR Apache-2.0
//! What is drawn over the table: menus, help, and the detail overlays.

use ratatui::Frame;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use ztop_core::control::{self};

use crate::ui::{DetailKind, MenuKind, Ui};

/// A detail overlay: a bordered popup centered over the screen with the
/// lines that were read when it opened — the environment or the open
/// files of one process, one line per entry, scrollable with j/k.
pub(crate) fn draw_detail(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let Some(detail) = &ui.detail else {
        return;
    };
    let width = 100.min(area.width).max(20);
    let height = 20.min(area.height).max(6);
    let popup = ratatui::layout::Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    frame.render_widget(ratatui::widgets::Clear, popup);
    let count = detail.lines.len();
    let what = match detail.kind {
        DetailKind::Environment => "environment",
        DetailKind::OpenFiles => "open files",
    };
    let title = format!(
        "{} of {} (pid {}) — Esc closes",
        what, detail.name, detail.pid
    );
    let mut lines = vec![Line::from(title).bold()];
    if count == 0 {
        lines.push(Line::from("(none)"));
    } else {
        // The window leaves room for the borders, the title and the
        // scroll hint.
        let visible = popup.height.saturating_sub(4) as usize;
        let top = detail.top.min(count.saturating_sub(1));
        let window = (top + visible).min(count);
        lines.extend(
            detail.lines[top..window]
                .iter()
                .map(|line| Line::from(line.clone())),
        );
        if window == count && top > 0 {
            lines.push(Line::from(format!("… of {count} (j/k scroll)")));
        } else if window < count {
            lines.push(Line::from(format!(
                "… lines {}–{} of {} (j/k scroll)",
                top + 1,
                window,
                count
            )));
        }
    }
    let panel = Paragraph::new(lines).block(Block::new().borders(Borders::ALL));
    frame.render_widget(panel, popup);
}

/// Render the syscall-trace overlay: a bordered popup that tails the
/// tracer's lines, scrolled back with j/k. Empty until the traced
/// process does something the tracer has seen.
pub(crate) fn draw_trace(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let Some(trace) = &ui.trace else {
        return;
    };
    let width = 100.min(area.width).max(20);
    let height = 20.min(area.height).max(6);
    let popup = ratatui::layout::Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    frame.render_widget(ratatui::widgets::Clear, popup);
    let title = format!("trace of {} (pid {}) — Esc closes", trace.name, trace.pid);
    let mut lines = vec![Line::from(title).bold()];
    let count = trace.lines.len();
    if count == 0 {
        lines.push(Line::from("(no syscalls yet)"));
    } else {
        // The window leaves room for the borders, the title and the
        // scroll hint.
        let visible = popup.height.saturating_sub(4) as usize;
        let end = count.saturating_sub(trace.back);
        let start = end.saturating_sub(visible);
        lines.extend(
            trace.lines[start..end]
                .iter()
                .map(|line| Line::from(line.clone())),
        );
        if end == count && start > 0 {
            lines.push(Line::from(format!("… of {count} (j/k scroll)")));
        } else if start > 0 {
            lines.push(Line::from(format!(
                "… lines {}–{} of {} (j/k scroll)",
                start + 1,
                end,
                count
            )));
        }
    }
    let panel = Paragraph::new(lines).block(Block::new().borders(Borders::ALL));
    frame.render_widget(panel, popup);
}

/// A picker: a bordered popup centered over the screen, one row per
/// option (signals, I/O priority classes, or cores) with `>` marking the
/// selection. Enter applies, Esc cancels.
pub(crate) fn draw_menu(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let (title, rows): (&str, Vec<String>) = match ui.menu_kind {
        MenuKind::Signals => (
            "Send signal (Enter sends, Esc cancels)",
            ui.signals
                .iter()
                .map(|(name, number)| format!("{name} ({number})"))
                .collect(),
        ),
        MenuKind::IoPriority => (
            "Set I/O priority (Enter sets, Esc cancels)",
            control::io_priority_options()
                .iter()
                .map(|(name, _)| (*name).to_string())
                .collect(),
        ),
        MenuKind::Affinity => (
            "Set CPU affinity (Enter sets, Esc cancels)",
            ui.sample.as_ref().map_or_else(Vec::new, |s| {
                control::affinity_options(s.cpu.busy_percent.len())
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect()
            }),
        ),
    };
    let width = 44.min(area.width);
    let height = (rows.len() as u16 + 3).min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = ratatui::layout::Rect {
        x,
        y,
        width,
        height,
    };
    frame.render_widget(ratatui::widgets::Clear, rect);
    let selected = ui.menu.unwrap_or(0);
    let mut lines = vec![Line::from(title).bold()];
    for (index, row) in rows.iter().enumerate() {
        let marker = if index == selected { "> " } else { "  " };
        lines.push(Line::from(format!("{marker}{row}")));
    }
    let menu = Paragraph::new(lines).block(Block::new().borders(Borders::ALL));
    frame.render_widget(menu, rect);
}

/// The help overlay's lines: one column of keys, one of what they do.
/// Mirrors `handle_key`; the test that renders this overlay keeps the
/// two honest.
pub(crate) fn help_lines() -> Vec<Line<'static>> {
    let rows: &[(&str, &str)] = &[
        ("q, Esc, Ctrl-C", "quit"),
        ("F1", "this help; any key closes it"),
        ("Z", "pause/resume updates"),
        ("Ctrl-L", "redraw the screen"),
        ("F2", "setup (theme, tree view, meters, columns; saved)"),
        ("F3", "search (Esc/Enter close, F3 repeats)"),
        ("F4", "filter by name"),
        ("u", "filter by user"),
        ("Tab", "cycle the sort column"),
        ("i", "flip the sort direction"),
        ("M, P, T", "sort by memory, cpu, time"),
        ("f", "follow a process"),
        ("F5", "tree view; Enter collapses a node"),
        ("j, k", "move the cursor"),
        ("Space, c, U", "tag row, tag children, untag all"),
        ("F9, K", "send a signal to the tagged rows"),
        ("F7, F8", "renice -1 / +1"),
        ("I, A", "io priority, cpu affinity (Linux)"),
        ("H, p", "threads cycle, program path"),
        ("e, l", "environment, open files of the cursor/tags"),
        ("s", "syscall trace of the cursor/tags (Linux)"),
        (
            "a, d, n, o, t, g",
            "silicon, disks, network, io, thermal, gpus",
        ),
    ];
    let mut lines = vec![Line::from("Keys (any key closes)").bold()];
    for (keys, what) in rows {
        lines.push(Line::from(format!("{keys:<16} {what}")));
    }
    lines
}

/// The F1 help overlay: a centered bordered box over the current screen.
pub(crate) fn draw_help(frame: &mut Frame, _ui: &Ui, area: ratatui::layout::Rect) {
    let lines = help_lines();
    let width = 58.min(area.width);
    let height = (lines.len() as u16 + 2).min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = ratatui::layout::Rect {
        x,
        y,
        width,
        height,
    };
    frame.render_widget(ratatui::widgets::Clear, rect);
    let help = Paragraph::new(lines).block(Block::new().borders(Borders::ALL));
    frame.render_widget(help, rect);
}
