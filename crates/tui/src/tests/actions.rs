// SPDX-License-Identifier: MIT OR Apache-2.0
//! Tags, signals, and the pickers.

use super::*;

/// `ztop connect` hands the remote agent's catalog to the signal
/// menu, so a signal goes out under the target's own number: STOP
/// is 17 on macOS and 19 on Linux. An empty catalog (the agent's
/// list could not be read) refuses the menu instead of falling back
/// to this machine's numbers.
#[test]
fn the_signal_menu_uses_the_target_machines_numbers() {
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(sample().processes[0].pid);
    apply_flags(
        &mut ui,
        &RunFlags {
            readonly: false,
            user: None,
            sort: None,
            delay: Duration::from_secs(1),
            signals: Some(vec![("STOP".to_string(), 17), ("TERM".to_string(), 15)]),
        },
    );
    ui.open_menu();
    assert_eq!(ui.menu, Some(0), "the menu opens");
    assert_eq!(ui.menu_len(), 2);
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("> STOP (17)")),
        "the agent's numbers show: {rows:?}"
    );
    let plan = ui.confirm_menu().expect("a plan");
    assert_eq!(plan.action, Control::Signal(17));

    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(sample().processes[0].pid);
    apply_flags(
        &mut ui,
        &RunFlags {
            readonly: false,
            user: None,
            sort: None,
            delay: Duration::from_secs(1),
            signals: Some(Vec::new()),
        },
    );
    ui.open_menu();
    assert!(ui.menu.is_none(), "no catalog, no menu");
    assert_eq!(ui.notice.as_deref(), Some(NO_SIGNAL_CATALOG_NOTICE));
}

/// `--readonly` refuses the signal menu and every plan: the notice
/// says so, nothing opens, nothing executes.
#[test]
fn readonly_refuses_the_signal_menu_and_every_plan() {
    let mut ui = ui_with(Some(sample()), None);
    ui.readonly = true;
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('K')));
    assert!(ui.menu.is_none(), "the menu must not open");
    let notice = ui.notice.clone().expect("refusal notice");
    assert!(notice.contains("read-only"), "{notice:?}");
    // F7 (renice lower) never reaches control::execute either: the
    // notice is exactly the refusal, not an execution report. Renice
    // needs a target, so put the cursor on a row first.
    ui.notice = None;
    ui.cursor = Some(sample().processes[0].pid);
    handle_key(&mut ui, KeyEvent::from(KeyCode::F(7)));
    assert_eq!(
        ui.notice.as_deref(),
        Some("read-only: signals and renice are disabled"),
    );
    // Without the flag the menu opens as usual (it needs a target,
    // so the cursor is on a row).
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(sample().processes[0].pid);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('K')));
    assert!(ui.menu.is_some());
}

#[test]
fn space_tags_the_cursor_and_u_clears_all() {
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(2);
    ui.toggle_tag();
    assert_eq!(ui.tags.len(), 1);
    assert!(ui.tags.contains(&2));
    // Tagged rows carry a `*` before the name; the status line counts.
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("* worker-02")),
        "the tagged row shows a star: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("* worker-03")),
        "untagged rows stay clean: {rows:?}"
    );
    let status = status_line(&ui).to_string();
    assert!(status.contains("tagged:1"), "status: {status}");
    // Space again untags; tags survive a fresh sample.
    ui.toggle_tag();
    assert!(ui.tags.is_empty());
    ui.toggle_tag();
    ui.cursor = Some(3);
    ui.toggle_tag();
    ui.apply(Ok(sample()));
    assert_eq!(ui.tags.len(), 2);
    // `U` clears every tag at once.
    ui.untag_all();
    assert!(ui.tags.is_empty());
    // Space without a cursor is a no-op.
    ui.cursor = None;
    ui.toggle_tag();
    assert!(ui.tags.is_empty());
}

#[test]
fn c_tags_the_visible_descendants() {
    let mut ui = ui_with(Some(sample_with_tree()), None);
    ui.toggle_tree();
    ui.cursor = Some(1);
    ui.tag_children();
    // Children 2 and 3 plus grandchild 4 — but not the cursor itself.
    assert!(ui.tags.contains(&2));
    assert!(ui.tags.contains(&3));
    assert!(ui.tags.contains(&4));
    assert!(!ui.tags.contains(&1));
    assert_eq!(ui.tags.len(), 3);
    // Tagged descendants show the marker; the untagged root does not.
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("*   └─ worker-02")),
        "the tagged child shows a star: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("worker-01") && !row.contains('*')),
        "the root stays untagged: {rows:?}"
    );
    // `c` without a cursor does nothing.
    let mut empty = ui_with(Some(sample()), None);
    empty.tag_children();
    assert!(empty.tags.is_empty());
}

#[test]
fn the_signal_menu_targets_the_tag_set_or_the_cursor() {
    let mut ui = ui_with(Some(sample()), None);
    // Nothing tagged and nothing selected: the menu stays closed.
    ui.open_menu();
    assert!(ui.menu.is_none());
    // Opening over a process offers the signals from the top.
    ui.cursor = Some(4);
    ui.open_menu();
    assert_eq!(ui.menu, Some(0));
    // Enter turns the selection into a plan over the cursor's process.
    ui.menu_next();
    ui.menu_next();
    assert_eq!(ui.menu, Some(2));
    let plan = ui.confirm_menu().expect("plan");
    assert_eq!(plan.pids, vec![4]);
    assert_eq!(plan.action, Control::Signal(3), "the third entry is QUIT");
    assert!(ui.menu.is_none(), "Enter closes the menu");
    // The tag set takes over from the cursor, in pid order.
    ui.tags.insert(2);
    ui.tags.insert(3);
    ui.open_menu();
    let plan = ui.confirm_menu().expect("plan");
    assert_eq!(plan.pids, vec![2, 3]);
}

#[test]
fn the_menu_wraps_and_cancels() {
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(1);
    ui.open_menu();
    let count = control::common_signals().len();
    ui.menu_prev();
    assert_eq!(ui.menu, Some(count - 1), "wraps upward");
    ui.menu_next();
    assert_eq!(ui.menu, Some(0), "wraps back down");
    ui.close_menu();
    assert!(ui.confirm_menu().is_none(), "a closed menu never acts");
}

#[test]
fn renice_plans_target_the_tags_or_the_cursor() {
    let mut ui = ui_with(Some(sample()), None);
    assert!(ui.renice_plan(-1).is_none(), "no target, no plan");
    ui.cursor = Some(4);
    assert_eq!(
        ui.renice_plan(-1),
        Some(Plan {
            pids: vec![4],
            action: Control::Renice(-1),
        })
    );
    // The tag set wins over the cursor, in pid order.
    ui.tags.insert(3);
    ui.tags.insert(2);
    assert_eq!(
        ui.renice_plan(1),
        Some(Plan {
            pids: vec![2, 3],
            action: Control::Renice(1),
        })
    );
}

/// Executes plans locally (the default trait impl), so the notice
/// tests exercise the real control path.
struct LocalExec;

impl Collector for LocalExec {
    fn sample(&mut self) -> Result<Sample, CollectError> {
        unreachable!("the notice tests never sample")
    }
}

#[test]
fn a_plan_reports_its_outcome_in_the_notice() {
    let mut ui = ui_with(Some(sample()), None);
    let mut collector = LocalExec;
    // Signal 0 performs the permission check but sends nothing, so the
    // real plan path runs without disturbing anything.
    run_plan(
        &mut ui,
        &mut collector,
        &Plan {
            pids: vec![std::process::id()],
            action: Control::Signal(0),
        },
    );
    let notice = ui.notice.clone().expect("notice");
    assert!(notice.contains("signal SIG0"), "{notice}");
    assert!(notice.contains("1 pid(s)"), "{notice}");
    // A pid that cannot be acted on is reported with the first failure.
    run_plan(
        &mut ui,
        &mut collector,
        &Plan {
            pids: vec![399_999_999],
            action: Control::Renice(-1),
        },
    );
    let notice = ui.notice.clone().expect("notice");
    assert!(notice.contains("renice -1"), "{notice}");
    assert!(notice.contains("0 ok, 1 failed"), "{notice}");
    // The notice clears with the next sample.
    ui.apply(Ok(sample()));
    assert!(ui.notice.is_none());
}

#[test]
fn the_menu_renders_as_a_centered_popup() {
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(1);
    ui.menu = Some(5);
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("Send signal")),
        "the popup title shows: {rows:?}"
    );
    // The menu lists each platform's numbers in number order, so the
    // marker row is derived from the shared list rather than a fixed
    // name: index 5 is TERM on macOS but USR1 on Linux.
    let (name, number) = control::common_signals()[5];
    assert!(
        rows.iter()
            .any(|row| row.contains(&format!("> {name} ({number})"))),
        "the selection marker shows: {rows:?}"
    );
    let (kill, kill_number) = control::common_signals()[4];
    assert!(
        rows.iter()
            .any(|row| row.contains(&format!("  {kill} ({kill_number})"))),
        "unselected rows keep the two-space indent: {rows:?}"
    );
}

/// The I/O priority picker (I) lists the classes and levels, moves
/// with wrap-around, and Enter builds the plan with the chosen
/// value; Esc closes it. The Linux actions still open on any
/// platform — applying reports the platform's refusal.
#[test]
fn the_io_priority_picker_lists_and_confirms() {
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(1);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('I')));
    assert_eq!(ui.menu_kind, MenuKind::IoPriority);
    assert_eq!(ui.menu, Some(0));
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("Set I/O priority")),
        "the picker opens: {rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("> Best-effort 0")));
    // j moves down nine rows: Realtime 1.
    for _ in 0..9 {
        handle_key(&mut ui, KeyEvent::from(KeyCode::Char('j')));
    }
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("> Realtime 1")));
    let plan = ui.confirm_menu().expect("plan");
    assert_eq!(plan.action, Control::IoPriority(1 << 13 | 1));
    assert_eq!(plan.pids, vec![sample().processes[0].pid]);
    assert!(ui.menu.is_none());
}

/// The CPU affinity picker (A) lists all-cores first, then one row
/// per core from the sample, and Enter builds the plan with the
/// chosen mask.
#[test]
fn the_affinity_picker_lists_the_sample_cores() {
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(1);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('A')));
    assert_eq!(ui.menu_kind, MenuKind::Affinity);
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("Set CPU affinity")),
        "the picker opens: {rows:?}"
    );
    // The sample's core count drives the list: all-cores plus one
    // row per core.
    let cores = sample().cpu.busy_percent.len();
    assert!(rows.iter().any(|row| row.contains("> All cores")));
    assert!(rows.iter().any(|row| row.contains("Core 0")));
    assert!(
        rows.iter()
            .any(|row| row.contains(&format!("Core {}", cores - 1)))
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.contains(&format!("Core {cores}")))
    );
    // Down once, then Enter: Core 0's mask.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('j')));
    let plan = ui.confirm_menu().expect("plan");
    assert_eq!(plan.action, Control::Affinity(1));
    assert!(ui.menu.is_none());
}

/// The pickers share the signal menu's rules: read-only mode
/// refuses, and a screen with no target keeps them closed.
#[test]
fn readonly_and_empty_targets_refuse_the_pickers() {
    let mut ui = ui_with(Some(sample()), None);
    ui.readonly = true;
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('I')));
    assert!(ui.menu.is_none());
    assert!(ui.notice.is_some());
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('A')));
    assert!(ui.menu.is_none());
    // No tags and no cursor: nothing to act on, the picker stays
    // closed with no notice.
    let mut empty = ui_with(Some(sample()), None);
    empty.cursor = None;
    handle_key(&mut empty, KeyEvent::from(KeyCode::Char('I')));
    assert!(empty.menu.is_none());
    assert!(empty.notice.is_none());
}

/// The pickers' selections wrap within their own row counts.
#[test]
fn the_pickers_wrap_within_their_own_counts() {
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(1);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('I')));
    // One up from the first row wraps to the last option.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('k')));
    assert_eq!(ui.menu, Some(control::io_priority_options().len() - 1));
    // One more down returns to the top.
    ui.menu_next();
    assert_eq!(ui.menu, Some(0));
    // With the picker still open, keys other than its own do nothing:
    // close it first, then the affinity list is one longer than the
    // core count.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Esc));
    assert!(ui.menu.is_none());
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('A')));
    assert_eq!(ui.menu_kind, MenuKind::Affinity);
    assert_eq!(ui.menu, Some(0));
    let cores = sample().cpu.busy_percent.len();
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('k')));
    assert_eq!(ui.menu, Some(cores));
}

/// Clicking the `I: ionice` and `A: affinity` hints replays the
/// picker keys, like every other hint.
#[test]
fn the_status_hints_replay_the_picker_keys() {
    let line = status_parts(&ui_with(Some(sample()), None)).join(" · ");
    assert!(line.contains("I: ionice"), "{line}");
    assert!(line.contains("A: affinity"), "{line}");
    let key = hint_key("I").expect("I hint");
    assert_eq!(key.code, KeyCode::Char('I'));
    let key = hint_key("A").expect("A hint");
    assert_eq!(key.code, KeyCode::Char('A'));
}
