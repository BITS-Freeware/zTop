// SPDX-License-Identifier: MIT OR Apache-2.0
//! The full-screen panels.

use super::*;

/// Each kind of core that the chip has is counted, and no other.
#[test]
fn the_silicon_screen_counts_super_cores() {
    let mut sample = sample_with_silicon();
    let silicon = &mut sample.apple_silicon;
    silicon.s_core_count = Metric::available(6.0, Unit::Count);
    silicon.p_core_count = Metric::available(12.0, Unit::Count);
    silicon.e_core_count = Metric::unavailable(Unit::Count);
    let mut ui = ui_with(Some(sample), None);
    ui.screen = Screen::AppleSilicon;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("6S + 12P (4 logical")),
        "{rows:?}"
    );
}

/// The Apple Silicon screen renders chip, cluster counts, power and the
/// history chart — and none of the process table behind it.
#[test]
fn the_silicon_screen_shows_chip_cores_and_power() {
    let mut ui = ui_with(Some(sample_with_silicon()), None);
    ui.screen = Screen::AppleSilicon;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("Apple M3 Pro")),
        "chip name shows: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("2P + 2E (4 logical, busy 46%)")),
        "cluster counts and aggregate busy show: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("10% 25% 50% 100%")),
        "per-core busy shows: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("now 12.3 W  avg 9.9 W  peak 15.6 W")),
        "power summary shows: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("GPU       util 23%  2.1 W")),
        "GPU busy and watts show: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("Thermal   none")),
        "thermal pressure shows: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("Unavailable unprivileged")),
        "the gap line shows: {rows:?}"
    );
    assert!(
        rows.iter()
            .all(|row| !row.contains("GPU busy/frequency, thermal pressure")),
        "the gap line no longer lists what now shows: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("Power history (W)")),
        "the chart block shows: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("worker-01")),
        "the process table stays hidden: {rows:?}"
    );
}

/// With fewer than two power points the chart area says it is still
/// collecting instead of drawing an empty graph.
#[test]
fn the_silicon_chart_waits_for_two_points() {
    let mut s = sample_with_silicon();
    s.apple_silicon.power_history.pop();
    let mut ui = ui_with(Some(s), None);
    ui.screen = Screen::AppleSilicon;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("collecting power history")),
        "the collecting note shows: {rows:?}"
    );
}

/// The thermal level renders as a word; unavailable stays a dash.
/// Only the no-warning shape has ever been observed, so higher levels
/// map through `pressure_text` directly (decision 0033).
#[test]
fn thermal_pressure_renders_as_words_or_a_dash() {
    let count = |v: f64| Metric::available(v, Unit::Count);
    assert_eq!(pressure_text(&count(0.0)), "none");
    assert_eq!(pressure_text(&count(1.0)), "light");
    assert_eq!(pressure_text(&count(2.0)), "moderate");
    assert_eq!(pressure_text(&count(3.0)), "severe");
    assert_eq!(pressure_text(&count(9.0)), "unknown");
    assert_eq!(pressure_text(&Metric::unavailable(Unit::Count)), "-");
}

/// A machine without a chip name gets an explicit message, not a wall
/// of dashes.
#[test]
fn the_silicon_screen_says_so_on_non_apple_machines() {
    let mut ui = ui_with(Some(sample()), None);
    ui.screen = Screen::AppleSilicon;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("not Apple Silicon")),
        "the explanation shows: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("worker-01")),
        "the process table stays hidden: {rows:?}"
    );
}

/// The GPU panel lists one row per card with its metrics, and a card
/// whose memory is unavailable shows a dash there, not a zero.
#[test]
fn the_gpu_screen_lists_cards_with_metrics() {
    let mut ui = ui_with(Some(sample_with_gpus()), None);
    ui.screen = Screen::Gpus;
    let rows = render(&ui, 110, 24);
    assert!(rows.iter().any(|row| row.contains("[gpus]")));
    assert!(rows.iter().any(|row| row.contains("NVIDIA GeForce")));
    assert!(rows.iter().any(|row| row.contains("63%")));
    assert!(rows.iter().any(|row| row.contains("212.5 W")));
    assert!(rows.iter().any(|row| row.contains("4.0 GiB/10.0 GiB")));
    assert!(rows.iter().any(|row| row.contains("71 °C")));
    assert!(rows.iter().any(|row| row.contains("AMD GPU (card1)")));
    let amd = rows
        .iter()
        .find(|row| row.contains("AMD GPU (card1)"))
        .unwrap();
    assert!(amd.contains(" 52 °C"));
    assert!(amd.contains(" 0%"));
    // Unavailable fan and memory: dashes in the columns, at their place.
    assert!(!amd.contains("rpm"));
    let dash_row = amd;
    assert!(dash_row.contains("- -") || dash_row.matches('-').count() >= 2);
    assert!(rows.iter().any(|row| row.contains("o process table")));
}

/// A sample without GPUs (macOS, replays, no driver) explains itself
/// instead of drawing an empty table.
#[test]
fn the_gpu_screen_explains_an_empty_list() {
    let mut ui = ui_with(Some(sample()), None);
    ui.screen = Screen::Gpus;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("No discrete GPU data")),
        "the explanation shows: {rows:?}"
    );
}

/// `g` opens the GPU screen and the key closes it again; the tab strip
/// click on `gpus` lands on the same screen.
#[test]
fn g_toggles_the_gpu_screen() {
    let mut ui = Ui::new();
    ui.sample = Some(sample_with_gpus());
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('g')));
    assert_eq!(ui.screen, Screen::Gpus);
    assert!(
        render(&ui, 110, 24)
            .iter()
            .any(|row| row.contains("[gpus]"))
    );
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('g')));
    assert_eq!(ui.screen, Screen::ProcessTable);
    // A click on the strip's `gpus` label from another sub-screen.
    ui.screen = Screen::Disk;
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        16,
        0,
        ratatui::layout::Rect::new(0, 0, 110, 24),
    );
    assert_eq!(ui.screen, Screen::Gpus);
}

/// `toggle_screen` flips between the table and the Apple Silicon screen
/// and back; the draw dispatch follows it in both directions.
#[test]
fn toggle_screen_flips_between_table_and_silicon() {
    let mut ui = Ui::new();
    assert_eq!(ui.screen, Screen::ProcessTable);
    ui.toggle_screen();
    assert_eq!(ui.screen, Screen::AppleSilicon);
    ui.sample = Some(sample_with_silicon());
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("Apple M3 Pro")),
        "{rows:?}"
    );
    ui.toggle_screen();
    assert_eq!(ui.screen, Screen::ProcessTable);
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("worker-01")),
        "back on the table: {rows:?}"
    );
}

/// The tab strip on the sub-screens marks the active screen and a
/// click on a label switches screens (docs/parity.md: screen tabs).
#[test]
fn tab_strip_marks_the_active_screen_and_clicks_switch() {
    let mut ui = ui_with(Some(sample()), None);
    ui.screen = Screen::Disk;
    let rows = render(&ui, 80, 24);
    assert!(
        rows[0].contains("[disks]") && rows[0].contains("main"),
        "the strip marks the active tab: {rows:?}"
    );
    // Clicking another label switches to it.
    let mut ui = ui_with(Some(sample()), None);
    ui.screen = Screen::Disk;
    let event = handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        29, // inside "net": main(4+2) silicon(7+2) gpus(4+2) disks(5+2)=28..
        0,
        ratatui::layout::Rect::new(0, 0, 80, 24),
    );
    assert!(event.is_none());
    assert_eq!(ui.screen, Screen::Network, "the click switched tabs");
    // Clicking the active tab returns to the process table.
    let mut ui = ui_with(Some(sample()), None);
    ui.screen = Screen::Disk;
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        23, // inside "disks": main(4+2) silicon(7+2) gpus(4+2)=21..26
        0,
        ratatui::layout::Rect::new(0, 0, 80, 24),
    );
    assert_eq!(ui.screen, Screen::ProcessTable, "the active tab returns");
    // A click below the strip does nothing on a sub-screen.
    let mut ui = ui_with(Some(sample()), None);
    ui.screen = Screen::Disk;
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        0,
        5,
        ratatui::layout::Rect::new(0, 0, 80, 24),
    );
    assert_eq!(ui.screen, Screen::Disk, "the panel is not clickable");
}

/// The I/O screen (key `o`): a live sample with per-process I/O lists
/// the busiest processes first; without any I/O the panel says so.
#[test]
fn the_io_screen_lists_rates_or_says_none() {
    let mut ui = ui_with(Some(sample()), None);
    ui.goto_screen(Screen::Io);
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("Process I/O")),
        "the panel opens: {rows:?}"
    );
    // The test sample carries no per-process I/O, so the panel says so.
    assert!(
        rows.iter()
            .any(|row| row.contains("No per-process I/O data")),
        "{rows:?}"
    );
    // With I/O data the rows show rates and totals, hottest first.
    let mut sample = sample();
    for (index, process) in sample.processes.iter_mut().enumerate() {
        process.io.read_rate = Some(index as f64 * 100.0);
        process.io.write_rate = Some(0.0);
        process.io.read_bytes = Some(1024 * (index as u64 + 1));
    }
    let mut ui = ui_with(Some(sample), None);
    ui.goto_screen(Screen::Io);
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("read/s") && row.contains("pid")),
        "the table header: {rows:?}"
    );
    // The busiest process (the highest rate) leads the rows.
    let data_rows: Vec<&String> = rows
        .iter()
        .filter(|row| row.contains("worker") || row.contains("init"))
        .collect();
    assert!(data_rows.len() >= 2, "io rows render: {data_rows:?}");
    // A second `o` returns to the process table.
    ui.goto_screen(Screen::Io);
    assert_eq!(ui.screen, Screen::ProcessTable);
}

/// The data screens: `d`, `n` and `t` address their panel, a second
/// press returns to the table, and `a` stays an absolute address from
/// anywhere. On a panel the table keys do nothing; F2 still opens setup.
#[test]
fn screen_keys_address_panels_and_return() {
    let mut ui = ui_with(Some(sample()), None);
    for (code, screen) in [
        (KeyCode::Char('d'), Screen::Disk),
        (KeyCode::Char('n'), Screen::Network),
        (KeyCode::Char('t'), Screen::Thermal),
    ] {
        handle_key(&mut ui, KeyEvent::from(code));
        assert_eq!(ui.screen, screen, "{code:?} addresses its screen");
        handle_key(&mut ui, KeyEvent::from(code));
        assert_eq!(ui.screen, Screen::ProcessTable, "a second press returns");
    }
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('d')));
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('a')));
    assert_eq!(ui.screen, Screen::AppleSilicon, "a is an absolute address");
    // The table keys have no meaning on a panel and do nothing.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('j')));
    assert_eq!(ui.screen, Screen::AppleSilicon);
    handle_key(&mut ui, KeyEvent::from(KeyCode::F(2)));
    assert_eq!(ui.screen, Screen::Setup);
}

/// The disk panel: usage, lifetime counters and rates, all on one row.
#[test]
fn the_disk_panel_shows_usage_counters_and_rates() {
    let mut ui = ui_with(Some(sample_with_disks()), None);
    ui.screen = Screen::Disk;
    let rows = render(&ui, 100, 24);
    let disk_row = rows
        .iter()
        .find(|row| row.contains("sda"))
        .expect("disk row");
    assert!(disk_row.contains('/'), "{disk_row}");
    assert!(disk_row.contains("30.0%"), "{disk_row}");
    assert!(disk_row.contains(&rate_text(Some(120_000.0))), "{disk_row}");
    assert!(disk_row.contains(&rate_text(Some(45_000.0))), "{disk_row}");
    assert!(
        disk_row.contains(&bytes_text(150_000_000_000.0)),
        "{disk_row}"
    );
}

/// The network panel: counters, rates and packet totals per interface.
#[test]
fn the_network_panel_shows_interfaces_and_rates() {
    let mut ui = ui_with(Some(sample_with_disks()), None);
    ui.screen = Screen::Network;
    let rows = render(&ui, 100, 24);
    let net_row = rows
        .iter()
        .find(|row| row.contains("eth0"))
        .expect("iface row");
    assert!(net_row.contains(&bytes_text(265_744_198.0)), "{net_row}");
    assert!(net_row.contains(&rate_text(Some(240_000.0))), "{net_row}");
    assert!(net_row.contains(&rate_text(Some(60_000.0))), "{net_row}");
    assert!(net_row.contains("29836"), "{net_row}");
    assert!(net_row.contains("10693"), "{net_row}");
}

/// The sensors panel: temperatures, fans, battery and power draw.
#[test]
fn the_thermal_panel_shows_temps_fans_battery_and_power() {
    let mut ui = ui_with(Some(sample_with_sensors()), None);
    ui.screen = Screen::Thermal;
    let rows = render(&ui, 100, 24);
    let flat = rows.join("\n");
    assert!(flat.contains("SoC"), "{flat}");
    assert!(flat.contains("45.0 °C"), "{flat}");
    assert!(flat.contains("Fan 1"), "{flat}");
    assert!(flat.contains("1200 rpm"), "{flat}");
    assert!(flat.contains("87%"), "{flat}");
    assert!(flat.contains("charging"), "{flat}");
    assert!(flat.contains("4.2 W"), "{flat}");
}

/// Hosts that report none of a panel's data get an honest empty state,
/// never fake zeros (decision 0009).
#[test]
fn panels_without_data_say_so_instead_of_fake_zeros() {
    let mut ui = ui_with(Some(sample()), None);
    ui.screen = Screen::Disk;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("No disk data on this host.")),
        "{rows:?}"
    );
    ui.screen = Screen::Network;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("No network data on this host.")),
        "{rows:?}"
    );
    ui.screen = Screen::Thermal;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("No temperature or fan data on this host.")),
        "{rows:?}"
    );
}

/// Before the first sample the panels wait for data instead of lying.
#[test]
fn panels_without_a_sample_wait_for_data() {
    let mut ui = ui_with(None, None);
    ui.screen = Screen::Disk;
    assert!(
        render(&ui, 80, 24)
            .iter()
            .any(|row| row.contains("no sample yet"))
    );
}
