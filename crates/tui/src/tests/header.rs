// SPDX-License-Identifier: MIT OR Apache-2.0
//! The lines and meters above the table.

use super::*;

#[test]
fn time_text_formats_minutes_hours_and_blank() {
    assert_eq!(time_text(None), "");
    assert_eq!(time_text(Some(0)), "0:00.0");
    assert_eq!(time_text(Some(1_000_000_000)), "0:01.0");
    assert_eq!(time_text(Some(3_599_900_000_000)), "59:59.9");
    assert_eq!(time_text(Some(3_600_000_000_000)), "1:00:00");
    assert_eq!(time_text(Some(36_610_000_000_000)), "10:10:10");
}

#[test]
fn sensors_row_applies_only_when_the_sample_has_readings() {
    let mut sample = sample();

    // Without readings the header keeps its five rows: status on row 4.
    let ui = ui_with(Some(sample.clone()), None);
    let rows = render(&ui, 80, 24);
    assert_eq!(rows.len(), 24);
    assert!(
        rows[4].contains("q: quit"),
        "status stays on row 4: {:?}",
        rows[4]
    );
    assert!(!rows[4].contains("°C"));

    // With readings a sixth header row appears between memory and status.
    sample.sensors.temps = vec![
        TempSensor {
            label: "CPU composite".to_string(),
            celsius: Metric::available(78.7, Unit::Celsius),
        },
        TempSensor {
            label: "CPU die 7".to_string(),
            celsius: Metric::available(48.5, Unit::Celsius),
        },
    ];
    sample.sensors.fans = vec![Fan {
        label: "Fan 0".to_string(),
        rpm: Metric::available(1001.0, Unit::RevolutionsPerMinute),
    }];
    sample.sensors.system_watts = Metric::available(17.0, Unit::Watts);
    sample.sensors.gpu_watts = Metric::available(0.3, Unit::Watts);
    let ui = ui_with(Some(sample), None);
    let rows = render(&ui, 80, 24);
    assert_eq!(rows.len(), 24);
    assert!(
        rows[4].starts_with("CPU composite 78.7°C"),
        "sensors row on row 4: {:?}",
        rows[4]
    );
    assert!(
        rows[4].contains("Fan 0 1001rpm"),
        "fan reading present: {:?}",
        rows[4]
    );
    assert!(
        rows[4].contains("Sys 17.0W"),
        "system power present: {:?}",
        rows[4]
    );
    assert!(
        rows[5].contains("q: quit"),
        "status moves to row 5: {:?}",
        rows[5]
    );
}

/// The header's info line shows the local clock (its exact value
/// follows the machine's time zone, so the test matches the shape),
/// the task counts and the system string.
#[test]
fn the_header_info_line_shows_clock_tasks_and_system() {
    let ui = ui_with(Some(sample()), None);
    let rows = render(&ui, 80, 24);
    let clock = &rows[3][..8.min(rows[3].len())];
    assert!(
        clock.len() == 8
            && clock.chars().nth(2) == Some(':')
            && clock.chars().nth(5) == Some(':')
            && clock.chars().all(|c| c.is_ascii_digit() || c == ':'),
        "the info line opens with a clock: {:?}",
        rows[3]
    );
    assert!(
        rows[3].contains("Tasks: 12, 6 running"),
        "task counts present: {:?}",
        rows[3]
    );
    assert!(
        rows[3].contains("Linux 6.8.0-test"),
        "system string present: {:?}",
        rows[3]
    );
    assert!(
        !rows[3].contains("bat"),
        "no battery, no claim: {:?}",
        rows[3]
    );
}

/// When the sample carries a battery the info line reports its
/// percentage and state.
#[test]
fn the_header_info_line_shows_the_battery_when_present() {
    let mut sample = sample();
    // Keep the line short: without thread counts the battery segment
    // fits the 80-column test terminal.
    sample.threads = Metric::unavailable(Unit::Count);
    sample.kernel_threads = Metric::unavailable(Unit::Count);
    sample.sensors.battery = Some(Battery {
        percent: Metric::available(87.0, Unit::Percent),
        state: BatteryState::Discharging,
        power_watts: Metric::available(12.5, Unit::Watts),
    });
    let ui = ui_with(Some(sample), None);
    let rows = render(&ui, 80, 24);
    assert!(
        rows[3].contains("bat 87% discharging"),
        "battery present: {:?}",
        rows[3]
    );
}

/// The info line reports the host's thread and kernel-thread counts
/// when the sample carries them.
#[test]
fn the_info_line_reports_thread_counts_when_the_sample_carries_them() {
    let ui = ui_with(Some(sample()), None);
    let rows = render(&ui, 80, 24);
    assert!(
        rows[3].contains("78 thr") && rows[3].contains("2 kthr"),
        "thread counts present: {:?}",
        rows[3]
    );
}

/// When the platform reports no thread counts the info line stays
/// quiet about them instead of claiming zero.
#[test]
fn the_info_line_omits_thread_counts_when_unavailable() {
    let mut sample = sample();
    sample.threads = Metric::unavailable(Unit::Count);
    sample.kernel_threads = Metric::unavailable(Unit::Count);
    let ui = ui_with(Some(sample), None);
    let rows = render(&ui, 80, 24);
    assert!(
        !rows[3].contains("thr") && !rows[3].contains("kthr"),
        "no thread claims: {:?}",
        rows[3]
    );
}

/// The title shows the mean CPU frequency when the sample carries
/// core frequencies, and stays quiet when it does not.
#[test]
fn the_title_shows_the_mean_frequency_when_reported() {
    let mut sample = sample();
    sample.cpu.frequency_mhz = vec![Metric::available(3115.0, Unit::Hertz)];
    let mut quiet = sample.clone();
    quiet.cpu.frequency_mhz = Vec::new();
    let ui = ui_with(Some(sample), None);
    let rows = render(&ui, 80, 24);
    assert!(
        rows[0].contains("f 3.1 GHz"),
        "frequency in the title: {:?}",
        rows[0]
    );
    let ui = ui_with(Some(quiet), None);
    assert!(
        !render(&ui, 80, 24)[0].contains(" f "),
        "no frequency claim: {:?}",
        render(&ui, 80, 24)[0]
    );
}

/// The CPU row leads with an average meter before the per-core ones.
#[test]
fn the_cpu_row_leads_with_an_average_meter() {
    let ui = ui_with(Some(sample()), None);
    let rows = render(&ui, 80, 24);
    assert!(
        rows[1].contains("Avg"),
        "average meter present: {:?}",
        rows[1]
    );
}

/// Regression: a core that is switched off was drawn as an idle one,
/// and pulled the average down.
#[test]
fn a_core_that_is_off_says_so_and_leaves_the_average_alone() {
    let mut s = sample();
    s.cpu.busy_percent = vec![80.0, 0.0, 60.0, 0.0];
    s.cpu.offline = vec![1, 3];
    let rows = render(&ui_with(Some(s), None), 80, 24);
    assert!(rows[1].contains("Avg 70%"), "{:?}", rows[1]);
    assert!(rows[1].contains("1 off") && rows[1].contains("3 off"));
    assert!(rows[1].contains("2 60%"), "{:?}", rows[1]);
}

/// The per-core meters split the busy fill by state: user `█`, nice
/// `▓`, system `▒`, io-wait `░`, rare states `·` — legible in mono
/// through the characters and in color through the styles too.
#[test]
fn the_core_bars_split_the_states() {
    let mut s = sample();
    s.cpu.busy_percent = vec![50.0, 0.0, 0.0, 0.0];
    s.cpu.state_percent = vec![
        CpuTimes {
            user: 30.0,
            nice: 10.0,
            system: 10.0,
            ..CpuTimes::default()
        },
        CpuTimes::default(),
        CpuTimes::default(),
        CpuTimes::default(),
    ];
    let rows = render(&ui_with(Some(s), None), 80, 24);
    let row = &rows[1];
    assert!(row.contains("0 50%"), "core label: {row:?}");
    assert!(row.contains('▓'), "nice band: {row:?}");
    assert!(row.contains('▒'), "system band: {row:?}");
}

/// A meter without recorded state shares (a capture from before the
/// split existed) fills plainly with the user character.
#[test]
fn a_core_bar_without_state_shares_fills_plainly() {
    let mut s = sample();
    s.cpu.busy_percent = vec![0.0, 0.0, 0.0, 100.0];
    // sample() carries all-zero shares already.
    let rows = render(&ui_with(Some(s), None), 80, 24);
    let row = &rows[1];
    assert!(row.contains("3 100%"), "core label: {row:?}");
    let filled = row.split("3 100%").nth(1).unwrap_or("");
    let solid = filled.chars().take_while(|c| *c == '█').count();
    assert!(solid >= 5, "plain fill after the label: {row:?}");
}

/// The header's disk and network I/O meter line shows the rates the
/// collector measured between samples, and disappears entirely while
/// nothing has a rate (fixtures, first samples).
#[test]
fn the_io_line_reports_disk_and_net_rates() {
    let mut s = sample();
    s.disks.push(Disk {
        name: "sda".into(),
        read_bytes: 0,
        write_bytes: 0,
        mount: "/".into(),
        total_bytes: 0,
        used_bytes: 0,
        usage_pct: 0.0,
        read_rate: Some(1.25 * MIB),
        write_rate: Some(512.0 * 1024.0),
    });
    s.net.push(NetIf {
        name: "eth0".into(),
        rx_bytes: 0,
        rx_packets: 0,
        tx_bytes: 0,
        tx_packets: 0,
        rx_rate: Some(5.0 * MIB),
        tx_rate: Some(120.0 * 1024.0),
    });
    let rows = render(&ui_with(Some(s), None), 80, 24);
    let io = rows
        .iter()
        .find(|row| row.contains("io  "))
        .expect("io meter line");
    assert!(io.contains("sda r 1.2 MiB/s w 512 KiB/s"), "{io:?}");
    assert!(io.contains("eth0 r 5.0 MiB/s t 120 KiB/s"), "{io:?}");
}

#[test]
fn the_io_line_stays_hidden_without_rates() {
    // sample() carries no disk or net rates at all.
    let rows = render(&ui_with(Some(sample()), None), 80, 24);
    assert!(rows.iter().all(|row| !row.contains("io  ")));
}

/// The pressure line reports the 10-second averages: cpu has no
/// `full` kind, memory and i/o do.
#[test]
fn the_psi_line_reports_pressure_averages() {
    let mut s = sample();
    s.pressure = Some(Pressure {
        cpu: Psi {
            some: PsiAvg {
                ten: 12.3,
                sixty: 8.0,
                three_hundred: 4.0,
            },
            full: None,
        },
        memory: Psi {
            some: PsiAvg {
                ten: 0.1,
                sixty: 0.0,
                three_hundred: 0.0,
            },
            full: Some(PsiAvg {
                ten: 0.0,
                sixty: 0.0,
                three_hundred: 0.0,
            }),
        },
        io: Psi {
            some: PsiAvg {
                ten: 2.3,
                sixty: 1.0,
                three_hundred: 0.5,
            },
            full: Some(PsiAvg {
                ten: 1.1,
                sixty: 0.5,
                three_hundred: 0.2,
            }),
        },
    });
    let rows = render(&ui_with(Some(s), None), 80, 24);
    let psi = rows
        .iter()
        .find(|row| row.contains("psi  "))
        .expect("psi meter line");
    assert!(
        psi.contains("psi  cpu s 12.3%  ·  mem s 0.1% f 0.0%  ·  io s 2.3% f 1.1%"),
        "{psi:?}"
    );
}

#[test]
fn the_psi_line_stays_hidden_without_pressure() {
    // sample() carries no pressure at all.
    let rows = render(&ui_with(Some(sample()), None), 80, 24);
    assert!(rows.iter().all(|row| !row.contains("psi  ")));
}

/// The memory gauge label reports compressed memory when the sample
/// carries it (macOS), and nothing about it when it does not (Linux).
#[test]
fn the_memory_gauge_label_reports_compressed_when_the_sample_carries_it() {
    let mut s = sample();
    // 1 MiB so the breakdown fits in the 80-col gauge.
    s.memory.compressed = Metric::available(1.0 * 1024.0 * 1024.0, Unit::Bytes);
    // Test memory_gauge directly at 80 cols so the breakdown fits.
    let (_, label) = memory_gauge(&s.memory, 80);
    assert!(
        label.contains("comp 1.0 MiB"),
        "compressed in the label: {:?}",
        label
    );
    let (_, label) = memory_gauge(&sample().memory, 80);
    assert!(
        !label.contains("comp"),
        "no compressed claim on Linux: {:?}",
        label
    );
}

/// The memory gauge label fits the gauge's width and keeps a few
/// columns for the bar: the breakdown joins only as far as it fits,
/// while the used/total pair always stays.
#[test]
fn the_memory_gauge_label_fits_the_gauge_and_keeps_the_bar_room() {
    let sample = sample();
    let gib = 1024.0 * 1024.0 * 1024.0;
    let (ratio, wide) = memory_gauge(&sample.memory, 72);
    assert!((ratio - 6.0 * gib / (16.0 * gib)).abs() < 1e-9, "ratio");
    assert_eq!(
        wide,
        "6.0 GiB / 16.0 GiB · buf 340.0 MiB shmem 89.0 MiB cache 2.0 GiB"
    );
    let (_, narrow) = memory_gauge(&sample.memory, 48);
    assert_eq!(narrow, "6.0 GiB / 16.0 GiB · buf 340.0 MiB");
    let (_, tiny) = memory_gauge(&sample.memory, 12);
    assert!(
        tiny.starts_with("6.0 GiB / 16.0 GiB"),
        "used/total survives a tiny gauge: {tiny}"
    );
}

/// Placing an io meter hides the automatic io line and draws the
/// same rates as a header cell in the right column; removing the
/// meter brings the line back — the same data never shows twice.
#[test]
fn a_placed_io_meter_replaces_the_io_line_and_back() {
    let mut ui = ui_with(Some(sample_with_disks()), None);
    let before = render(&ui, 120, 24);
    let line_row = before
        .iter()
        .find(|row| row.contains("io  sda"))
        .expect("automatic io line");
    assert_eq!(
        line_row.find("io  sda"),
        Some(0),
        "the automatic line sits at column 0"
    );
    // Keep the default meters and add the io meter to the right
    // column.
    ui.config.meters.push(config::MeterChoice {
        kind: config::MeterKind::Io,
        side: config::MeterSide::Right,
    });
    let rows = render(&ui, 120, 24);
    let cell_row = rows
        .iter()
        .find(|row| row.contains("io  sda"))
        .expect("io meter cell");
    assert_eq!(
        cell_row.find("io  sda"),
        Some(72),
        "the meter cell sits in the right column (60% split)"
    );
    assert!(
        rows.iter().all(|row| !row.starts_with("io ")),
        "no automatic line remains: {rows:?}"
    );
    // Removing the meter brings the line back.
    ui.config.meters.pop();
    assert!(
        render(&ui, 120, 24)
            .iter()
            .any(|row| row.starts_with("io  "))
    );
}

/// The same rule for the pressure line and the sensors row: placing
/// the pressure or temperature meter replaces its automatic line,
/// and the meter cells carry the same readings.
#[test]
fn placed_pressure_and_temperature_meters_replace_their_lines() {
    let mut s = sample_with_sensors();
    s.pressure = Some(Pressure {
        cpu: Psi {
            some: PsiAvg {
                ten: 12.3,
                sixty: 0.0,
                three_hundred: 0.0,
            },
            full: None,
        },
        memory: Psi {
            some: PsiAvg::default(),
            full: Some(PsiAvg::default()),
        },
        io: Psi {
            some: PsiAvg {
                ten: 2.3,
                sixty: 0.0,
                three_hundred: 0.0,
            },
            full: Some(PsiAvg::default()),
        },
    });
    let mut ui = ui_with(Some(s), None);
    let rows = render(&ui, 120, 24);
    assert!(rows.iter().any(|row| row.contains("psi  cpu s 12.3%")));
    assert!(rows.iter().any(|row| row.contains("SoC 45.0°C")));
    ui.config.meters = vec![
        config::MeterChoice {
            kind: config::MeterKind::Psi,
            side: config::MeterSide::Right,
        },
        config::MeterChoice {
            kind: config::MeterKind::Temps,
            side: config::MeterSide::Right,
        },
    ];
    let rows = render(&ui, 120, 24);
    assert!(
        rows.iter().all(|row| !row.starts_with("psi")),
        "the automatic line is gone: {rows:?}"
    );
    assert!(
        rows.iter().all(|row| !row.starts_with("SoC")),
        "the sensors row is gone: {rows:?}"
    );
    // Both text meters stack in the right column, one row each.
    let psi_row = rows
        .iter()
        .position(|row| row.contains("cpu s 12.3%"))
        .expect("psi cell");
    let temps_row = rows
        .iter()
        .position(|row| row.contains("SoC 45.0"))
        .expect("temps cell");
    assert_ne!(psi_row, temps_row, "one row per right-column meter");
    assert_eq!(
        rows[psi_row].find("psi  cpu"),
        Some(72),
        "the psi cell sits in the right column"
    );
}

/// The battery meter shows charge and state where a battery exists,
/// and says so where there is none — never an empty meter.
#[test]
fn the_battery_meter_shows_the_charge_or_n_a() {
    let mut ui = ui_with(Some(sample_with_sensors()), None);
    ui.config.meters = vec![config::MeterChoice {
        kind: config::MeterKind::Battery,
        side: config::MeterSide::Right,
    }];
    let rows = render(&ui, 100, 24);
    let cell = rows
        .iter()
        .find(|row| row.contains("87%"))
        .expect("battery");
    assert!(cell.contains("charging"), "{cell:?}");
    let mut ui = ui_with(Some(sample()), None);
    ui.config.meters = vec![config::MeterChoice {
        kind: config::MeterKind::Battery,
        side: config::MeterSide::Right,
    }];
    assert!(
        render(&ui, 100, 24)
            .iter()
            .any(|row| row.contains("battery n/a"))
    );
}

/// The meter styles change the header: text drops the fill, led draws
/// a strip of marks, graph draws the history sparkline, and the
/// history trims to 120 samples (docs/parity.md, meter styles).
#[test]
fn meter_styles_change_the_header_rendering() {
    // Text: the numbers stay, the fill character disappears.
    let mut ui = ui_with(Some(sample()), None);
    ui.config.meter_style = MeterStyle::Text;
    let rows = render(&ui, 100, 24);
    assert!(rows.iter().any(|row| row.contains("Avg")));
    assert!(
        rows.iter().take(3).all(|row| !row.contains('█')),
        "text style drops the bars: {rows:?}"
    );

    // Led: the label leads a strip of marks.
    let mut ui = ui_with(Some(sample()), None);
    ui.config.meter_style = MeterStyle::Led;
    let rows = render(&ui, 100, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("Avg") && row.contains('|')),
        "led style draws a strip: {rows:?}"
    );

    // Graph: the sparkline renders from history, trimmed to 120.
    let mut ui = ui_with(Some(sample()), None);
    ui.config.meter_style = MeterStyle::Graph;
    for _ in 0..130 {
        ui.apply(Ok(sample()));
    }
    assert_eq!(ui.avg_history.len(), 120, "the history trims");
    ui.avg_history = vec![0.5; 30];
    let rows = render(&ui, 100, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("Avg") && row.contains('▅')),
        "graph style draws the sparkline: {rows:?}"
    );
}

/// `gauge_style` passes colors through in color mode and drops them in
/// mono mode.
#[test]
fn gauge_style_follows_the_theme() {
    let mut ui = Ui::new();
    assert_eq!(gauge_style(&ui, Style::new().green()), Style::new().green());
    ui.config.theme = Theme::Mono;
    assert_eq!(gauge_style(&ui, Style::new().green()), Style::new());
}

#[test]
fn bytes_and_uptime_helpers() {
    assert_eq!(bytes_text(6.0 * GIB), "6.0 GiB");
    assert_eq!(bytes_text(1.5 * MIB), "1.5 MiB");
    assert_eq!(bytes_text(2.0 * KIB), "2 KiB");
    assert_eq!(bytes_text(5.0), "5 B");
    assert_eq!(
        uptime_text(&Metric::available(7_254.0, Unit::Seconds)),
        "02:00:54"
    );
    assert_eq!(
        uptime_text(&Metric::available(3.0 * 86_400.0 + 60.0, Unit::Seconds)),
        "3d 00:01:00"
    );
    assert_eq!(uptime_text(&Metric::unavailable(Unit::Seconds)), "n/a");
}

/// Regression (audit F-27): the procs and Tasks counts included the
/// thread rows shown with the threads toggle.
#[test]
fn thread_rows_are_not_counted_as_processes() {
    let mut s = sample();
    for pid in 100..105 {
        let mut thread = s.processes[0].clone();
        thread.pid = pid;
        thread.is_thread = true;
        thread.state = "R".to_string();
        s.processes.push(thread);
    }
    let mut ui = ui_with(Some(s), None);
    ui.show_user_threads = true;
    let lines = draw_lines(&ui, 160, 30);
    assert!(lines[0].contains("12 procs"), "{:?}", lines[0]);
    let info = lines
        .iter()
        .find(|line| line.contains("Tasks:"))
        .expect("info line");
    assert!(info.contains("Tasks: 12, 6 running"), "{info}");
}

/// Nit: every core shared one row, so a large machine's meters were
/// too narrow to read. Past CORES_PER_ROW they wrap onto more rows.
#[test]
fn many_cores_wrap_onto_more_rows() {
    let mut s = sample();
    s.cpu.busy_percent = vec![25.0; 40];
    let ui = ui_with(Some(s), None);
    assert_eq!(cpu_rows(&ui), 3);
    let lines = draw_lines(&ui, 200, 40);
    assert!(lines[1].contains("Avg"), "{:?}", lines[1]);
    assert!(lines[2].contains("16 25%"), "{:?}", lines[2]);
    assert!(lines[3].contains("39 25%"), "{:?}", lines[3]);
}
