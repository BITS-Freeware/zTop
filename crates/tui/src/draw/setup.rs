// SPDX-License-Identifier: MIT OR Apache-2.0
//! The setup screen.

use ratatui::Frame;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::config::{self, Theme};
use crate::ui::{SetupPane, Ui};

/// The setup screen (F2): the saved options, edited in place and saved to
/// the config file when the screen closes.
pub(crate) fn draw_setup(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let mut lines = vec![Line::from("")];
    match ui.setup_pane {
        SetupPane::Main => {
            lines.push(option_row(
                ui,
                0,
                "Theme",
                match ui.config.theme {
                    Theme::Color => "color",
                    Theme::Mono => "mono",
                },
            ));
            lines.push(option_row(
                ui,
                1,
                "Start in tree view",
                if ui.config.start_in_tree { "yes" } else { "no" },
            ));
            lines.push(option_row(
                ui,
                2,
                "Meter style",
                ui.config.meter_style.name(),
            ));
            lines.push(option_row(
                ui,
                3,
                "Disk and network I/O",
                if ui.config.show_io { "shown" } else { "hidden" },
            ));
            lines.push(option_row(
                ui,
                4,
                "Pressure (PSI)",
                if ui.config.show_psi {
                    "shown"
                } else {
                    "hidden"
                },
            ));
            lines.push(option_row(
                ui,
                5,
                "Sensors row",
                if ui.config.show_temps {
                    "shown"
                } else {
                    "hidden"
                },
            ));
            lines.push(option_row(ui, 6, "Meter layout …", ""));
            lines.push(option_row(ui, 7, "Table columns …", ""));
            lines.push(Line::from(""));
            lines.push(Line::from(
                "j/k move   Space/Enter toggle   Esc/F2 saves and closes",
            ));
        }
        SetupPane::Meters => {
            // The layout editor: one row per meter slot, <left | right>
            // markers showing where the cursor's placement would land.
            for (index, kind) in config::METER_KINDS.iter().enumerate() {
                let placed = ui.config.meters.iter().find(|meter| meter.kind == *kind);
                let cell = match placed.map(|meter| meter.side) {
                    Some(config::MeterSide::Left) => "<left  ",
                    Some(config::MeterSide::Right) => " <right",
                    None => "   ·   ",
                };
                lines.push(option_row(ui, index, kind.name(), cell));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(
                "j/k move   Enter toggles left/right/off   ,/. moves the row   Esc back",
            ));
        }
        SetupPane::Columns => {
            // The column editor: one row per optional column, its forced
            // state (absent from the config means auto).
            for (index, kind) in config::COLUMN_KINDS.iter().enumerate() {
                let state = ui
                    .config
                    .columns
                    .iter()
                    .find(|choice| choice.kind == *kind)
                    .map(|choice| choice.state)
                    .unwrap_or(config::ColumnState::Auto);
                lines.push(option_row(ui, index, kind.name(), state.name()));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(
                "j/k move   Enter cycles auto/shown/hidden   Esc back",
            ));
        }
    }
    lines.push(Line::from(""));
    lines.push(match config::config_path() {
        Some(path) => Line::from(format!("Config file: {}", config::display_path(&path))),
        None => Line::from("Config file: none (no home directory)"),
    });
    let title = match ui.setup_pane {
        SetupPane::Main => "Setup",
        SetupPane::Meters => "Setup — meter layout",
        SetupPane::Columns => "Setup — table columns",
    };
    frame.render_widget(
        Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(title)),
        area,
    );
}

/// One row of the setup screen; the selected one is highlighted.
fn option_row(ui: &Ui, index: usize, label: &str, value: &str) -> Line<'static> {
    let selected = ui.setup_select == index;
    let marker = if selected { '>' } else { ' ' };
    let mut line = Line::from(format!("{marker} {label:<18} {value}"));
    if selected {
        line = line.style(Style::new().reversed());
    }
    line
}
