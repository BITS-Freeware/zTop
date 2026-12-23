// SPDX-License-Identifier: MIT OR Apache-2.0
//! The setup screen.

use super::*;

/// `open_setup` remembers the screen it was opened from and closing the
/// setup screen returns there with the save outcome in the notice.
#[test]
fn open_setup_remembers_where_it_returned() {
    let mut ui = Ui::new();
    ui.toggle_screen();
    ui.open_setup();
    assert_eq!(ui.screen, Screen::Setup);
    assert_eq!(ui.setup_return, Screen::AppleSilicon);
    ui.finish_setup(Ok(std::path::PathBuf::from("ztop-config.json")));
    assert_eq!(ui.screen, Screen::AppleSilicon);
    assert!(ui.notice.is_some(), "the save outcome is reported");
    // Opening setup from the table remembers the table instead.
    ui.toggle_screen();
    ui.open_setup();
    assert_eq!(ui.setup_return, Screen::ProcessTable);
    // The setup screen cannot toggle away; `a` cannot reach it, but the
    // method still holds the screen.
    ui.toggle_screen();
    assert_eq!(ui.screen, Screen::Setup);
}

/// The setup screen's rows wrap and each toggle flips its option.
#[test]
fn setup_navigation_wraps_and_toggles() {
    let mut ui = Ui::new();
    assert_eq!(ui.setup_select, 0);
    ui.setup_toggle();
    assert_eq!(ui.config.theme, Theme::Mono);
    ui.setup_toggle();
    assert_eq!(ui.config.theme, Theme::Color);
    ui.setup_next();
    ui.setup_toggle();
    assert!(ui.config.start_in_tree);
    ui.setup_next();
    ui.setup_toggle();
    assert_eq!(
        ui.config.meter_style,
        MeterStyle::Text,
        "row 2 cycles styles"
    );
    ui.setup_toggle();
    assert_eq!(ui.config.meter_style, MeterStyle::Graph);
    ui.setup_prev();
    assert_eq!(ui.setup_select, 1);
    ui.setup_prev();
    assert_eq!(ui.setup_select, 0);
    ui.setup_prev();
    assert_eq!(
        ui.setup_select,
        Ui::SETUP_ROWS - 1,
        "moving up from the first row wraps"
    );
}

/// The setup screen shows the three options with their values, the
/// help line, the config file path, and marks the selected row.
#[test]
fn the_setup_screen_shows_its_options_and_help() {
    let mut ui = Ui::new();
    ui.screen = Screen::Setup;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("> Theme") && row.contains("color")),
        "the theme row, selected: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("Start in tree view") && row.contains("no")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("j/k move")), "{rows:?}");
    assert!(
        rows.iter().any(|row| row.contains("Config file:")),
        "{rows:?}"
    );
    // Moving down moves the marker; toggling the theme changes the value.
    ui.setup_next();
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("> Start in tree view")),
        "the second row, selected: {rows:?}"
    );
    ui.setup_next();
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("> Meter style") && row.contains("bar")),
        "the third row, selected: {rows:?}"
    );
    ui.setup_select = 0;
    ui.config.theme = Theme::Mono;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("Theme") && row.contains("mono"))
    );
}

/// The meter layout renders the placed meters: the left column's
/// meters stack in separate rows, and a right-column meter lands on
/// the same row as the left column's meter at that row
/// (docs/parity.md, header meters).
#[test]
fn the_meter_editor_places_meters_in_both_columns() {
    let mut ui = ui_with(Some(sample()), None);
    ui.config.meters = vec![
        config::MeterChoice {
            kind: config::MeterKind::Memory,
            side: config::MeterSide::Left,
        },
        config::MeterChoice {
            kind: config::MeterKind::Load,
            side: config::MeterSide::Left,
        },
        config::MeterChoice {
            kind: config::MeterKind::Swap,
            side: config::MeterSide::Right,
        },
    ];
    let rows = render(&ui, 100, 24);
    // The first layout row pairs memory (left) with swap (right).
    let pair = rows
        .iter()
        .find(|row| row.contains("6.0 GiB / 16.0 GiB"))
        .expect("memory row");
    assert!(
        pair.contains("1.0 GiB / 4.0 GiB"),
        "swap on the same row: {pair:?}"
    );
    // The load meter takes the next row, on its own.
    let load = rows
        .iter()
        .find(|row| row.contains("load 0.50 0.40 0.30"))
        .expect("load row");
    assert!(!load.contains("6.0 GiB"), "its own row: {load:?}");
}

/// The meter editor: Enter cycles a kind through left, right and
/// off; `,` and `.` move a placed row within its column.
#[test]
fn the_meter_editor_toggles_places_and_moves_rows() {
    let mut ui = Ui::new();
    ui.screen = Screen::Setup;
    ui.setup_pane = SetupPane::Meters;
    ui.config.meters = Vec::new(); // start from an empty layout
    // Memory: off -> left -> right -> off.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert_eq!(
        ui.config.meters,
        vec![config::MeterChoice {
            kind: config::MeterKind::Memory,
            side: config::MeterSide::Left,
        }]
    );
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.config.meters[0].side, config::MeterSide::Right);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert!(ui.config.meters.is_empty());
    // Place load, place memory after it, then move memory above load.
    ui.setup_select = 2; // load
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    ui.setup_select = 0; // memory
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.config.meters[0].kind, config::MeterKind::Load);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char(',')));
    assert_eq!(ui.config.meters[0].kind, config::MeterKind::Memory);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('.')));
    assert_eq!(ui.config.meters[0].kind, config::MeterKind::Load);
    // The editor renders the placement marker on the selected row.
    ui.setup_select = 2; // load
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("> load") && row.contains("<left")),
        "{rows:?}"
    );
}

/// The meter-layout pane opens from the setup main pane and returns
/// to it with Esc; the main pane's Esc still saves and closes.
#[test]
fn the_meter_editor_pane_opens_and_returns() {
    let mut ui = Ui::new();
    handle_key(&mut ui, KeyEvent::from(KeyCode::F(2)));
    assert_eq!(ui.screen, Screen::Setup);
    assert_eq!(ui.setup_pane, SetupPane::Main);
    for _ in 0..6 {
        handle_key(&mut ui, KeyEvent::from(KeyCode::Char('j')));
    }
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.setup_pane, SetupPane::Meters);
    assert_eq!(ui.setup_select, 0);
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("Setup — meter layout")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("> memory")), "{rows:?}");
    // j wraps at the editor's own row count.
    ui.setup_select = config::METER_KINDS.len() - 1;
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('j')));
    assert_eq!(ui.setup_select, 0);
    // Esc returns to the main pane; the save-and-close path then
    // reports through the seam the save tests use (a real Esc would
    // write the user's config file).
    handle_key(&mut ui, KeyEvent::from(KeyCode::Esc));
    assert_eq!(ui.setup_pane, SetupPane::Main);
    ui.finish_setup(Ok(std::path::PathBuf::from("ztop-config.json")));
    assert_eq!(ui.screen, Screen::ProcessTable);
    assert!(
        ui.notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Setup saved")),
        "{:?}",
        ui.notice
    );
}

/// The columns pane renders one row per optional column with its
/// current state (auto for columns absent from the config), and
/// opens from the main pane's "Table columns …" row.
#[test]
fn the_setup_screen_shows_the_columns_pane() {
    let mut ui = Ui::new();
    handle_key(&mut ui, KeyEvent::from(KeyCode::F(2)));
    assert_eq!(ui.setup_pane, SetupPane::Main);
    ui.setup_select = 7; // Table columns …
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.setup_pane, SetupPane::Columns);
    assert_eq!(ui.setup_select, 0);
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("Setup — table columns")),
        "{rows:?}"
    );
    // Every optional column lists with the config's forced state or
    // auto, in COLUMN_KINDS order; the cursor marks the first.
    for kind in config::COLUMN_KINDS {
        assert!(
            rows.iter()
                .any(|row| row.contains(kind.name()) && row.contains("auto")),
            "{} missing: {rows:?}",
            kind.name()
        );
    }
    assert!(rows.iter().any(|row| row.contains("> start")), "{rows:?}");
    // j wraps at the columns pane's own row count.
    ui.setup_select = config::COLUMN_KINDS.len() - 1;
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('j')));
    assert_eq!(ui.setup_select, 0);
    // Esc returns to the main pane, which now shows the row too.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Esc));
    assert_eq!(ui.setup_pane, SetupPane::Main);
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("Table columns")),
        "{rows:?}"
    );
}

/// Enter cycles a column auto -> shown -> hidden -> auto: absent
/// from the config, forced Shown, forced Hidden, removed again.
#[test]
fn the_column_editor_cycles_auto_shown_hidden() {
    let mut ui = Ui::new();
    ui.screen = Screen::Setup;
    ui.setup_pane = SetupPane::Columns;
    ui.setup_select = 2; // virtual
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert_eq!(
        ui.config.columns,
        vec![config::ColumnChoice {
            kind: config::ColumnKind::Virtual,
            state: config::ColumnState::Shown,
        }]
    );
    // Forced shown beats the 80-column tier: VIRT appears. The table
    // renders only off the setup screen, so flip the screen for each
    // render and back before the next key.
    ui.screen = Screen::ProcessTable;
    assert!(render(&ui, 80, 24).iter().any(|row| row.contains("VIRT")));
    ui.screen = Screen::Setup;
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert_eq!(ui.config.columns[0].state, config::ColumnState::Hidden);
    ui.screen = Screen::ProcessTable;
    assert!(!render(&ui, 80, 24).iter().any(|row| row.contains("VIRT")));
    // Back to auto: the choice is removed and the 80-column tier
    // (which hides VIRT) applies again.
    ui.screen = Screen::Setup;
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert!(ui.config.columns.is_empty());
    ui.screen = Screen::ProcessTable;
    assert!(!render(&ui, 80, 24).iter().any(|row| row.contains("VIRT")));
    // A different column starts from its own auto state.
    ui.screen = Screen::Setup;
    ui.setup_select = 1; // processor
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert_eq!(
        ui.config.columns,
        vec![config::ColumnChoice {
            kind: config::ColumnKind::Processor,
            state: config::ColumnState::Shown,
        }]
    );
}

/// The three display toggles edit in place: hiding the I/O line
/// removes it from the header even when the sample carries rates.
#[test]
fn the_setup_screen_shows_the_display_toggles() {
    let mut ui = Ui::new();
    ui.screen = Screen::Setup;
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("Disk and network I/O") && row.contains("shown")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("Pressure (PSI)") && row.contains("shown")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("Sensors row") && row.contains("shown")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("Meter layout …")));
    // Move to the I/O row (tree view and meter style come first) and
    // hide it; then look at the main screen directly (no Esc — that
    // would save the user's real config file).
    ui.setup_select = 3;
    handle_key(&mut ui, KeyEvent::from(KeyCode::Enter));
    assert!(!ui.config.show_io);
    ui.screen = Screen::ProcessTable;
    ui.sample = Some(sample_with_disks());
    let rows = render(&ui, 120, 24);
    assert!(
        rows.iter().all(|row| !row.contains("io  ")),
        "the hidden io line stays hidden: {rows:?}"
    );
}
