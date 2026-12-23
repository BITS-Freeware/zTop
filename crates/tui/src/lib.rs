// SPDX-License-Identifier: MIT OR Apache-2.0
//! The ztop terminal user interface.
//!
//! The render path is separated from terminal state: [`draw()`] is a pure
//! function of the [`Ui`] state, which is what makes snapshot tests at
//! 80x24 and at large sizes possible without a pty. [`run()`] owns the
//! terminal and a [`Collector`](ztop_core::collector::Collector),
//! sampling once per refresh tick and redrawing.
//!
//! `ui` holds the state, `input` turns keys and clicks into changes to
//! it, `draw` renders it, and `run` ties them together.

mod config;
mod draw;
mod input;
mod run;
mod ui;

#[cfg(test)]
mod tests;

pub use config::{Config, MeterStyle, Theme};
pub use draw::table::RowHighlight;
pub use draw::{draw, draw_lines};
pub use run::{MIN_DELAY, RunFlags, UnavailableCollector, run};
pub use ui::{Detail, DetailKind, MenuKind, Screen, SetupPane, SortKey, TraceUi, TreeRow, Ui};
