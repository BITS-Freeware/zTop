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

/// Type `keys` into `ui`: a character is itself, and `<F3>`, `<Enter>`,
/// `<Esc>`, `<Backspace>`, `<Tab>`, `<Up>`, and `<Down>` are those keys.
/// True when the last one quits.
fn type_keys(ui: &mut Ui, keys: &str) -> bool {
    let mut quits = false;
    let mut rest = keys;
    while let Some(first) = rest.chars().next() {
        let (code, length) = match rest.find('>') {
            Some(end) if first == '<' => {
                let code = match &rest[1..end] {
                    "Enter" => KeyCode::Enter,
                    "Esc" => KeyCode::Esc,
                    "Backspace" => KeyCode::Backspace,
                    "Tab" => KeyCode::Tab,
                    "Up" => KeyCode::Up,
                    "Down" => KeyCode::Down,
                    function => KeyCode::F(function[1..].parse().expect("a function key")),
                };
                (code, end + 1)
            }
            _ => (KeyCode::Char(first), first.len_utf8()),
        };
        rest = &rest[length..];
        quits = handle_key(ui, KeyEvent::new(code, KeyModifiers::NONE));
    }
    quits
}

/// What a key is expected to have done.
type Effect = fn(&Ui) -> bool;

/// Every key does what the help says, starting from the process table
/// with the cursor on the first row.
#[test]
fn the_keys_do_what_they_are_labelled() {
    let effects: &[(&str, Effect)] = &[
        ("<Tab>", |ui| ui.sort == SortKey::Mem),
        ("i", |ui| !ui.descending),
        ("M", |ui| ui.sort == SortKey::Mem),
        ("T", |ui| ui.sort == SortKey::TotalTime),
        ("MP", |ui| ui.sort == SortKey::Cpu),
        // Prompts take every printable key, the ones with a meaning too.
        ("<F4>", |ui| ui.filter.as_deref() == Some("")),
        ("<F4>qiZ<Backspace>", |ui| {
            ui.filter.as_deref() == Some("qi") && ui.descending && !ui.paused
        }),
        ("<F4>q<Esc>", |ui| ui.filter.is_none()),
        ("<F3>qi<Backspace><F3>", |ui| {
            ui.search.as_deref() == Some("q")
        }),
        ("<F3>q<Enter>", |ui| ui.search.is_none()),
        ("<F3>q<Esc>", |ui| ui.search.is_none()),
        // The cursor and what follows it.
        ("j", |ui| {
            ui.cursor == ui.ordered_rows().get(1).map(|row| row.process.pid)
        }),
        ("j<Down>k<Up>", |ui| {
            ui.cursor == ui.ordered_rows().first().map(|row| row.process.pid)
        }),
        ("f", |ui| ui.follow == ui.cursor),
        ("fF", |ui| ui.follow.is_none()),
        ("<F5>", |ui| ui.tree),
        ("<F5><F5>", |ui| !ui.tree),
        (" ", |ui| ui.tags.len() == 1),
        (" U", |ui| ui.tags.is_empty()),
        ("u", |ui| ui.user_filter.is_some()),
        ("p", |ui| !ui.show_path),
        ("H", |ui| ui.show_user_threads),
        ("Z", |ui| ui.paused),
        ("ZZ", |ui| !ui.paused),
        // The menus: they open, move, wrap, and close, and take no other
        // key while they are open.
        ("K", |ui| {
            ui.menu.is_some() && ui.menu_kind == MenuKind::Signals
        }),
        ("<F9>j<Down>k", |ui| ui.menu == Some(1)),
        ("<F9>qa", |ui| {
            ui.menu == Some(0) && ui.screen == Screen::ProcessTable
        }),
        ("<F9><Esc>", |ui| ui.menu.is_none()),
        ("I", |ui| ui.menu_kind == MenuKind::IoPriority),
        ("A", |ui| ui.menu_kind == MenuKind::Affinity),
        // The screens, each back to the table on a second press.
        ("a", |ui| ui.screen == Screen::AppleSilicon),
        ("d", |ui| ui.screen == Screen::Disk),
        ("n", |ui| ui.screen == Screen::Network),
        ("o", |ui| ui.screen == Screen::Io),
        ("t", |ui| ui.screen == Screen::Thermal),
        ("g", |ui| ui.screen == Screen::Gpus),
        ("gg", |ui| ui.screen == Screen::ProcessTable),
        // The table's keys do nothing where there is no table.
        ("di<F5> ", |ui| {
            ui.descending && !ui.tree && ui.tags.is_empty()
        }),
        // Setup moves with j and k, and keeps every other key to itself.
        ("<F2>", |ui| ui.screen == Screen::Setup),
        ("<F2>jj<Up>", |ui| ui.setup_select == 1),
        ("<F2>qiZ", |ui| {
            ui.screen == Screen::Setup && ui.descending && !ui.paused
        }),
        // Help closes on any key, which then does nothing else.
        ("<F1>", |ui| ui.help),
        ("<F1>i", |ui| !ui.help && ui.descending),
    ];
    for (keys, effect) in effects {
        let mut ui = ui_with(Some(sample()), None);
        ui.cursor = ui.ordered_rows().first().map(|row| row.process.pid);
        assert!(!type_keys(&mut ui, keys), "{keys:?} quit");
        assert!(effect(&ui), "after {keys:?}: {ui:#?}");
    }
    for keys in ["q", "<Esc>", "aq", "<F9><Esc>q", "<F4>q<Esc>q"] {
        let mut ui = ui_with(Some(sample()), None);
        assert!(type_keys(&mut ui, keys), "{keys:?} did not quit");
    }
    let control_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let mut ui = ui_with(Some(sample()), None);
    type_keys(&mut ui, "<F4>");
    assert!(handle_key(&mut ui, control_c), "Ctrl-C quits a prompt too");
}

/// Renice and the menus act on the process under the cursor, through the
/// collector, and a read-only run refuses them all.
#[test]
fn keys_that_act_go_through_the_collector() {
    struct Agent(Vec<Plan>);
    impl Collector for Agent {
        fn sample(&mut self) -> Result<Sample, CollectError> {
            unreachable!("no key samples")
        }
        fn execute_plan(&mut self, plan: &Plan) -> Vec<(u32, Result<(), String>)> {
            self.0.push(plan.clone());
            plan.pids.iter().map(|pid| (*pid, Ok(()))).collect()
        }
    }
    let press = |ui: &mut Ui, agent: &mut Agent, code| {
        handle_key_with(ui, agent, KeyEvent::new(code, KeyModifiers::NONE));
    };
    let mut agent = Agent(Vec::new());
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(3);
    for code in [
        KeyCode::F(7),
        KeyCode::F(8),
        KeyCode::Char('A'),
        KeyCode::Enter,
        KeyCode::Char('I'),
        KeyCode::Enter,
    ] {
        press(&mut ui, &mut agent, code);
    }
    let actions: Vec<Control> = agent.0.iter().map(|plan| plan.action).collect();
    assert_eq!(
        actions,
        [
            Control::Renice(-1),
            Control::Renice(1),
            Control::Affinity(0b1111),
            Control::IoPriority(control::io_priority_options()[0].1),
        ]
    );
    assert!(agent.0.iter().all(|plan| plan.pids == [3]));

    ui.readonly = true;
    agent.0.clear();
    for code in [KeyCode::F(7), KeyCode::F(9), KeyCode::Char('A')] {
        press(&mut ui, &mut agent, code);
        press(&mut ui, &mut agent, KeyCode::Enter);
    }
    assert_eq!(agent.0, []);
}
