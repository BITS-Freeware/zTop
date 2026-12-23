// SPDX-License-Identifier: MIT OR Apache-2.0
//! The setup screen (F2): moving through its options, meters, and
//! columns, and saving them.

use std::io::{self};

use crate::config::{self, Theme};
use crate::ui::{Screen, SetupPane, Ui};

impl Ui {
    /// Open the setup screen (F2), remembering where to return to. The
    /// main pane shows first; the editors open from it.
    pub fn open_setup(&mut self) {
        self.setup_return = self.screen;
        self.screen = Screen::Setup;
        self.setup_pane = SetupPane::Main;
    }

    /// Leave the setup screen and put the save outcome in the status line,
    /// where it stays until the next sample arrives.
    pub(crate) fn finish_setup(&mut self, result: io::Result<std::path::PathBuf>) {
        self.screen = self.setup_return;
        self.notice = Some(match result {
            Ok(path) => format!("Setup saved to {}", config::display_path(&path)),
            Err(err) => format!("Setup save failed: {err}"),
        });
    }

    /// The current pane's row count, for the wrapping navigation.
    fn setup_rows(&self) -> usize {
        match self.setup_pane {
            SetupPane::Main => Self::SETUP_ROWS,
            SetupPane::Meters => config::METER_KINDS.len(),
            SetupPane::Columns => config::COLUMN_KINDS.len(),
        }
    }

    /// Move the setup selection down, wrapping at the end.
    pub fn setup_next(&mut self) {
        self.setup_select = (self.setup_select + 1) % self.setup_rows();
    }

    /// Move the setup selection up, wrapping at the top.
    pub fn setup_prev(&mut self) {
        self.setup_select = (self.setup_select + self.setup_rows() - 1) % self.setup_rows();
    }

    /// Toggle the selected setup option; on the Meters pane, Enter
    /// cycles the cursor's meter's placement (hidden → left → right →
    /// hidden).
    pub fn setup_toggle(&mut self) {
        match self.setup_pane {
            SetupPane::Main => match self.setup_select {
                0 => {
                    self.config.theme = match self.config.theme {
                        Theme::Color => Theme::Mono,
                        Theme::Mono => Theme::Color,
                    }
                }
                1 => self.config.start_in_tree = !self.config.start_in_tree,
                2 => self.config.meter_style = self.config.meter_style.next(),
                3 => self.config.show_io = !self.config.show_io,
                4 => self.config.show_psi = !self.config.show_psi,
                5 => self.config.show_temps = !self.config.show_temps,
                6 => {
                    self.setup_pane = SetupPane::Meters;
                    self.setup_select = 0;
                }
                7 => {
                    self.setup_pane = SetupPane::Columns;
                    self.setup_select = 0;
                }
                _ => {}
            },
            SetupPane::Meters => {
                let kind = config::METER_KINDS[self.setup_select];
                let placed = self
                    .config
                    .meters
                    .iter()
                    .position(|meter| meter.kind == kind);
                match placed {
                    None => self.config.meters.push(config::MeterChoice {
                        kind,
                        side: config::MeterSide::Left,
                    }),
                    Some(at) => {
                        if self.config.meters[at].side == config::MeterSide::Left {
                            self.config.meters[at].side = config::MeterSide::Right;
                        } else {
                            self.config.meters.remove(at);
                            // Keep the cursor on the same catalog row.
                            self.setup_select = config::METER_KINDS
                                .iter()
                                .position(|entry| *entry == kind)
                                .unwrap_or(0);
                        }
                    }
                }
            }
            SetupPane::Columns => {
                let kind = config::COLUMN_KINDS[self.setup_select];
                let chosen = self
                    .config
                    .columns
                    .iter()
                    .position(|choice| choice.kind == kind);
                match chosen {
                    None => self.config.columns.push(config::ColumnChoice {
                        kind,
                        state: config::ColumnState::Shown,
                    }),
                    Some(at) => {
                        if self.config.columns[at].state == config::ColumnState::Shown {
                            self.config.columns[at].state = config::ColumnState::Hidden;
                        } else {
                            // Hidden -> auto: back to the width tiering.
                            self.config.columns.remove(at);
                        }
                    }
                }
            }
        }
    }

    /// Move the cursor's placed meter one row earlier (earlier = -1) or
    /// later within its side; a hidden meter does not move.
    pub fn setup_move(&mut self, direction: i32) {
        if self.setup_pane != SetupPane::Meters {
            return;
        }
        let kind = config::METER_KINDS[self.setup_select];
        let Some(at) = self
            .config
            .meters
            .iter()
            .position(|meter| meter.kind == kind)
        else {
            return;
        };
        let side = self.config.meters[at].side;
        // The neighbors on the same side, in list order.
        let same_side: Vec<usize> = self
            .config
            .meters
            .iter()
            .enumerate()
            .filter(|(_, meter)| meter.side == side)
            .map(|(index, _)| index)
            .collect();
        let position = same_side
            .iter()
            .position(|index| *index == at)
            .expect("the meter is on this side");
        let target = position as i64 + i64::from(direction);
        if !(0..same_side.len() as i64).contains(&target) {
            return;
        }
        let target = same_side[target as usize];
        self.config.meters.swap(at, target);
    }
}
