// SPDX-License-Identifier: MIT OR Apache-2.0
//! The full-screen panels: GPUs, disk I/O, Apple Silicon, disks, network,
//! and sensors.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use ztop_core::model::{Metric, Process};

use crate::draw::text::{
    battery_percent_text, battery_state_text, bytes_text, metric_bytes, rate_text,
};
use crate::draw::{kv, panel_empty};
use crate::ui::Ui;

/// The GPU panel: one row per discrete card with utilization, memory,
/// power draw, temperature and fan speed. macOS has no discrete cards on
/// the machines zTop targets (its integrated GPU appears on the silicon
/// screen), and replays of recorded captures carry no GPUs, so the panel
/// explains the empty state either way.
pub(crate) fn draw_gpus(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let titled = |title: &'static str| Block::default().borders(Borders::ALL).title(title);
    let Some(sample) = ui.sample.as_ref() else {
        frame.render_widget(
            Paragraph::new(vec![Line::from("no sample yet")]).block(titled("GPUs")),
            area,
        );
        return;
    };
    if sample.gpus.is_empty() {
        frame.render_widget(panel_empty("GPUs", "discrete GPU", 'g'), area);
        return;
    }
    let percent = |metric: &Metric| {
        if metric.available {
            format!("{:.0}%", metric.value)
        } else {
            "-".to_string()
        }
    };
    let celsius = |metric: &Metric| {
        if metric.available {
            format!("{:.0} °C", metric.value)
        } else {
            "-".to_string()
        }
    };
    let watt = |metric: &Metric| {
        if metric.available {
            format!("{:.1} W", metric.value)
        } else {
            "-".to_string()
        }
    };
    let mut lines = vec![Line::from(
        format!(
            "{:<16} {:>6} {:>18} {:>9} {:>8} {:>6}",
            "GPU", "util", "memory", "power", "temp", "fan"
        )
        .bold(),
    )];
    for gpu in sample.gpus.iter() {
        let memory = if gpu.memory_used.available || gpu.memory_total.available {
            format!(
                "{}/{}",
                bytes_text(gpu.memory_used.value),
                bytes_text(gpu.memory_total.value)
            )
        } else {
            "-".to_string()
        };
        lines.push(Line::from(format!(
            "{:<16.16} {:>6} {:>18} {:>9} {:>8} {:>6}",
            gpu.name,
            percent(&gpu.utilization),
            memory,
            watt(&gpu.watts),
            celsius(&gpu.temperature),
            percent(&gpu.fan_percent),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from("o process table · q quit"));
    frame.render_widget(Paragraph::new(lines).block(titled("GPUs")), area);
}

/// The per-process I/O panel: who is reading and writing, at what rate,
/// busiest first. Linux fills `/proc/<pid>/io`; on macOS and in replays
/// the sample carries no per-process I/O and the panel says so.
pub(crate) fn draw_io(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let titled = |title: &'static str| Block::default().borders(Borders::ALL).title(title);
    let Some(sample) = ui.sample.as_ref() else {
        frame.render_widget(
            Paragraph::new(vec![Line::from("no sample yet")]).block(titled("Process I/O")),
            area,
        );
        return;
    };
    let mut rows: Vec<&Process> = sample
        .processes
        .iter()
        .filter(|p| {
            p.io.read_bytes.is_some()
                || p.io.write_bytes.is_some()
                || p.io.read_rate.is_some()
                || p.io.write_rate.is_some()
        })
        .collect();
    if rows.is_empty() {
        frame.render_widget(panel_empty("Process I/O", "per-process I/O", 'o'), area);
        return;
    }
    rows.sort_by(|a, b| {
        let key = |p: &Process| p.io.read_rate.unwrap_or(0.0) + p.io.write_rate.unwrap_or(0.0);
        key(b)
            .partial_cmp(&key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let rate = |rate: Option<f64>| rate.map_or_else(|| "-".to_string(), |r| rate_text(Some(r)));
    let total =
        |bytes: Option<u64>| bytes.map_or_else(|| "-".to_string(), |b| bytes_text(b as f64));
    let mut lines = vec![Line::from(
        format!(
            "{:<7} {:<9} {:>9} {:>9} {:>9} {:>9} {}",
            "pid", "user", "read/s", "write/s", "read", "write", "name"
        )
        .bold(),
    )];
    for process in rows.iter().take(area.height.saturating_sub(5) as usize) {
        lines.push(Line::from(format!(
            "{:<7} {:<9.9} {:>9} {:>9} {:>9} {:>9} {}",
            process.pid,
            process.user,
            rate(process.io.read_rate),
            rate(process.io.write_rate),
            total(process.io.read_bytes),
            total(process.io.write_bytes),
            process.name,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from("o process table · q quit"));
    frame.render_widget(Paragraph::new(lines).block(titled("Process I/O")), area);
}

/// The Apple Silicon screen: chip identity, core counts, memory and power,
/// plus a whole-system power-history chart.
///
/// Sources the unprivileged collector cannot read (cluster utilization and
/// frequency, CPU/ANE power, GPU frequency) render as an explicit gap line
/// instead of fake zeros (decision 0013).
pub(crate) fn draw_silicon(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    use ratatui::symbols::Marker;
    use ratatui::widgets::{Axis, Block, Chart, Dataset, GraphType, Paragraph};
    let titled = |title: &'static str| Block::default().borders(Borders::ALL).title(title);
    let Some(sample) = ui.sample.as_ref() else {
        frame.render_widget(
            Paragraph::new(vec![Line::from("no sample yet")]).block(titled("Apple Silicon")),
            area,
        );
        return;
    };
    let asil = &sample.apple_silicon;
    let Some(chip) = asil.chip_name.as_deref() else {
        let text = vec![
            Line::from("This machine is not Apple Silicon (chip name unknown)."),
            Line::from("Press a to return to the process table."),
        ];
        frame.render_widget(Paragraph::new(text).block(titled("Apple Silicon")), area);
        return;
    };

    let rows = Layout::vertical([Constraint::Length(12), Constraint::Min(1)]).split(area);

    // The kinds of core this chip has, fastest first: "6S + 12P".
    let cores = [
        (&asil.s_core_count, "S"),
        (&asil.p_core_count, "P"),
        (&asil.e_core_count, "E"),
    ]
    .into_iter()
    .filter(|(count, _)| count.available)
    .map(|(count, kind)| format!("{}{kind}", count.value as u64))
    .collect::<Vec<_>>()
    .join(" + ");
    let cores = if cores.is_empty() { "-" } else { &cores };
    let watt = |metric: &Metric| {
        if metric.available {
            format!("{:.1} W", metric.value)
        } else {
            "-".to_string()
        }
    };
    let percent = |metric: &Metric| {
        if metric.available {
            format!("{:.0}%", metric.value)
        } else {
            "-".to_string()
        }
    };
    let bytes = |used: &Metric, total: &Metric, fallback: &str| match (
        metric_bytes(used),
        metric_bytes(total),
    ) {
        (Some(used), Some(total)) if total > 0.0 => {
            format!("{} / {}", bytes_text(used), bytes_text(total))
        }
        _ => fallback.to_string(),
    };
    let logical = sample.cpu.busy_percent.len();
    let busy_mean = if logical > 0 {
        sample.cpu.busy_percent.iter().sum::<f64>() / logical as f64
    } else {
        0.0
    };
    let per_core = sample
        .cpu
        .busy_percent
        .iter()
        .map(|percent| format!("{percent:.0}%"))
        .collect::<Vec<_>>()
        .join(" ");
    let power = format!(
        "now {}  avg {}  peak {}",
        watt(&asil.current_watts),
        watt(&asil.average_watts),
        watt(&asil.peak_watts)
    );
    let info = vec![
        kv("Chip", chip.to_string()),
        kv(
            "Cores",
            format!("{cores} ({logical} logical, busy {busy_mean:.0}%)"),
        ),
        kv(
            "Per-core",
            if per_core.is_empty() {
                "-".to_string()
            } else {
                per_core
            },
        ),
        kv(
            "Memory",
            bytes(&sample.memory.used, &sample.memory.total, "n/a"),
        ),
        kv(
            "Swap",
            bytes(
                &sample.memory.swap_used,
                &sample.memory.swap_total,
                "no swap",
            ),
        ),
        kv("Power", power),
        kv(
            "GPU",
            format!(
                "util {}  {}",
                percent(&asil.gpu_busy_percent),
                watt(&sample.sensors.gpu_watts)
            ),
        ),
        kv("Thermal", pressure_text(&asil.thermal_pressure)),
        Line::from(""),
        Line::from("Unavailable unprivileged: CPU power, ANE power, cluster busy/frequency,"),
        Line::from("GPU frequency (decisions 0011, 0013, 0033)"),
        Line::from(""),
        Line::from("a process table · q quit"),
    ];
    frame.render_widget(Paragraph::new(info).block(titled("Apple Silicon")), rows[0]);

    let points: Vec<(f64, f64)> = asil
        .power_history
        .iter()
        .enumerate()
        .map(|(index, point)| (index as f64, point.watts))
        .collect();
    if points.len() < 2 {
        frame.render_widget(
            Paragraph::new(vec![Line::from("collecting power history…")])
                .block(titled("Power history (W)")),
            rows[1],
        );
        return;
    }
    let peak = points
        .iter()
        .map(|(_, watts)| *watts)
        .fold(0.0_f64, f64::max);
    let chart = Chart::new(vec![
        Dataset::default()
            .marker(Marker::Braille)
            .graph_type(GraphType::Line)
            .data(&points),
    ])
    .block(titled("Power history (W)"))
    .x_axis(Axis::default().bounds([0.0, (points.len() - 1) as f64]))
    .y_axis(Axis::default().bounds([0.0, (peak * 1.2).max(1.0)]));
    frame.render_widget(chart, rows[1]);
}

/// The thermal pressure level as a word; `-` when unavailable (decision
/// 0033: only the no-warning shape is verified, so unknown levels stay
/// absent rather than guessed).
pub(crate) fn pressure_text(metric: &Metric) -> String {
    if !metric.available {
        return "-".to_string();
    }
    match metric.value as u64 {
        0 => "none".to_string(),
        1 => "light".to_string(),
        2 => "moderate".to_string(),
        3 => "severe".to_string(),
        _ => "unknown".to_string(),
    }
}

/// The disk panel: per-disk usage and lifetime I/O counters, with rates
/// where a live collector measured them (a first sample or a fixture has
/// none, shown as `-`). macOS reports no disks today and shows the empty
/// state rather than fake zeros (decision 0009).
pub(crate) fn draw_disks(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let titled = |title: &'static str| Block::default().borders(Borders::ALL).title(title);
    let Some(sample) = ui.sample.as_ref() else {
        frame.render_widget(
            Paragraph::new(vec![Line::from("no sample yet")]).block(titled("Disks")),
            area,
        );
        return;
    };
    if sample.disks.is_empty() {
        frame.render_widget(panel_empty("Disks", "disk", 'd'), area);
        return;
    }
    let size = |bytes: u64| {
        if bytes > 0 {
            bytes_text(bytes as f64)
        } else {
            "-".to_string()
        }
    };
    let rate = |rate: Option<f64>| rate.map_or_else(|| "-".to_string(), |r| rate_text(Some(r)));
    let mut lines = vec![Line::from(
        format!(
            "{:<9} {:<11} {:>9} {:>6} {:>9} {:>6} {:>7} {:>7} {:>5}",
            "device", "mount", "read", "read/s", "write", "write/s", "size", "used", "used%"
        )
        .bold(),
    )];
    for disk in &sample.disks {
        let pct = if disk.total_bytes > 0 {
            format!("{:.1}%", disk.usage_pct)
        } else {
            "-".to_string()
        };
        lines.push(Line::from(format!(
            "{:<9} {:<11.11} {:>9} {:>6} {:>9} {:>6} {:>7} {:>7} {:>5}",
            disk.name,
            disk.mount,
            bytes_text(disk.read_bytes as f64),
            rate(disk.read_rate),
            bytes_text(disk.write_bytes as f64),
            rate(disk.write_rate),
            size(disk.total_bytes),
            size(disk.used_bytes),
            pct,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from("d process table · q quit"));
    frame.render_widget(Paragraph::new(lines).block(titled("Disks")), area);
}

/// The network panel: per-interface lifetime counters with rates where a
/// live collector measured them. Same empty-state rule as the disk panel.
pub(crate) fn draw_network(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let titled = |title: &'static str| Block::default().borders(Borders::ALL).title(title);
    let Some(sample) = ui.sample.as_ref() else {
        frame.render_widget(
            Paragraph::new(vec![Line::from("no sample yet")]).block(titled("Network")),
            area,
        );
        return;
    };
    if sample.net.is_empty() {
        frame.render_widget(panel_empty("Network", "network", 'n'), area);
        return;
    }
    let rate = |rate: Option<f64>| rate.map_or_else(|| "-".to_string(), |r| rate_text(Some(r)));
    let mut lines = vec![Line::from(
        format!(
            "{:<10} {:>9} {:>6} {:>9} {:>6} {:>9} {:>9}",
            "iface", "rx", "rx/s", "tx", "tx/s", "rx pkts", "tx pkts"
        )
        .bold(),
    )];
    for iface in &sample.net {
        lines.push(Line::from(format!(
            "{:<10} {:>9} {:>6} {:>9} {:>6} {:>9} {:>9}",
            iface.name,
            bytes_text(iface.rx_bytes as f64),
            rate(iface.rx_rate),
            bytes_text(iface.tx_bytes as f64),
            rate(iface.tx_rate),
            iface.rx_packets,
            iface.tx_packets,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from("n process table · q quit"));
    frame.render_widget(Paragraph::new(lines).block(titled("Network")), area);
}

/// The sensors panel: temperatures, fans, battery and power draw, one
/// `label value` row each. An absent reading renders as a dash, never a
/// fake zero (decision 0009).
pub(crate) fn draw_thermal(frame: &mut Frame, ui: &Ui, area: ratatui::layout::Rect) {
    let titled = |title: &'static str| Block::default().borders(Borders::ALL).title(title);
    let Some(sample) = ui.sample.as_ref() else {
        frame.render_widget(
            Paragraph::new(vec![Line::from("no sample yet")]).block(titled("Sensors")),
            area,
        );
        return;
    };
    let sensors = &sample.sensors;
    if sensors.temps.is_empty() && sensors.fans.is_empty() && sensors.battery.is_none() {
        frame.render_widget(panel_empty("Sensors", "temperature or fan", 't'), area);
        return;
    }
    let celsius = |metric: &Metric| {
        if metric.available {
            format!("{:.1} °C", metric.value)
        } else {
            "-".to_string()
        }
    };
    let rpm = |metric: &Metric| {
        if metric.available {
            format!("{:.0} rpm", metric.value)
        } else {
            "-".to_string()
        }
    };
    let watt = |metric: &Metric| {
        if metric.available {
            format!("{:.1} W", metric.value)
        } else {
            "-".to_string()
        }
    };
    let mut lines = vec![Line::from("Temperatures".bold())];
    if sensors.temps.is_empty() {
        lines.push(Line::from("  none reported"));
    }
    for sensor in &sensors.temps {
        lines.push(Line::from(format!(
            "  {:<12} {}",
            sensor.label,
            celsius(&sensor.celsius)
        )));
    }
    lines.push(Line::from("Fans".bold()));
    if sensors.fans.is_empty() {
        lines.push(Line::from("  none reported"));
    }
    for fan in &sensors.fans {
        lines.push(Line::from(format!("  {:<12} {}", fan.label, rpm(&fan.rpm))));
    }
    if let Some(battery) = &sensors.battery {
        lines.push(Line::from("Battery".bold()));
        lines.push(Line::from(format!(
            "  {} {} · {}",
            battery_percent_text(&battery.percent),
            battery_state_text(battery.state),
            watt(&battery.power_watts)
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(format!(
        "GPU power {} · system power {}",
        watt(&sensors.gpu_watts),
        watt(&sensors.system_watts)
    )));
    lines.push(Line::from("t process table · q quit"));
    frame.render_widget(Paragraph::new(lines).block(titled("Sensors")), area);
}
