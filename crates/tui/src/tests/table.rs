// SPDX-License-Identifier: MIT OR Apache-2.0
//! The process table: columns, sorting, and colors.

use super::*;

#[test]
fn renders_the_header_and_table_at_80x24() {
    let ui = ui_with(Some(sample()), None);
    let rows = render(&ui, 80, 24);
    assert!(
        rows[0].contains(concat!("zTop ", env!("CARGO_PKG_VERSION"))),
        "{:?}",
        rows[0]
    );
    assert!(rows[0].contains("host-a"), "{:?}", rows[0]);
    assert!(rows[0].contains("up 02:00:54"), "{:?}", rows[0]);
    assert!(rows[0].contains("12 procs"), "{:?}", rows[0]);
    // The CPU row leads with the average meter.
    assert!(rows[1].contains("Avg 46%"), "{:?}", rows[1]);
    // Per-core gauges: one labelled bar per core.
    assert!(rows[1].contains("0 10%"), "{:?}", rows[1]);
    assert!(rows[1].contains("3 100%"), "{:?}", rows[1]);
    // Memory and swap gauges.
    assert!(rows[2].contains("6.0 GiB / 16.0 GiB"), "{:?}", rows[2]);
    assert!(rows[2].contains("1.0 GiB / 4.0 GiB"), "{:?}", rows[2]);
    // Table header, then the busiest process on top (CPU, descending).
    let header_row = rows
        .iter()
        .position(|row| row.contains("PID") && row.contains("CPU%"))
        .expect("table header");
    assert!(
        rows[header_row + 1].contains("worker-01"),
        "{:?}",
        rows[header_row + 1]
    );
    assert!(
        rows[header_row + 1].contains("100.0"),
        "{:?}",
        rows[header_row + 1]
    );
}

#[test]
fn the_io_columns_appear_when_a_process_moves_data() {
    let ui = ui_with(Some(sample_with_io()), None);
    let rows = render(&ui, 80, 24);
    let header_row = rows
        .iter()
        .position(|row| row.contains("RD/s") && row.contains("WR/s"))
        .expect("io header row");
    let first = &rows[header_row + 1];
    // worker-01 sorts first; its rates render compactly, read before
    // write, in the order the header promises. At 80 columns the two
    // new columns squeeze the name down to eight characters.
    assert!(first.contains("worker-0"), "{first:?}");
    assert!(first.contains("1.5Mi"), "{first:?}");
    assert!(first.contains("300Ki"), "{first:?}");
    assert!(
        first.find("1.5Mi") < first.find("300Ki"),
        "read rate should come before the write rate: {first:?}"
    );
}

#[test]
fn the_io_columns_stay_hidden_without_rates() {
    // Totals alone do not open the columns: fixture replay carries
    // totals and must keep rendering exactly as before.
    let mut s = sample();
    s.processes[0].io = ProcessIo {
        read_bytes: Some(100),
        write_bytes: Some(50),
        read_rate: None,
        write_rate: None,
    };
    let ui = ui_with(Some(s), None);
    let rows = render(&ui, 80, 24);
    assert!(
        !rows.iter().any(|row| row.contains("RD/s")),
        "io columns should stay hidden: {rows:?}"
    );
}

#[test]
fn renders_all_processes_at_large_sizes() {
    let ui = ui_with(Some(sample()), None);
    let rows = render(&ui, 200, 50);
    for pid in 1..=12 {
        let name = format!("worker-{pid:02}");
        assert!(
            rows.iter().any(|row| row.contains(&name)),
            "{name} missing at 200x50"
        );
    }
    // The last worker still sits above the fold with room to spare.
    let last = rows
        .iter()
        .position(|row| row.contains("worker-12"))
        .expect("worker-12 row");
    assert!(last < 40, "last row at {last} of 50");
}

#[test]
fn sorts_by_pid_and_memory() {
    let mut ui = ui_with(Some(sample()), None);
    ui.sort = SortKey::Pid;
    ui.descending = false;
    let rows = render(&ui, 80, 24);
    let header_row = rows
        .iter()
        .position(|row| row.contains("PID"))
        .expect("table header");
    assert!(rows[header_row + 1].contains("worker-01"));

    ui.sort = SortKey::Mem;
    ui.descending = true;
    let rows = render(&ui, 80, 24);
    let header_row = rows
        .iter()
        .position(|row| row.contains("MEM%"))
        .expect("table header");
    assert!(rows[header_row + 1].contains("worker-12"));
}

#[test]
fn mp_t_shortcuts_sort_by_mem_cpu_and_time() {
    let mut ui = ui_with(Some(sample()), None);
    for (code, key) in [
        (KeyCode::Char('M'), SortKey::Mem),
        (KeyCode::Char('P'), SortKey::Cpu),
        (KeyCode::Char('T'), SortKey::TotalTime),
    ] {
        handle_key(&mut ui, KeyEvent::from(code));
        assert_eq!(ui.sort, key, "{code:?} sorts by {key:?}");
    }
    // Off the table the shortcuts do nothing: lowercase `t` opens the
    // thermal screen and uppercase `T` must not sort there.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('t')));
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('T')));
    assert_eq!(ui.screen, Screen::Thermal);
    assert_eq!(ui.sort, SortKey::TotalTime);
}

#[test]
fn wide_terminals_gain_start_and_processor_columns() {
    // Clicking the START header (x 60 at 100 columns) sorts by start
    // time descending: worker-12 started last (1_700_000_012) and last
    // ran on core 3, so it leads with an MM/DD HH:MM start cell and
    // the processor id in the CPU column.
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 100, 24);
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        60,
        6,
        screen,
    );
    assert_eq!(ui.sort, SortKey::Start);
    let rows = render(&ui, 100, 24);
    let header_row = rows
        .iter()
        .position(|row| row.contains("START") && row.contains("CPU"))
        .expect("START and CPU headers at 100 columns");
    let first = &rows[header_row + 1];
    assert!(first.contains("worker-12"), "{first:?}");
    // The exact MM/DD HH:MM shape is unit-tested in the clock module
    // (zone-independent); here the date slash and the core id show.
    assert!(first.contains('/'), "{first:?}");
    let cells: Vec<&str> = first.split_whitespace().collect();
    assert!(cells.contains(&"3"), "last processor cell: {first:?}");
    // At 80 columns the extra columns stay hidden and a click at the
    // old TIME+ offset still sorts time, not start.
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 80, 24);
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        60,
        6,
        screen,
    );
    assert!(!render(&ui, 80, 24).iter().any(|row| row.contains("START")));
    // Clicking the CPU column header (x 72) sorts by last processor;
    // the core-3 ties (pids 4, 8, 12) keep their pid order, so
    // worker-04 leads under a stable sort.
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 100, 24);
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        72,
        6,
        screen,
    );
    assert_eq!(ui.sort, SortKey::Processor);
    let rows = render(&ui, 100, 24);
    let header_row = rows
        .iter()
        .position(|row| row.contains("START"))
        .expect("table header");
    assert!(
        rows[header_row + 1].contains("worker-04"),
        "{:?}",
        rows[header_row + 1]
    );
}

#[test]
fn wider_terminals_gain_virt_shr_and_ppid() {
    // 120 columns add VIRT and SHR; PPID waits for 140.
    let at_120 = render(&ui_with(Some(sample()), None), 120, 24);
    assert!(at_120.iter().any(|row| row.contains("VIRT")));
    assert!(at_120.iter().any(|row| row.contains("SHR")));
    assert!(!at_120.iter().any(|row| row.contains("PPID")));
    assert!(
        render(&ui_with(Some(sample()), None), 100, 24)
            .iter()
            .all(|row| !row.contains("VIRT"))
    );
    assert!(
        render(&ui_with(Some(sample()), None), 140, 24)
            .iter()
            .any(|row| row.contains("PPID"))
    );
    // Clicking VIRT (x 76 at 120 columns) sorts by virtual size; the
    // sample scales virtual bytes by pid, so worker-12 leads.
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 120, 24);
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        76,
        6,
        screen,
    );
    assert_eq!(ui.sort, SortKey::Virtual);
    let rows = render(&ui, 120, 24);
    let header_row = rows
        .iter()
        .position(|row| row.contains("VIRT"))
        .expect("VIRT header");
    assert!(
        rows[header_row + 1].contains("worker-12"),
        "{:?}",
        rows[header_row + 1]
    );
    // SHR (x 85) and PPID (x 93 at 140) map to their sort keys too;
    // the sample's shared bytes and parents are all equal or absent,
    // so only the key itself is asserted.
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 120, 24);
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        85,
        6,
        screen,
    );
    assert_eq!(ui.sort, SortKey::Shared);
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 140, 24);
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        93,
        6,
        screen,
    );
    assert_eq!(ui.sort, SortKey::Parent);
}

/// The 160-column tier adds PRI (after PPID) and COMMAND (after NAME).
/// COMMAND sorts by the recorded command line, falling back to the
/// short name the way the NAME column shows it.
#[test]
fn widest_terminals_gain_pri_and_command() {
    let rows = render(&ui_with(Some(sample()), None), 160, 24);
    assert!(rows.iter().any(|row| row.contains("PRI")));
    assert!(rows.iter().any(|row| row.contains("COMMAND")));
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("COMMAND") && row.contains("worker-01 "))
    );
    // The sample's priority is Some(20 + pid): worker-04 shows 24.
    let header = rows.iter().position(|row| row.contains("PRI")).unwrap();
    assert!(
        rows[header + 1..]
            .iter()
            .filter(|row| row.contains("worker-04"))
            .all(|row| row.contains("24")),
        "worker-04 priority missing: {:?}",
        rows[header + 1..]
            .iter()
            .find(|row| row.contains("worker-04"))
    );
    // Clicking PRI sorts by priority; the x anchor comes from the
    // rendered header so the test does not hard-code column math.
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 160, 24);
    let pri_x = rows
        .iter()
        .find(|row| row.contains("PRI"))
        .and_then(|row| row.find("PRI"))
        .expect("PRI header cell") as u16;
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        pri_x,
        6,
        screen,
    );
    assert_eq!(ui.sort, SortKey::Priority);
    // Clicking COMMAND (x 140 at 160) sorts by the command (fallback
    // names here), so worker-12 leads under the default descending.
    let mut ui = ui_with(Some(sample()), None);
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        140,
        6,
        screen,
    );
    assert_eq!(ui.sort, SortKey::Command);
    let rows = render(&ui, 160, 24);
    let header = rows.iter().position(|row| row.contains("COMMAND")).unwrap();
    assert!(
        rows[header + 1].contains("worker-12"),
        "{:?}",
        rows[header + 1]
    );
    // At 140 columns neither column exists. A click at x 139 lands in
    // NAME and sorts by name, as the name column always has.
    let at_140 = render(&ui_with(Some(sample()), None), 140, 24);
    assert!(!at_140.iter().any(|row| row.contains("PRI")));
    assert!(!at_140.iter().any(|row| row.contains("COMMAND")));
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 140, 24);
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        139,
        6,
        screen,
    );
    assert_eq!(ui.sort, SortKey::Name);
}

#[test]
fn the_time_column_shows_total_cpu_time_and_sorts_by_it() {
    let mut ui = ui_with(Some(sample()), None);
    // worker-12 holds 12 s of total CPU time; sorted descending by `T`
    // it must lead the table and read `0:12.0` in the TIME+ column.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('T')));
    let rows = render(&ui, 80, 24);
    let header_row = rows
        .iter()
        .position(|row| row.contains("TIME+"))
        .expect("TIME+ header");
    let first = &rows[header_row + 1];
    assert!(first.contains("worker-12"), "{first:?}");
    assert!(first.contains("0:12.0"), "{first:?}");
    // Clicking the TIME+ header (x 52) sorts the same column.
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 80, 24);
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        52,
        6,
        screen,
    );
    assert_eq!(ui.sort, SortKey::TotalTime);
}

#[test]
fn renders_the_error_state() {
    let ui = ui_with(None, Some("collector is down".to_string()));
    let rows = render(&ui, 80, 24);
    assert!(
        rows[4].contains("error: collector is down"),
        "{:?}",
        rows[4]
    );
    // The table still renders its header with no sample to show.
    assert!(rows.iter().any(|row| row.contains("CPU%")));
}

/// A process that arrived since the previous sample carries the
/// new-process highlight in the color theme, and a plain process
/// carries none. The first sample after startup highlights nothing.
#[test]
fn a_process_new_since_the_last_sample_highlights() {
    let mut ui = ui_with(Some(sample()), None);
    ui.seen = sample().processes.iter().map(|p| p.pid).collect();
    let mut s = sample();
    let mut fresh = s.processes[0].clone();
    fresh.pid = 13;
    fresh.name = "worker-13".into();
    s.processes.push(fresh);
    ui.sample = Some(s);
    let colors = row_colors(&ui, "worker-13");
    assert!(colors.contains(&Color::Yellow), "{colors:?}");
    let colors = row_colors(&ui, "worker-01");
    assert!(!colors.contains(&Color::Yellow), "{colors:?}");
    // The very first sample is not "all new".
    let colors = row_colors(&ui_with(Some(sample()), None), "worker-01");
    assert!(!colors.contains(&Color::Yellow), "{colors:?}");
}

/// A zombie highlights as dying; the mono theme keeps plain text.
#[test]
fn a_zombie_highlights_as_dying_and_mono_stays_plain() {
    let mut s = sample();
    s.processes[3].state = "Z".into();
    let mut ui = ui_with(Some(s), None);
    let colors = row_colors(&ui, "worker-04");
    assert!(colors.contains(&Color::Red), "{colors:?}");
    ui.config.theme = Theme::Mono;
    let colors = row_colors(&ui, "worker-04");
    assert!(!colors.contains(&Color::Red), "{colors:?}");
}

/// Large numbers carry their own colors: over one core of CPU, half
/// the memory, a gibibyte resident. Mono stays plain.
#[test]
fn large_numbers_color_their_cells() {
    let mut s = sample();
    s.processes[0].cpu_percent = 150.0;
    s.processes[0].mem_percent = 60.0;
    s.processes[0].resident_bytes = 2 * GIB as u64;
    let mut ui = ui_with(Some(s), None);
    let colors = row_colors(&ui, "worker-01");
    assert!(
        colors.iter().filter(|c| **c == Color::Red).count() >= 2,
        "{colors:?}"
    );
    assert!(colors.contains(&Color::Yellow), "{colors:?}");
    ui.config.theme = Theme::Mono;
    let colors = row_colors(&ui, "worker-01");
    assert!(colors.iter().all(|c| *c == Color::Reset), "{colors:?}");
}

/// `-s` accepts exactly the documented names, and an unknown one is
/// an error that names the valid choices.
#[test]
fn sort_key_names_parse() {
    use std::str::FromStr;
    for (name, key) in [
        ("pid", SortKey::Pid),
        ("user", SortKey::User),
        ("cpu", SortKey::Cpu),
        ("mem", SortKey::Mem),
        ("res", SortKey::Resident),
        ("virt", SortKey::Virtual),
        ("shr", SortKey::Shared),
        ("pri", SortKey::Priority),
        ("nice", SortKey::Nice),
        ("time", SortKey::TotalTime),
        ("start", SortKey::Start),
        ("core", SortKey::Processor),
        ("ppid", SortKey::Parent),
        ("name", SortKey::Name),
        ("command", SortKey::Command),
    ] {
        assert_eq!(SortKey::from_str(name), Ok(key), "{name}");
    }
    let err = SortKey::from_str("CPU").unwrap_err();
    assert!(err.contains("unknown sort key"), "{err}");
    assert!(err.contains("command"), "{err}");
}

#[test]
fn the_thread_column_sits_between_memory_and_resident() {
    let ui = ui_with(Some(sample()), None);
    let rows = render(&ui, 80, 24);
    let header_row = rows
        .iter()
        .position(|row| row.contains("PID"))
        .expect("table header");
    let header = &rows[header_row];
    let mem = header.find("MEM%").expect("MEM% header");
    let thr = header.find("THR").expect("THR header");
    let res = header.find("RES").expect("RES header");
    assert!(mem < thr && thr < res, "column order in {header:?}");
}

#[test]
fn sort_cycling_and_direction() {
    let mut ui = Ui::new();
    assert_eq!(ui.sort, SortKey::Cpu);
    assert!(ui.descending);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Mem);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Resident);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Virtual);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Shared);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Nice);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::TotalTime);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Start);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Processor);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Parent);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Priority);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Name);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Command);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Pid);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::User);
    ui.cycle_sort();
    assert_eq!(ui.sort, SortKey::Cpu);
    ui.toggle_direction();
    assert!(!ui.descending);
}

/// The container column names the runtime and id of containerized
/// processes at 140 columns and stays hidden below that.
#[test]
fn the_container_column_identifies_containerized_processes() {
    let mut boxed = sample();
    if let Some(process) = boxed.processes.iter_mut().find(|process| process.pid == 5) {
        process.container = Some(Container {
            id: "4a2b1c9d8e7f".to_string(),
            runtime: "docker".to_string(),
        });
    }
    let rows = render(&ui_with(Some(boxed), None), 140, 24);
    assert!(rows.iter().any(|row| row.contains("CTR")));
    assert!(
        rows.iter().any(|row| row.contains("docker 4a2b1c9d8e7f")),
        "the container cell shows: {rows:?}"
    );
    assert!(
        !render(&ui_with(Some(sample()), None), 120, 24)
            .iter()
            .any(|row| row.contains("CTR")),
        "the column hides below 140 columns"
    );
}

/// Forced states override the width tiers in both directions while
/// untouched columns keep their tiering.
#[test]
fn forced_columns_override_the_width_tiers() {
    let mut ui = Ui::new();
    ui.config.columns = vec![
        config::ColumnChoice {
            kind: config::ColumnKind::Virtual,
            state: config::ColumnState::Shown,
        },
        config::ColumnChoice {
            kind: config::ColumnKind::Shared,
            state: config::ColumnState::Hidden,
        },
        config::ColumnChoice {
            kind: config::ColumnKind::Command,
            state: config::ColumnState::Hidden,
        },
        config::ColumnChoice {
            kind: config::ColumnKind::Parent,
            state: config::ColumnState::Shown,
        },
    ];
    // At 80 columns VIRT and PPID are forced on, SHR stays off its
    // 120 tier; the auto columns (START, CPU at 100+) stay off.
    ui.sample = Some(sample());
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("VIRT")), "{rows:?}");
    assert!(rows.iter().any(|row| row.contains("PPID")));
    assert!(!rows.iter().any(|row| row.contains("SHR")));
    assert!(!rows.iter().any(|row| row.contains("START")));
    assert!(!rows.iter().any(|row| row.contains(" CPU ")));
    assert!(!rows.iter().any(|row| row.contains("COMMAND")));
    // At 160 columns the tiers would show everything; the forced
    // hidden COMMAND and SHR stay off while the rest appear.
    let rows = render(&ui, 160, 24);
    assert!(rows.iter().any(|row| row.contains("VIRT")));
    assert!(rows.iter().any(|row| row.contains("PPID")));
    assert!(rows.iter().any(|row| row.contains("PRI")));
    assert!(!rows.iter().any(|row| row.contains("SHR")));
    assert!(!rows.iter().any(|row| row.contains("COMMAND")));
    // The setup screen still lists the forced states.
    ui.screen = Screen::Setup;
    ui.setup_pane = SetupPane::Columns;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("virtual") && row.contains("shown"))
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("shared") && row.contains("hidden"))
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("start") && row.contains("auto"))
    );
}

/// Thread visibility, htop's H (and its hide-kernel-threads K, which
/// stays with the signal menu here): userland threads are hidden and
/// kernel threads shown by default; H cycles both on, then the
/// kernel threads off, then back (docs/parity.md: thread visibility).
#[test]
fn the_threads_cycle_shows_and_hides_rows() {
    let mut s = sample();
    let mut thread = s.processes[0].clone();
    thread.pid = 101;
    thread.parent = Some(s.processes[0].pid);
    thread.is_thread = true;
    thread.name = "worker-01/thr".to_string();
    let mut kernel = s.processes[0].clone();
    kernel.pid = 7;
    kernel.parent = Some(2);
    kernel.kernel_thread = true;
    kernel.name = "kworker-a".to_string();
    s.processes.push(thread);
    s.processes.push(kernel);
    // Default: the userland thread is hidden, the kernel thread shows.
    let mut ui = ui_with(Some(s.clone()), None);
    let rows = render(&ui, 80, 24);
    assert!(!rows.iter().any(|row| row.contains("worker-01/thr")));
    assert!(rows.iter().any(|row| row.contains("kworker-a")));
    // One H: both visible.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('H')));
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-01/thr")));
    assert!(rows.iter().any(|row| row.contains("kworker-a")));
    // Two H: the kernel thread hides.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('H')));
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-01/thr")));
    assert!(!rows.iter().any(|row| row.contains("kworker-a")));
    // Three H: back to the default.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('H')));
    let rows = render(&ui, 80, 24);
    assert!(!rows.iter().any(|row| row.contains("worker-01/thr")));
    assert!(rows.iter().any(|row| row.contains("kworker-a")));
}

/// The program-path toggle, htop's p: ztop shows the recorded
/// command in the name column whenever the OS reports one, so `p`
/// turns it off and back on.
#[test]
fn p_toggles_the_program_path() {
    let mut s = sample();
    s.processes[0].command = Some("opt/tools/worker-01 --serve".to_string());
    let mut ui = ui_with(Some(s), None);
    // Default: the full command is the name column's text.
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("opt/tools/worker-01")),
        "{rows:?}"
    );
    // `p` once: the short name only.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('p')));
    let rows = render(&ui, 80, 24);
    assert!(!rows.iter().any(|row| row.contains("opt/tools/worker-01")));
    assert!(rows.iter().any(|row| row.contains("worker-01")));
    // `p` again: the path returns.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('p')));
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("opt/tools/worker-01")));
}

#[test]
fn the_name_column_shows_the_command_when_the_capture_has_one() {
    // worker-12 carries a recorded command line; the others show
    // their short names as before.
    let mut flat_sample = sample();
    flat_sample.processes[11].command = Some("ztop --watch".to_string());
    let rows = render(&ui_with(Some(flat_sample), None), 80, 24);
    assert!(rows.iter().any(|row| row.contains("ztop --watch")));
    assert!(rows.iter().any(|row| row.contains("worker-04")));
    // Tree mode indents the command like it indented the name.
    let mut tree_sample = sample();
    tree_sample.processes[11].command = Some("ztop --watch".to_string());
    let mut ui = ui_with(Some(tree_sample), None);
    ui.toggle_tree();
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("ztop --watch")));
}
