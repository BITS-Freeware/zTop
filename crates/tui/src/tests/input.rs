// SPDX-License-Identifier: MIT OR Apache-2.0
//! Keys, clicks, and the run loop.

use super::*;

/// `Z` pauses sampling: the flag flips, the status line says so, and
/// a second press resumes. Works off the process table too.
#[test]
fn z_toggles_pause_and_the_status_line_says_so() {
    let mut ui = ui_with(Some(sample()), None);
    assert!(!ui.paused);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('Z')));
    assert!(ui.paused);
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("paused")));
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('Z')));
    assert!(!ui.paused);
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().all(|row| !row.contains("paused")));
    // Pause is global: it toggles on the disk screen too.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('d')));
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('Z')));
    assert!(ui.paused);
}

/// Ctrl-L requests a full repaint (the event loop clears the screen);
/// a plain `l` does nothing.
#[test]
fn ctrl_l_requests_a_redraw_and_plain_l_does_not() {
    let mut ui = ui_with(Some(sample()), None);
    handle_key(
        &mut ui,
        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL),
    );
    assert!(ui.redraw_requested);
    ui.redraw_requested = false;
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('l')));
    assert!(!ui.redraw_requested);
}

/// `-u`, `-s` and `--readonly` shape the first frame; `-d` becomes the
/// event loop's poll timeout and `-t` feeds `Config.start_in_tree`,
/// neither of which passes through here.
#[test]
fn run_flags_shape_the_first_frame() {
    let mut ui = ui_with(Some(sample()), None);
    apply_flags(
        &mut ui,
        &RunFlags {
            readonly: true,
            user: Some("alice".to_string()),
            sort: Some(SortKey::Nice),
            delay: Duration::from_secs(1),
            signals: None,
        },
    );
    assert!(ui.readonly);
    assert_eq!(ui.user_filter.as_deref(), Some("alice"));
    assert_eq!(ui.sort, SortKey::Nice);
    // A starting sort key begins descending, like a click on it.
    assert!(ui.descending);

    // No flags: nothing changes.
    let mut ui = ui_with(Some(sample()), None);
    apply_flags(
        &mut ui,
        &RunFlags {
            readonly: false,
            user: None,
            sort: None,
            delay: Duration::from_secs(1),
            signals: None,
        },
    );
    assert!(!ui.readonly);
    assert!(ui.user_filter.is_none());
}

/// function bar"): a left click on a process row moves the selection
/// to that row, and the wheel walks the selection.
#[test]
fn clicking_a_row_selects_it() {
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 80, 24);
    // Sensorless fixture: the table starts at y 5 — border, column
    // header, then the rows — so the first row sits at y 7.
    let first = ui.ordered_rows()[0].process.pid;
    let second = ui.ordered_rows()[1].process.pid;
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        0,
        7,
        screen,
    );
    assert_eq!(ui.cursor, Some(first));
    handle_mouse(&mut ui, MouseEventKind::ScrollDown, 0, 7, screen);
    assert_eq!(ui.cursor, Some(second));
}

/// A click on a column header sorts by that column; clicking the
/// column that already sorts flips the direction.
#[test]
fn clicking_the_header_sorts_then_flips() {
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 80, 24);
    let pids: Vec<u32> = ui.ordered_rows().iter().map(|r| r.process.pid).collect();
    // The PID column starts at x 0, so column 0 is its header cell.
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        0,
        6,
        screen,
    );
    assert_eq!(
        ui.ordered_rows()[0].process.pid,
        *pids.iter().max().unwrap()
    );
    handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        0,
        6,
        screen,
    );
    assert_eq!(
        ui.ordered_rows()[0].process.pid,
        *pids.iter().min().unwrap()
    );
}

/// A click on the function bar replays the key its label names: the
/// `i: reverse` hint flips the sort direction like pressing i.
#[test]
fn clicking_a_function_bar_hint_replays_the_key() {
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 80, 24);
    // The status row sits at y 3 on the sensorless fixture; find the
    // hint's column in the same string the draw path renders.
    let line = status_parts(&ui).join(" · ");
    let x = line.split("i: reverse").next().unwrap().chars().count() as u16;
    let procs = ui.ordered_rows();
    let last = procs.last().unwrap().process.pid;
    let key = handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        x,
        4,
        screen,
    )
    .expect("the i hint replays i");
    handle_key(&mut ui, key);
    assert_eq!(ui.ordered_rows()[0].process.pid, last);
}

/// Clicking the `d: disks` hint replays d: the hint bar reaches the
/// panels too (at a width wide enough to show the label).
#[test]
fn clicking_the_disks_hint_replays_d() {
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 200, 24);
    let line = status_parts(&ui).join(" · ");
    let x = line.split("d: disks").next().unwrap().chars().count() as u16;
    let key = handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        x,
        4,
        screen,
    )
    .expect("the d hint replays d");
    handle_key(&mut ui, key);
    assert_eq!(ui.screen, Screen::Disk);
}

/// The `q: quit` hint replays q, which quits — the full click path
/// reaches the same handler the keyboard uses.
#[test]
fn clicking_quit_replays_the_quit_key() {
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 80, 24);
    // `q: quit` starts the function bar, so column 0 lands on it.
    let key = handle_mouse(
        &mut ui,
        MouseEventKind::Down(MouseButton::Left),
        0,
        4,
        screen,
    )
    .expect("the q hint replays q");
    assert!(handle_key(&mut ui, key), "the replayed q quits");
}

/// While a prompt (filter, search, signal menu) is open the mouse
/// does nothing, matching the keyboard where the prompt eats keys.
#[test]
fn clicks_are_ignored_while_a_prompt_is_open() {
    let mut ui = ui_with(Some(sample()), None);
    let screen = ratatui::layout::Rect::new(0, 0, 80, 24);
    ui.toggle_filter();
    assert!(ui.filter.is_some());
    assert_eq!(
        handle_mouse(
            &mut ui,
            MouseEventKind::Down(MouseButton::Left),
            0,
            6,
            screen
        ),
        None
    );
    assert_eq!(
        handle_mouse(
            &mut ui,
            MouseEventKind::Down(MouseButton::Left),
            0,
            4,
            screen
        ),
        None
    );
    assert_eq!(ui.cursor, None);
}

/// Regression (audit F-22): each key restarted the wait for the next
/// sample, so steady typing held sampling off indefinitely.
#[test]
fn keys_do_not_push_the_next_sample_back() {
    let start = std::time::Instant::now();
    let delay = Duration::from_secs(1);
    let mut pacer = Pacer::new(delay, start);
    // A key every 100 ms: each wait is what is left of the second.
    for step in 1..10u64 {
        let now = start + Duration::from_millis(step * 100);
        assert!(!pacer.due(now));
        assert_eq!(
            pacer.wait(now, false, Duration::from_millis(150)),
            Duration::from_millis(1000 - step * 100)
        );
    }
    assert!(pacer.due(start + delay));
    assert!(!pacer.due(start + delay), "the next one is a delay later");
    assert!(pacer.due(start + delay * 2));
    // A slice caps the wait while something else needs the loop.
    assert_eq!(
        pacer.wait(start + delay * 2, true, Duration::from_millis(150)),
        Duration::from_millis(150)
    );
}
