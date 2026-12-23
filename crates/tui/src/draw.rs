// SPDX-License-Identifier: MIT OR Apache-2.0
//! Drawing: a pure function of [`Ui`], so a test renders any state at any
//! size without a terminal. This file lays the screen out; the parts are
//! in its modules.

pub(crate) mod header;
pub(crate) mod meters;
pub(crate) mod overlays;
pub(crate) mod panels;
mod setup;
pub(crate) mod table;
pub(crate) mod text;

use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::config::Theme;
use crate::draw::header::draw_header;
use crate::draw::overlays::{draw_detail, draw_help, draw_menu, draw_trace};
use crate::draw::panels::{
    draw_disks, draw_gpus, draw_io, draw_network, draw_silicon, draw_thermal,
};
use crate::draw::setup::draw_setup;
use crate::draw::table::{draw_processes, split_table_area};
use crate::ui::{Screen, Ui, sort_label};

/// Render `ui` into `width` x `height` lines of text, exactly as a real
/// terminal of that size would show it.
///
/// This is one implementation for two users: the replay command prints the
/// lines, and snapshot tests assert on them. No rendering logic is
/// duplicated — both paths feed the same [`draw`] through a `TestBackend`.
pub fn draw_lines(ui: &Ui, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
    terminal
        .draw(|frame| draw(frame, ui))
        .expect("draw into the test backend");
    let buffer = terminal.backend().buffer().clone();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

/// Render the whole screen, plus the help overlay when it is open.
///
/// Pure with respect to `ui`, so tests can drive it through a `TestBackend`.
pub fn draw(frame: &mut Frame, ui: &Ui) {
    draw_screen(frame, ui);
    if ui.help {
        draw_help(frame, ui, frame.area());
    }
}

/// Render one screen (the process table or an extra screen), with the
/// signal menu over it when the menu is open.
fn draw_screen(frame: &mut Frame, ui: &Ui) {
    if ui.screen == Screen::Setup {
        draw_setup(frame, ui, frame.area());
        return;
    }
    if ui.screen == Screen::ProcessTable {
        let (header_area, table_area) = split_table_area(ui, frame.area());
        draw_header(frame, ui, header_area);
        draw_processes(frame, ui, table_area);
        if ui.menu.is_some() {
            draw_menu(frame, ui, frame.area());
        }
        if ui.detail.is_some() {
            draw_detail(frame, ui, frame.area());
        }
        if ui.trace.is_some() {
            draw_trace(frame, ui, frame.area());
        }
        return;
    }
    // Every other screen is a tab: a one-row strip above the panel shows
    // where you are and clicking a tab switches screens (the mouse handler
    // maps the strip's row through `tab_at`).
    let area = frame.area();
    let strip = ratatui::layout::Rect { height: 1, ..area };
    let panel = ratatui::layout::Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    frame.render_widget(Paragraph::new(tab_bar(ui)), strip);
    match ui.screen {
        Screen::AppleSilicon => draw_silicon(frame, ui, panel),
        Screen::Gpus => draw_gpus(frame, ui, panel),
        Screen::Disk => draw_disks(frame, ui, panel),
        Screen::Network => draw_network(frame, ui, panel),
        Screen::Io => draw_io(frame, ui, panel),
        Screen::Thermal => draw_thermal(frame, ui, panel),
        _ => {}
    }
    if ui.screen == Screen::AppleSilicon && ui.menu.is_some() {
        draw_menu(frame, ui, frame.area());
    }
    if ui.detail.is_some() {
        draw_detail(frame, ui, frame.area());
    }
    if ui.trace.is_some() {
        draw_trace(frame, ui, frame.area());
    }
}

/// The tab strip's text: the screens in tab order with the active one
/// bracketed. Setup is a modal screen with its own keys, so it has no tab.
fn tab_bar(ui: &Ui) -> Line<'static> {
    const TABS: [(Screen, &str); 7] = [
        (Screen::ProcessTable, "main"),
        (Screen::AppleSilicon, "silicon"),
        (Screen::Gpus, "gpus"),
        (Screen::Disk, "disks"),
        (Screen::Network, "net"),
        (Screen::Io, "io"),
        (Screen::Thermal, "temps"),
    ];
    let mut spans = Vec::new();
    for (screen, label) in TABS {
        let text = if ui.screen == screen {
            format!("[{label}] ")
        } else {
            format!("{label}  ")
        };
        spans.push(Span::from(text));
    }
    let line = Line::from(spans);
    match ui.config.theme {
        Theme::Color => line.style(Style::new().bold()),
        Theme::Mono => line,
    }
}

/// One `label     value` row for the Apple Silicon screen.
pub(crate) fn kv(label: &str, value: String) -> Line<'static> {
    Line::from(vec![
        Span::from(format!("{label:<10}")).bold(),
        Span::raw(value),
    ])
}

/// The empty state for the data panels: an honest "nothing here" note for
/// platforms that do not report the data, plus the key back to the table.
pub(crate) fn panel_empty(title: &'static str, what: &str, key: char) -> Paragraph<'static> {
    Paragraph::new(vec![
        Line::from(format!("No {what} data on this host.")),
        Line::from(""),
        Line::from(format!("{key} process table · q quit")),
    ])
    .block(Block::default().borders(Borders::ALL).title(title))
}

/// The style bars paint with: the theme's color, or plain in mono.
pub(crate) fn gauge_style(ui: &Ui, colored: Style) -> Style {
    match ui.config.theme {
        Theme::Color => colored,
        Theme::Mono => Style::new(),
    }
}

/// The status line's items, state first and the function-bar hints last;
/// `status_line` renders it and `status_hint_at` maps click columns back
/// to the hint labels, so the two agree on where each hint sits.
pub(crate) fn status_parts(ui: &Ui) -> Vec<String> {
    if let Some(error) = &ui.error {
        return vec![format!("error: {error} · q: quit")];
    }
    if ui.sample.is_none() {
        return vec!["waiting for the first sample · q: quit".to_string()];
    }
    let mut parts = Vec::new();
    if ui.paused {
        parts.push("paused".to_string());
    }
    if let Some(pattern) = &ui.filter {
        parts.push(format!("filter:/{pattern}"));
    }
    if let Some(user) = &ui.user_filter {
        parts.push(format!("user:{user}"));
    }
    if !ui.pid_filter.is_empty() {
        parts.push(format!("pids:{}", ui.pid_filter.len()));
    }
    if let Some(followed) = ui.follow {
        let name = ui
            .sample
            .as_ref()
            .and_then(|s| s.processes.iter().find(|p| p.pid == followed))
            .map_or_else(|| format!("pid {followed}"), |p| p.name.clone());
        parts.push(format!("follow:{name}"));
    }
    if ui.tree {
        parts.push("tree".to_string());
    }
    if let Some(pattern) = &ui.search {
        parts.push(format!("search:/{pattern}"));
    }
    let tagged = ui.tags.len();
    if tagged > 0 {
        parts.push(format!("tagged:{tagged}"));
    }
    if let Some(notice) = &ui.notice {
        parts.push(notice.clone());
    }
    parts.push(format!(
        "q: quit · tab: sort {} · i: reverse · f3: search · f4: filter · u: user · space: tag · j/k: select · f: follow · f5: tree · enter: fold · f9: signal · f7/f8: renice · I: ionice · A: affinity · H: threads · p: path · e: env · l: files · s: trace · a: silicon · d: disks · n: net · o: io · t: temps · g: gpus",
        sort_label(ui.sort, ui.descending)
    ));
    parts
}

pub(crate) fn status_line(ui: &Ui) -> Line<'static> {
    let joined = status_parts(ui).join(" · ");
    if ui.error.is_some() {
        Line::from(Span::from(joined).red())
    } else {
        Line::from(joined)
    }
}
