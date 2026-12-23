// SPDX-License-Identifier: MIT OR Apache-2.0
//! The process table.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Style, Stylize};
use ratatui::widgets::{Block, Borders, Cell, Row, Table};

use ztop_core::model::Process;

use crate::config::{self, Theme};
use crate::draw::header::header_height;
use crate::draw::text::{GIB, bytes_text, rate_text, time_text};
use crate::ui::{SortKey, TreeRow, Ui};

/// The header meters' and the process table's areas: the table sits below
/// the header. The draw path and mouse clicks share this split, so a click
/// lands on what is on screen.
pub(crate) fn split_table_area(
    ui: &Ui,
    total: ratatui::layout::Rect,
) -> (ratatui::layout::Rect, ratatui::layout::Rect) {
    let header = Constraint::Length(header_height(ui));
    let areas = Layout::vertical([header, Constraint::Min(1)]).split(total);
    (areas[0], areas[1])
}

pub(crate) fn draw_processes(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    // I/O columns appear only when some visible process actually moves
    // data: otherwise they are two mostly blank columns at 80 columns.
    // The wide-terminal columns tier by width (see Columns::plan).
    let procs = ui.ordered_rows();
    let show_io = procs_io_visible(&procs);
    let columns = Columns::plan(area.width, show_io, &ui.config.columns);
    let header = Row::new(columns.names.clone()).bold();
    let mut rows: Vec<Row<'static>> = Vec::new();
    // Keep the cursor in view: scroll only far enough. The fold is what fits
    // under the table header (the block's top border takes one line).
    let fold = area.height.saturating_sub(2) as usize;
    let cursor_index = procs.iter().position(|r| Some(r.process.pid) == ui.cursor);
    let offset = table_scroll(cursor_index, fold);
    for row_view in procs.iter().skip(offset).take(fold) {
        let mut row = process_row(
            row_view,
            ui.tree,
            ui.tags.contains(&row_view.process.pid),
            &columns,
            row_highlight(ui, row_view.process),
            ui.config.theme,
            ui.show_path,
        );
        if Some(row_view.process.pid) == ui.cursor {
            row = row.style(ratatui::style::Style::default().reversed());
        }
        rows.push(row);
    }
    let table = Table::new(rows, columns.widths)
        .header(header)
        .block(Block::new().borders(Borders::TOP));
    frame.render_widget(table, area);
}

/// The first visible row index so the cursor stays in view: scroll only
/// far enough. The draw path and mouse clicks share this, so they agree
/// on which row sits where.
pub(crate) fn table_scroll(cursor_index: Option<usize>, fold: usize) -> usize {
    match cursor_index {
        Some(index) if fold > 0 => index.saturating_sub(fold - 1).min(index),
        _ => 0,
    }
}

/// Whether the I/O rate columns are worth showing: at least one row in
/// the visible set moves data in either direction.
pub(crate) fn procs_io_visible<'a>(rows: impl IntoIterator<Item = &'a TreeRow<'a>>) -> bool {
    rows.into_iter().any(|row| {
        row.process.io.read_rate.unwrap_or(0.0) > 0.0
            || row.process.io.write_rate.unwrap_or(0.0) > 0.0
    })
}

/// The process table's columns for one draw: which columns show, their
/// widths and the sort key each header sorts by. The draw path, the row
/// cells and the click map all read this one plan, so a click always
/// lands on the column it points at.
///
/// Columns tier by terminal width so 80-column layouts keep NAME legible
/// and the recorded snapshots stay stable: the base columns at any width,
/// START and the last processor from 100 columns, VIRT and SHR from 120,
/// PPID from 140. The I/O rate columns join whenever a visible process
/// moves data, just before NAME. The setup screen's column editor can
/// force any optional column shown or hidden; a column it leaves alone
/// keeps its tier.
pub(crate) struct Columns {
    /// Header labels in draw order, NAME last.
    names: Vec<&'static str>,
    /// Column widths in the same order, NAME the flexible remainder.
    widths: Vec<Constraint>,
    /// Sort key per column, None where the column does not sort (state,
    /// threads, the I/O rates).
    keys: Vec<Option<SortKey>>,
}

impl Columns {
    pub(crate) fn plan(area_width: u16, show_io: bool, choices: &[config::ColumnChoice]) -> Self {
        // One optional column's effective visibility: the editor's
        // forced state where it has one, its width tier otherwise.
        let shows = |kind: config::ColumnKind, tier: bool| -> bool {
            match choices
                .iter()
                .find(|choice| choice.kind == kind)
                .map(|choice| choice.state)
                .unwrap_or(config::ColumnState::Auto)
            {
                config::ColumnState::Shown => true,
                config::ColumnState::Hidden => false,
                config::ColumnState::Auto => tier,
            }
        };
        let mut names: Vec<&'static str> = vec![
            "PID", "USER", "STATE", "CPU%", "MEM%", "THR", "RES", "NICE", "TIME+",
        ];
        let mut keys: Vec<Option<SortKey>> = vec![
            Some(SortKey::Pid),
            Some(SortKey::User),
            None,
            Some(SortKey::Cpu),
            Some(SortKey::Mem),
            None,
            Some(SortKey::Resident),
            Some(SortKey::Nice),
            Some(SortKey::TotalTime),
        ];
        let mut widths: Vec<Constraint> = vec![
            Constraint::Length(7),
            Constraint::Length(7),
            Constraint::Length(5),
            Constraint::Length(5),
            Constraint::Length(5),
            Constraint::Length(3),
            Constraint::Length(8),
            Constraint::Length(4),
            Constraint::Length(7),
        ];
        let mut extend = |names_add: &[(&'static str, u16, Option<SortKey>)]| {
            for (name, width, key) in names_add {
                names.push(name);
                keys.push(*key);
                widths.push(Constraint::Length(*width));
            }
        };
        if shows(config::ColumnKind::Start, area_width >= 100) {
            extend(&[("START", 11, Some(SortKey::Start))]);
        }
        if shows(config::ColumnKind::Processor, area_width >= 100) {
            extend(&[("CPU", 3, Some(SortKey::Processor))]);
        }
        if shows(config::ColumnKind::Virtual, area_width >= 120) {
            extend(&[("VIRT", 8, Some(SortKey::Virtual))]);
        }
        if shows(config::ColumnKind::Shared, area_width >= 120) {
            extend(&[("SHR", 7, Some(SortKey::Shared))]);
        }
        if shows(config::ColumnKind::Parent, area_width >= 140) {
            extend(&[("PPID", 7, Some(SortKey::Parent))]);
        }
        if shows(config::ColumnKind::Container, area_width >= 140) {
            extend(&[("CTR", 19, None)]);
        }
        if shows(config::ColumnKind::Priority, area_width >= 160) {
            extend(&[("PRI", 4, Some(SortKey::Priority))]);
        }
        if show_io {
            extend(&[("RD/s", 5, None), ("WR/s", 5, None)]);
        }
        names.push("NAME");
        keys.push(Some(SortKey::Name));
        widths.push(Constraint::Min(1));
        if shows(config::ColumnKind::Command, area_width >= 160) {
            names.push("COMMAND");
            keys.push(Some(SortKey::Command));
            widths.push(Constraint::Length(32));
        }
        Self {
            names,
            widths,
            keys,
        }
    }

    /// The sort key a click on column `x` (relative to the table's left
    /// edge) lands on, or None for a column that does not sort. One cell
    /// of column spacing separates the columns, matching the draw path.
    /// The name column takes the middle of the table (`Min`); fixed
    /// columns after it (COMMAND) get the last `width + 1` cells.
    pub(crate) fn sort_key_at(&self, x: u16, total: u16) -> Option<SortKey> {
        let mut left = 0u16;
        for (index, width) in self.widths.iter().enumerate() {
            let Constraint::Length(width) = width else {
                // The name column, then any fixed columns after it: the
                // rest of the table minus their spans belongs to the name.
                let trailing = &self.widths[index + 1..];
                let after: u16 = trailing
                    .iter()
                    .filter_map(|width| match width {
                        Constraint::Length(width) => Some(width + 1),
                        _ => None,
                    })
                    .sum();
                if x >= total.saturating_sub(after) {
                    let mut right = total.saturating_sub(after);
                    for (offset, width) in trailing.iter().enumerate() {
                        let Constraint::Length(width) = width else {
                            return self.keys[index + 1 + offset];
                        };
                        // The last column's span runs to the table's edge.
                        let is_last = offset + 1 == trailing.len();
                        let hit = if is_last {
                            x >= right
                        } else {
                            x >= right && x < right + width
                        };
                        if hit {
                            return self.keys[index + 1 + offset];
                        }
                        right += width + 1;
                    }
                    return None;
                }
                return self.keys[index];
            };
            if x >= left && x < left + width {
                return self.keys[index];
            }
            left += width + 1;
        }
        None
    }
}

/// What emphasis a process row carries this frame, htop-style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowHighlight {
    #[default]
    None,
    /// Appeared since the previous sample.
    New,
    /// A zombie: exited and waiting to be reaped.
    Dying,
}

/// A process that arrived since the previous sample highlights as new,
/// and a zombie highlights as dying. The first sample after startup
/// highlights nothing — every process would look new.
fn row_highlight(ui: &Ui, process: &Process) -> RowHighlight {
    if process.state == "Z" {
        return RowHighlight::Dying;
    }
    if !ui.seen.is_empty() && !ui.seen.contains(&process.pid) {
        return RowHighlight::New;
    }
    RowHighlight::None
}

/// One table row: the cells follow the column plan, so a column exists in
/// a row exactly when its header does. Tagged processes carry a `*`
/// before the name, htop-style.
fn process_row(
    row_view: &TreeRow<'_>,
    tree: bool,
    tagged: bool,
    columns: &Columns,
    highlight: RowHighlight,
    theme: Theme,
    show_path: bool,
) -> Row<'static> {
    let base = if show_path {
        row_view
            .process
            .command
            .clone()
            .unwrap_or_else(|| row_view.process.name.clone())
    } else {
        row_view.process.name.clone()
    };
    let shown = if tree {
        let indent = "  ".repeat(row_view.depth);
        let branch = if row_view.depth > 0 { "└─ " } else { "" };
        let folded = if row_view.hidden > 0 {
            format!(" (+{})", row_view.hidden)
        } else {
            String::new()
        };
        format!("{indent}{branch}{base}{folded}")
    } else {
        base
    };
    let name = if tagged { format!("* {shown}") } else { shown };
    let process = row_view.process;
    // Large numbers get their own color (color theme only): a process
    // using more than one full core, half the memory, or a gibibyte of
    // resident memory stands out in the CPU%, MEM% and RES cells.
    let large = |bytes_or_percent_hit: bool, style: Style| match theme {
        Theme::Color if bytes_or_percent_hit => style,
        _ => Style::new(),
    };
    let cells: Vec<Cell<'static>> = columns
        .names
        .iter()
        .map(|column| match *column {
            "PID" => Cell::from(format!("{:>7}", process.pid)),
            "USER" => Cell::from(format!("{:>7}", process.user)),
            "STATE" => Cell::from(process.state.clone()),
            "CPU%" => Cell::from(format!("{:>5.1}", process.cpu_percent))
                .style(large(process.cpu_percent >= 100.0, Style::new().red())),
            "MEM%" => Cell::from(format!("{:>5.1}", process.mem_percent))
                .style(large(process.mem_percent >= 50.0, Style::new().red())),
            "THR" => Cell::from(format!("{:>3}", process.threads)),
            "RES" => Cell::from(format!("{:>8}", bytes_text(process.resident_bytes as f64))).style(
                large(process.resident_bytes >= GIB as u64, Style::new().yellow()),
            ),
            "NICE" => match process.nice {
                Some(nice) => Cell::from(format!("{:>4}", nice)),
                None => Cell::from(""),
            },
            "PRI" => match process.priority {
                Some(priority) => Cell::from(format!("{:>4}", priority)),
                None => Cell::from(""),
            },
            "TIME+" => Cell::from(format!("{:>7}", time_text(process.total_time_ns))),
            // Start time in local MM/DD HH:MM and the last processor the
            // process ran on; both blank when the collector could not tell.
            "START" => match process.start_time_secs {
                Some(secs) => {
                    Cell::from(format!("{:>11}", ztop_core::clock::local_start_text(secs)))
                }
                None => Cell::from(""),
            },
            "CPU" => match process.processor {
                Some(core) => Cell::from(format!("{:>3}", core)),
                None => Cell::from(""),
            },
            "VIRT" => Cell::from(format!("{:>8}", bytes_text(process.virtual_bytes as f64))),
            // Shared bytes are blank where the platform does not report
            // them (macOS today).
            "SHR" => match process.shared_bytes {
                Some(bytes) => Cell::from(format!("{:>7}", bytes_text(bytes as f64))),
                None => Cell::from(""),
            },
            "PPID" => match process.parent {
                Some(parent) => Cell::from(format!("{:>7}", parent)),
                None => Cell::from(""),
            },
            // The container: runtime plus id or name, blank on hosts and
            // platforms where the collector could not tell.
            "CTR" => match &process.container {
                Some(container) => Cell::from(format!(
                    "{:>19}",
                    format!("{} {}", container.runtime, container.id)
                )),
                None => Cell::from(""),
            },
            "RD/s" => Cell::from(format!("{:>5}", rate_text(process.io.read_rate))),
            "WR/s" => Cell::from(format!("{:>5}", rate_text(process.io.write_rate))),
            "NAME" => Cell::from(name.clone()),
            // The command column shows the raw command line (or the short
            // name) with no tree or tag decoration.
            "COMMAND" => Cell::from(
                process
                    .command
                    .clone()
                    .unwrap_or_else(|| process.name.clone()),
            ),
            other => unreachable!("unknown process table column {other:?}"),
        })
        .collect();
    // A highlighted row tints every cell it owns; a cell with its own
    // large-number color keeps that, which reads fine over the tint.
    Row::new(cells).style(match (highlight, theme) {
        (RowHighlight::New, Theme::Color) => Style::new().yellow(),
        (RowHighlight::Dying, Theme::Color) => Style::new().red(),
        _ => Style::new(),
    })
}
