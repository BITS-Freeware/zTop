// SPDX-License-Identifier: MIT OR Apache-2.0
//! The lines and meters above the process table.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use ztop_core::model::{Psi, Sample};

use crate::config::{self, Theme};
use crate::draw::meters::{cpu_rows, draw_cpu_row, memory_gauge, render_meter, swap_gauge};
use crate::draw::status_line;
use crate::draw::text::{
    battery_percent_text, battery_state_text, frequency_text, per_second_text, uptime_text,
};
use crate::ui::Ui;

/// Whether the sensors row shows: the config wants it, no temperature
/// meter is placed, and the sample carries something (temps, fans or
/// power draw).
fn sensors_present(ui: &Ui) -> bool {
    if !ui.config.show_temps || meter_placed(ui, config::MeterKind::Temps) {
        return false;
    }
    ui.sample.as_ref().is_some_and(|sample| {
        let sensors = &sample.sensors;
        !sensors.temps.is_empty()
            || !sensors.fans.is_empty()
            || sensors.gpu_watts.available
            || sensors.system_watts.available
    })
}

/// The placed meters, split by column: the left column's kinds then the
/// right column's, each in the layout's list order.
fn meter_columns(ui: &Ui) -> (Vec<config::MeterKind>, Vec<config::MeterKind>) {
    let mut left = Vec::new();
    let mut right = Vec::new();
    for meter in &ui.config.meters {
        match meter.side {
            config::MeterSide::Left => left.push(meter.kind),
            config::MeterSide::Right => right.push(meter.kind),
        }
    }
    (left, right)
}

/// How many meter rows the layout needs below the CPU row: the longer
/// of the two columns.
fn meter_rows(ui: &Ui) -> u16 {
    let (left, right) = meter_columns(ui);
    left.len().max(right.len()) as u16
}

/// Is this meter kind placed in the layout? Placing io, pressure or
/// temps as a meter replaces its automatic line (the same data must not
/// show twice).
fn meter_placed(ui: &Ui, kind: config::MeterKind) -> bool {
    ui.config.meters.iter().any(|meter| meter.kind == kind)
}

/// The header's row count: title, cpu, one row per layout meter pair,
/// info and the status bar, plus the disk/network I/O line when the
/// sample carries rates and the config wants it, plus the pressure line
/// and the sensors line under the same rule. The default layout's one
/// meter row is the memory/swap row the header always drew.
pub(crate) fn header_height(ui: &Ui) -> u16 {
    3 + cpu_rows(ui)
        + meter_rows(ui)
        + u16::from(io_line(ui).is_some())
        + u16::from(psi_line(ui).is_some())
        + u16::from(sensors_present(ui))
}

pub(crate) fn draw_header(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let with_sensors = sensors_present(ui);
    let io = io_line(ui);
    let psi = psi_line(ui);
    let (left, right) = meter_columns(ui);
    let meter_count = left.len().max(right.len());
    let mut constraints = vec![
        Constraint::Length(1),            // title
        Constraint::Length(cpu_rows(ui)), // cpu
    ];
    for _ in 0..meter_count {
        constraints.push(Constraint::Length(1)); // one layout row
    }
    if io.is_some() {
        constraints.push(Constraint::Length(1)); // io rates
    }
    if psi.is_some() {
        constraints.push(Constraint::Length(1)); // pressure stalls
    }
    constraints.push(Constraint::Length(1)); // info
    if with_sensors {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(1)); // status
    let rows = Layout::vertical(constraints).split(area);
    frame.render_widget(Paragraph::new(title_line(ui)), rows[0]);
    draw_cpu_row(frame, ui, rows[1]);
    // Each layout row pairs the left column's meter with the right
    // column's (60%/40%, the split the built-in memory/swap row always
    // used); a row whose pair is missing on one side renders the meter
    // it has in its own slot and leaves the other empty.
    let mut next = 2;
    for index in 0..meter_count {
        let halves = Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(rows[next]);
        if let Some(kind) = left.get(index) {
            draw_meter_cell(frame, ui, halves[0], *kind);
        }
        if let Some(kind) = right.get(index) {
            draw_meter_cell(frame, ui, halves[1], *kind);
        }
        next += 1;
    }
    if let Some(io) = io {
        frame.render_widget(Paragraph::new(io), rows[next]);
        next += 1;
    }
    if let Some(psi) = psi {
        frame.render_widget(Paragraph::new(psi), rows[next]);
        next += 1;
    }
    frame.render_widget(Paragraph::new(info_line(ui)), rows[next]);
    next += 1;
    if with_sensors {
        frame.render_widget(Paragraph::new(sensors_line(ui)), rows[next]);
        next += 1;
    }
    let status = Paragraph::new(status_line(ui));
    let status = match ui.config.theme {
        Theme::Color => status.style(Style::new().dim()),
        Theme::Mono => status,
    };
    frame.render_widget(status, rows[next]);
}

/// Render one placed meter in its slot. Gauge kinds use the configured
/// meter style and their own history; the text kinds (io, pressure,
/// temps) render as plain text — their data has no natural 0–100 scale,
/// and pretending otherwise would draw a meaningless bar.
fn draw_meter_cell(
    frame: &mut Frame,
    ui: &Ui,
    area: ratatui::layout::Rect,
    kind: config::MeterKind,
) {
    let Some(sample) = &ui.sample else {
        return;
    };
    match kind {
        config::MeterKind::Memory => {
            let (ratio, label) = memory_gauge(&sample.memory, area.width as usize);
            render_meter(
                frame,
                ui,
                area,
                ratio,
                label,
                Style::new().cyan(),
                &ui.mem_history,
            );
        }
        config::MeterKind::Swap => {
            let (ratio, label) = swap_gauge(&sample.memory);
            render_meter(
                frame,
                ui,
                area,
                ratio,
                label,
                Style::new().yellow(),
                &ui.swap_history,
            );
        }
        config::MeterKind::Load => {
            // The bar scales the one-minute average against the core
            // count: 1.0 is every core busy.
            let cores = sample.cpu.busy_percent.len().max(1) as f64;
            let ratio = (sample.load_avg[0] / cores).clamp(0.0, 1.0);
            let label = format!(
                "load {:.2} {:.2} {:.2}",
                sample.load_avg[0], sample.load_avg[1], sample.load_avg[2]
            );
            render_meter(
                frame,
                ui,
                area,
                ratio,
                label,
                Style::new().blue(),
                &ui.load_history,
            );
        }
        config::MeterKind::Battery => match &sample.sensors.battery {
            Some(battery) if battery.percent.available => {
                let ratio = (battery.percent.value / 100.0).clamp(0.0, 1.0);
                let label = format!(
                    "{} {}",
                    battery_percent_text(&battery.percent),
                    battery_state_text(battery.state)
                );
                render_meter(
                    frame,
                    ui,
                    area,
                    ratio,
                    label,
                    Style::new().green(),
                    &ui.battery_history,
                );
            }
            _ => frame.render_widget(Paragraph::new("battery n/a"), area),
        },
        config::MeterKind::Io => {
            let text = io_text(ui).unwrap_or_else(|| "(no io rates yet)".to_string());
            frame.render_widget(Paragraph::new(text), area);
        }
        config::MeterKind::Psi => {
            let text = psi_text(ui).unwrap_or_else(|| "(no pressure data)".to_string());
            frame.render_widget(Paragraph::new(text), area);
        }
        config::MeterKind::Temps => {
            let text = sensors_text(ui).unwrap_or_else(|| "(no sensors)".to_string());
            frame.render_widget(Paragraph::new(text), area);
        }
    }
}

/// The disk and network I/O meter text: rates the live Linux collector
/// measured between samples (`r` read, `w` written, `r` received,
/// `t` transmitted). An entry without a rate — a fixture replay or a
/// collector's first sample — shows nothing for that device, and the
/// text is absent entirely while nothing has a rate yet.
fn io_text(ui: &Ui) -> Option<String> {
    let sample = ui.sample.as_ref()?;
    let mut parts: Vec<String> = Vec::new();
    for disk in &sample.disks {
        let (Some(read), Some(write)) = (disk.read_rate, disk.write_rate) else {
            continue;
        };
        parts.push(format!(
            "{} r {} w {}",
            disk.name,
            per_second_text(read),
            per_second_text(write)
        ));
    }
    for iface in &sample.net {
        let (Some(rx), Some(tx)) = (iface.rx_rate, iface.tx_rate) else {
            continue;
        };
        parts.push(format!(
            "{} r {} t {}",
            iface.name,
            per_second_text(rx),
            per_second_text(tx)
        ));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!("io  {}", parts.join("  ·  ")))
}

/// The automatic I/O line: only when the config wants it and no io
/// meter is placed — placing one replaces the line, so the same rates
/// never show twice.
fn io_line(ui: &Ui) -> Option<Line<'static>> {
    if !ui.config.show_io || meter_placed(ui, config::MeterKind::Io) {
        return None;
    }
    io_text(ui).map(Line::from)
}

/// The pressure stall (PSI) meter text, Linux only: the share of wall
/// time tasks stalled waiting for cpu, memory and i/o (the 10-second
/// averages; `s` = some tasks stalled, `f` = all stalled). The kernel
/// reports no `full` for cpu. Absent when the sample carries no
/// pressure — macOS collectors, replays of older fixtures, kernels
/// with PSI disabled.
fn psi_text(ui: &Ui) -> Option<String> {
    let pressure = ui.sample.as_ref()?.pressure.as_ref()?;
    let kind = |psi: &Psi| {
        let mut text = format!("s {:.1}%", psi.some.ten);
        if let Some(full) = psi.full {
            text.push_str(&format!(" f {:.1}%", full.ten));
        }
        text
    };
    Some(format!(
        "psi  cpu {}  ·  mem {}  ·  io {}",
        kind(&pressure.cpu),
        kind(&pressure.memory),
        kind(&pressure.io)
    ))
}

/// The automatic pressure line: only when the config wants it and no
/// pressure meter is placed — placing one replaces the line.
fn psi_line(ui: &Ui) -> Option<Line<'static>> {
    if !ui.config.show_psi || meter_placed(ui, config::MeterKind::Psi) {
        return None;
    }
    psi_text(ui).map(Line::from)
}

fn title_line(ui: &Ui) -> Line<'static> {
    let mut spans = vec![
        Span::from("zTop ").bold(),
        Span::from(env!("CARGO_PKG_VERSION")),
    ];
    if let Some(sample) = &ui.sample {
        spans.push(Span::from(format!(
            "  {}  up {}  {} procs{}  load {:.2} {:.2} {:.2}",
            sample.hostname,
            uptime_text(&sample.uptime),
            process_count(sample),
            frequency_text(sample),
            sample.load_avg[0],
            sample.load_avg[1],
            sample.load_avg[2],
        )));
    }
    Line::from(spans)
}

/// How many processes a sample holds: its thread rows, present while
/// the threads toggle shows them, are counted by the `thr` figure
/// instead (audit F-27).
fn process_count(sample: &Sample) -> usize {
    sample.processes.iter().filter(|p| !p.is_thread).count()
}

/// The header's info line: the local clock, the task counts, the system
/// string and the battery — each shown only when the sample carries it.
fn info_line(ui: &Ui) -> Line<'static> {
    let Some(sample) = &ui.sample else {
        return Line::from("");
    };
    let mut spans = vec![Span::from(ztop_core::clock::local_time_text(sample.timestamp_ms)).bold()];
    spans.push(Span::from(format!(
        "  Tasks: {}, {} running",
        process_count(sample),
        sample
            .processes
            .iter()
            .filter(|process| !process.is_thread && process.state == "R")
            .count(),
    )));
    if sample.threads.available {
        spans.push(Span::from(format!("  {} thr", sample.threads.value as u64)));
    }
    if sample.kernel_threads.available {
        spans.push(Span::from(format!(
            "  {} kthr",
            sample.kernel_threads.value as u64
        )));
    }
    if !sample.system.is_empty() {
        spans.push(Span::from(format!("  {}", sample.system)));
    }
    if let Some(battery) = &sample.sensors.battery {
        spans.push(Span::from(format!(
            "  bat {} {}",
            battery_percent_text(&battery.percent),
            battery_state_text(battery.state),
        )));
    }
    Line::from(spans)
}

pub(crate) fn cpu_percent_mean(sample: &Sample) -> Option<f64> {
    let busy = &sample.cpu.busy_percent;
    if busy.is_empty() {
        return None;
    }
    Some(busy.iter().sum::<f64>() / busy.len() as f64)
}

/// One compact line of sensor readings, when the host reports any.
///
/// Renders the collector's own labels verbatim; the row only exists when
/// there is something to show, so an empty list never draws an empty line.
fn sensors_text(ui: &Ui) -> Option<String> {
    let sample = ui.sample.as_ref()?;
    let mut parts: Vec<String> = Vec::new();
    for temp in sample.sensors.temps.iter().take(3) {
        if temp.celsius.available {
            parts.push(format!("{} {:.1}°C", temp.label, temp.celsius.value));
        }
    }
    for fan in sample.sensors.fans.iter().take(1) {
        if fan.rpm.available {
            parts.push(format!("{} {}rpm", fan.label, fan.rpm.value as u32));
        }
    }
    if sample.sensors.system_watts.available {
        parts.push(format!("Sys {:.1}W", sample.sensors.system_watts.value));
    }
    if sample.sensors.gpu_watts.available {
        parts.push(format!("GPU {:.1}W", sample.sensors.gpu_watts.value));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("  "))
    }
}

fn sensors_line(ui: &Ui) -> Line<'static> {
    Line::from(sensors_text(ui).unwrap_or_default())
}
