// SPDX-License-Identifier: MIT OR Apache-2.0
//! Tests of the interface as a person sees it: a state, a frame or a key,
//! and what comes of it. The samples they share are here.

mod actions;
mod header;
mod input;
mod overlays;
mod panels;
mod rows;
mod setup;
mod table;

use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::style::{Color, Style};

use ztop_core::collector::{CollectError, Collector};
use ztop_core::control::{self, Control, Plan};
use ztop_core::model::{
    Battery, BatteryState, Container, Cpu, CpuTimes, Disk, Fan, Gpu, Memory, Metric, NetIf,
    Pressure, Process, ProcessIo, Psi, PsiAvg, Sample, Sensors, TempSensor, Unit,
};

use crate::config::{self, MeterStyle, Theme};
use crate::draw::meters::{MAX_CORE_ROWS, cpu_rows, memory_gauge};
use crate::draw::overlays::help_lines;
use crate::draw::panels::pressure_text;
use crate::draw::text::{GIB, KIB, MIB, bytes_text, rate_text, time_text, uptime_text};
use crate::draw::{draw, draw_lines, gauge_style, status_line, status_parts};
use crate::input::{handle_key_with, handle_mouse, hint_key};
use crate::run::{
    NO_SIGNAL_CATALOG_NOTICE, Pacer, REMOTE_DETAIL_NOTICE, RunFlags, apply_flags, run_plan,
};
use crate::ui::rows::MAX_TREE_DEPTH;
use crate::ui::{Detail, DetailKind, MenuKind, Screen, SetupPane, SortKey, TraceUi, Ui};

/// A collector that only carries out control plans, on this machine: it
/// stands in where a test presses a key and never samples.
#[derive(Debug, Clone, Copy, Default)]
struct LocalPlanExecutor;

impl Collector for LocalPlanExecutor {
    fn sample(&mut self) -> Result<Sample, CollectError> {
        unreachable!("LocalPlanExecutor never samples")
    }
}

/// Press one key with the plans carried out locally, as in a live local
/// session.
fn handle_key(ui: &mut Ui, key: KeyEvent) -> bool {
    let mut local = LocalPlanExecutor;
    handle_key_with(ui, &mut local, key)
}

/// A 4-core, 12-process sample with spread-out values.
fn sample() -> Sample {
    let cores: Vec<CpuTimes> = (0..4)
        .map(|i| CpuTimes {
            user: i as f64 * 10.0,
            system: 1.0,
            nice: 0.0,
            idle: 10.0,
            io_wait: 0.0,
            irq: 0.0,
            soft_irq: 0.0,
            steal: 0.0,
            guest: 0.0,
        })
        .collect();
    let processes = (1..=12)
        .map(|pid| Process {
            pid,
            parent: None,
            user: "alice".to_string(),
            state: if pid % 2 == 0 { "R" } else { "S" }.to_string(),
            name: format!("worker-{pid:02}"),
            cpu_percent: 100.0 / pid as f64,
            mem_percent: pid as f64,
            virtual_bytes: pid as u64 * 1_000_000,
            resident_bytes: pid as u64 * 100_000,
            threads: pid,
            priority: Some((20 + pid) as i32),
            nice: Some(0),
            shared_bytes: Some(4096),
            total_time_ns: Some(pid as u64 * 1_000_000_000),
            start_time_secs: Some(1_700_000_000 + pid as u64),
            processor: Some((pid - 1) % 4),
            command: None,
            is_thread: false,
            kernel_thread: false,
            container: None,
            io: ProcessIo::default(),
        })
        .collect();
    Sample {
        timestamp_ms: 1_700_000_000_000,
        hostname: "host-a".to_string(),
        system: "Linux 6.8.0-test".to_string(),
        threads: Metric::available(78.0, Unit::Count),
        kernel_threads: Metric::available(2.0, Unit::Count),
        cpu: Cpu {
            cores,
            busy_percent: vec![10.0, 25.0, 50.0, 100.0],
            state_percent: vec![CpuTimes::default(); 4],
            frequency_mhz: Vec::new(),
            offline: Vec::new(),
        },
        memory: Memory {
            total: Metric::available(16.0 * GIB, Unit::Bytes),
            used: Metric::available(6.0 * GIB, Unit::Bytes),
            free: Metric::available(10.0 * GIB, Unit::Bytes),
            buffers: Metric::available(340.0 * MIB, Unit::Bytes),
            shared: Metric::available(89.0 * MIB, Unit::Bytes),
            cache: Metric::available(2.0 * GIB, Unit::Bytes),
            swap_total: Metric::available(4.0 * GIB, Unit::Bytes),
            swap_used: Metric::available(GIB, Unit::Bytes),
            compressed: Metric::unavailable(Unit::Bytes),
        },
        load_avg: [0.5, 0.4, 0.3],
        uptime: Metric::available(7_254.0, Unit::Seconds),
        processes,
        disks: Vec::new(),
        net: Vec::new(),
        sensors: Sensors {
            temps: Vec::new(),
            fans: Vec::new(),
            battery: None,
            gpu_watts: Metric::unavailable(Unit::Watts),
            system_watts: Metric::unavailable(Unit::Watts),
        },
        apple_silicon: ztop_core::model::AppleSilicon::default(),
        gpus: Vec::new(),
        pressure: None,
    }
}

/// A tree sample where pid 1 (cpu 100) has children 2 (50) and 3 (33.3),
/// and pid 2 has child 4 (25).
fn sample_with_tree() -> Sample {
    let mut s = sample();
    for (pid, parent) in [(2u32, Some(1u32)), (3, Some(1)), (4, Some(2))] {
        s.processes[(pid - 1) as usize].parent = parent;
    }
    s
}

/// A sample with real I/O rates on worker-01 and totals-only data on
/// worker-02.
fn sample_with_io() -> Sample {
    let mut s = sample();
    s.processes[0].io = ProcessIo {
        read_bytes: Some(1_500_000),
        write_bytes: Some(300_000),
        read_rate: Some(1.5 * MIB),
        write_rate: Some(300.0 * KIB),
    };
    s.processes[1].io = ProcessIo {
        read_bytes: Some(100),
        write_bytes: Some(50),
        read_rate: Some(0.0),
        write_rate: Some(0.0),
    };
    s
}

/// A sample with one disk (usage plus rates) and one interface with
/// rates, matching the core test fixture values.
fn sample_with_disks() -> Sample {
    let mut s = sample();
    s.disks = vec![Disk {
        name: "sda".to_string(),
        read_bytes: 1_474_182 * 512,
        write_bytes: 7_098_027 * 512,
        mount: "/".to_string(),
        total_bytes: 500_000_000_000,
        used_bytes: 150_000_000_000,
        usage_pct: 30.0,
        read_rate: Some(120_000.0),
        write_rate: Some(45_000.0),
    }];
    s.net = vec![NetIf {
        name: "eth0".to_string(),
        rx_bytes: 265_744_198,
        rx_packets: 29_836,
        tx_bytes: 1_193_601,
        tx_packets: 10_693,
        rx_rate: Some(240_000.0),
        tx_rate: Some(60_000.0),
    }];
    s
}

/// A sample with a temperature, a fan and a charging battery.
fn sample_with_sensors() -> Sample {
    let mut s = sample();
    s.sensors.temps = vec![TempSensor {
        label: "SoC".to_string(),
        celsius: Metric::available(45.0, Unit::Celsius),
    }];
    s.sensors.fans = vec![Fan {
        label: "Fan 1".to_string(),
        rpm: Metric::available(1200.0, Unit::RevolutionsPerMinute),
    }];
    s.sensors.battery = Some(Battery {
        percent: Metric::available(87.0, Unit::Percent),
        power_watts: Metric::available(4.25, Unit::Watts),
        state: BatteryState::Charging,
    });
    s
}

/// A sample with one NVIDIA-style card (all metrics) and one card with
/// an unavailable fan, matching the core test fixture values.
fn sample_with_gpus() -> Sample {
    let mut s = sample();
    s.gpus = vec![
        Gpu {
            name: "NVIDIA GeForce RTX 3080".to_string(),
            utilization: Metric::available(63.0, Unit::Percent),
            memory_used: Metric::available(4_294_967_296.0, Unit::Bytes),
            memory_total: Metric::available(10_737_418_240.0, Unit::Bytes),
            watts: Metric::available(212.5, Unit::Watts),
            temperature: Metric::available(71.0, Unit::Celsius),
            fan_percent: Metric::available(45.0, Unit::Percent),
        },
        Gpu {
            name: "AMD GPU (card1)".to_string(),
            utilization: Metric::available(0.0, Unit::Percent),
            memory_used: Metric::unavailable(Unit::Bytes),
            memory_total: Metric::unavailable(Unit::Bytes),
            watts: Metric::unavailable(Unit::Watts),
            temperature: Metric::available(52.0, Unit::Celsius),
            fan_percent: Metric::unavailable(Unit::Percent),
        },
    ];
    s
}

/// Render through the public helper under test.
fn render(ui: &Ui, width: u16, height: u16) -> Vec<String> {
    draw_lines(ui, width, height)
}

fn ui_with(sample: Option<Sample>, error: Option<String>) -> Ui {
    Ui {
        sample,
        error,
        ..Ui::new()
    }
}

/// Renders and hands back the test backend's buffer, so style
/// assertions can look at colors and not only text.
fn render_buffer(ui: &Ui, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
    terminal.draw(|frame| draw(frame, ui)).expect("draw");
    terminal.backend().buffer().clone()
}

/// The foreground colors used on the text row that contains `text`.
fn row_colors(ui: &Ui, text: &str) -> Vec<Color> {
    let lines = render(ui, 80, 24);
    let buffer = render_buffer(ui, 80, 24);
    let Some(y) = lines.iter().position(|line| line.contains(text)) else {
        panic!("no row contains {text:?}");
    };
    (0..buffer.area.width)
        .map(|x| buffer[(x, y as u16)].fg)
        .collect()
}

/// A sample for the Apple Silicon screen: named chip, cluster counts,
/// power readings and a two-point history so the chart draws.
fn sample_with_silicon() -> Sample {
    let mut s = sample();
    s.sensors.gpu_watts = Metric::available(2.1, Unit::Watts);
    s.apple_silicon = ztop_core::model::AppleSilicon {
        chip_name: Some("Apple M3 Pro".into()),
        e_core_count: Metric::available(2.0, Unit::Count),
        p_core_count: Metric::available(2.0, Unit::Count),
        gpu_busy_percent: Metric::available(23.0, Unit::Percent),
        thermal_pressure: Metric::available(0.0, Unit::Count),
        current_watts: Metric::available(12.34, Unit::Watts),
        average_watts: Metric::available(9.87, Unit::Watts),
        peak_watts: Metric::available(15.6, Unit::Watts),
        power_history: vec![
            ztop_core::model::PowerSample {
                timestamp_ms: 1_700_000_000_000,
                watts: 10.0,
            },
            ztop_core::model::PowerSample {
                timestamp_ms: 1_700_000_002_000,
                watts: 12.34,
            },
        ],
        ..ztop_core::model::AppleSilicon::default()
    };
    s
}

/// Dump the 80x24 frame for a human eye:
/// `cargo test -p ztop-tui --lib dump_screen_snapshot -- --ignored --nocapture`
#[test]
#[ignore = "manual inspection helper"]
fn dump_screen_snapshot() {
    let ui = ui_with(Some(sample()), None);
    for (index, row) in render(&ui, 80, 24).iter().enumerate() {
        println!("{index:2}|{row}");
    }
    // A second frame with a cursor and follow mode active.
    let mut ui = ui_with(Some(sample()), None);
    for _ in 0..5 {
        ui.select_next();
    }
    ui.toggle_follow();
    ui.toggle_filter();
    for c in "wor".chars() {
        ui.filter_push(c);
    }
    println!("---- cursor on pid 5, follow on, filter prompt open ----");
    for (index, row) in render(&ui, 80, 24).iter().enumerate() {
        println!("{index:2}|{row}");
    }
    // A third frame with the signal menu open over two tagged processes.
    let mut ui = ui_with(Some(sample()), None);
    ui.tags.insert(4);
    ui.tags.insert(5);
    ui.open_menu();
    for _ in 0..4 {
        ui.menu_next();
    }
    println!("---- tags on 4+5, signal menu open, KILL selected ----");
    for (index, row) in render(&ui, 80, 24).iter().enumerate() {
        println!("{index:2}|{row}");
    }
}

/// Dump the 80x24 setup frame for a human eye:
/// `cargo test -p ztop-tui --lib dump_setup_snapshot -- --ignored --nocapture`
#[test]
#[ignore = "manual inspection helper"]
fn dump_setup_snapshot() {
    let mut ui = ui_with(Some(sample()), None);
    ui.screen = Screen::Setup;
    for (index, row) in render(&ui, 80, 24).iter().enumerate() {
        println!("{index:2}|{row}");
    }
    // A second frame with the second row selected and mono theme.
    ui.setup_next();
    ui.config.theme = Theme::Mono;
    println!("---- second row selected, mono theme ----");
    for (index, row) in render(&ui, 80, 24).iter().enumerate() {
        println!("{index:2}|{row}");
    }
}

/// Dump the 80x24 Apple Silicon frame for a human eye:
/// `cargo test -p ztop-tui --lib dump_silicon_snapshot -- --ignored --nocapture`
#[test]
#[ignore = "manual inspection helper"]
fn dump_silicon_snapshot() {
    let mut ui = ui_with(Some(sample_with_silicon()), None);
    ui.screen = Screen::AppleSilicon;
    for (index, row) in render(&ui, 80, 24).iter().enumerate() {
        println!("{index:2}|{row}");
    }
    // A machine without a chip name shows the explanation instead.
    let mut ui = ui_with(Some(sample()), None);
    ui.screen = Screen::AppleSilicon;
    println!("---- sample without Apple Silicon data ----");
    for (index, row) in render(&ui, 80, 24).iter().enumerate() {
        println!("{index:2}|{row}");
    }
}
