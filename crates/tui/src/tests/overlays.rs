// SPDX-License-Identifier: MIT OR Apache-2.0
//! Help, and the overlays about one process.

use super::*;

/// F1 opens the help overlay, it renders its keys, and every key
/// closes it without the key also acting underneath.
#[test]
fn f1_opens_help_and_any_key_closes_it() {
    let mut ui = ui_with(Some(sample()), None);
    handle_key(&mut ui, KeyEvent::from(KeyCode::F(1)));
    assert!(ui.help);
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("Keys (any key closes)")));
    assert!(rows.iter().any(|row| row.contains("renice -1 / +1")));
    // Any key closes it and does nothing else: not quit, not a tag.
    assert!(!handle_key(&mut ui, KeyEvent::from(KeyCode::Char('x'))));
    assert!(!ui.help);
    // Esc with help open closes it instead of quitting.
    handle_key(&mut ui, KeyEvent::from(KeyCode::F(1)));
    assert!(!handle_key(&mut ui, KeyEvent::from(KeyCode::Esc)));
    assert!(!ui.help);
    assert!(ui.tags.is_empty(), "Space/U must not act under the overlay");
    // It opens over the setup screen too, and F1 toggles it closed.
    ui.screen = Screen::Setup;
    handle_key(&mut ui, KeyEvent::from(KeyCode::F(1)));
    assert!(ui.help);
    handle_key(&mut ui, KeyEvent::from(KeyCode::F(1)));
    assert!(!ui.help);
}

/// A sample pid the OS has nothing for, so a detail read is an error
/// on every platform: no such process (or the same refusal through
/// permissions), never a panic and never a silent empty overlay.
const NO_SUCH_PID: u32 = 399_999_999;

/// The environment overlay renders a scrollable window with a title
/// and a "lines x–y of n" hint, and j/k walk it.
#[test]
fn the_environment_overlay_renders_and_scrolls() {
    let mut ui = ui_with(Some(sample()), None);
    ui.detail = Some(Detail {
        kind: DetailKind::Environment,
        pid: 100,
        name: "worker-01".into(),
        lines: (0..40).map(|i| format!("KEY-{i}=value-{i}")).collect(),
        top: 0,
    });
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("environment of worker-01 (pid 100)")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("KEY-0=value-0")));
    assert!(rows.iter().any(|row| row.contains("… lines 1–16 of 40")));
    // One down: the window moves, one up at the top stays.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('j')));
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("KEY-1=value-1")));
    assert!(rows.iter().any(|row| row.contains("… lines 2–17 of 40")));
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('k')));
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('k')));
    assert_eq!(ui.detail.as_ref().expect("detail").top, 0);
    // Esc closes; q while the overlay is open closes it instead of
    // quitting.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('j')));
    assert!(!handle_key(&mut ui, KeyEvent::from(KeyCode::Char('q'))));
    assert!(ui.detail.is_none());
}

/// The open-files overlay lists fd rows, and an empty read renders
/// `(none)` rather than nothing.
#[test]
fn the_open_files_overlay_lists_fds() {
    let mut ui = ui_with(Some(sample()), None);
    ui.detail = Some(Detail {
        kind: DetailKind::OpenFiles,
        pid: 100,
        name: "worker-01".into(),
        lines: vec!["fd 0 -> /dev/null".into(), "fd 3 -> /tmp/a.log".into()],
        top: 0,
    });
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("open files of worker-01 (pid 100)")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("fd 0 -> /dev/null")));
    assert!(rows.iter().any(|row| row.contains("fd 3 -> /tmp/a.log")));
    // An empty list says so instead of showing an empty box.
    ui.detail.as_mut().expect("detail").lines.clear();
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("(none)")));
}

/// `e` and `l` read the cursor's process live: a pid nothing owns
/// reports the OS error in the status line and keeps the overlay
/// closed, in normal and in read-only mode (a detail read is passive,
/// so read-only mode allows it — the refusal here is the OS's, not
/// ztop's).
#[test]
fn e_and_l_report_a_failed_read_and_stay_closed() {
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(NO_SUCH_PID);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('e')));
    assert!(ui.detail.is_none());
    let notice = ui.notice.clone().expect("environ error");
    assert!(notice.contains("environ"), "{notice}");
    ui.notice = None;
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('l')));
    let notice = ui.notice.clone().expect("open files error");
    assert!(notice.contains("open files"), "{notice}");
    // Read-only mode does not add its own refusal on top.
    let mut ui = ui_with(Some(sample()), None);
    ui.readonly = true;
    ui.cursor = Some(NO_SUCH_PID);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('e')));
    let notice = ui.notice.clone().expect("environ error");
    assert!(notice.contains("environ"), "{notice}");
}

/// The `e: env` and `l: files` hints replay the detail keys, and the
/// F1 help lists them.
#[test]
fn the_status_hints_replay_the_detail_keys() {
    let line = status_parts(&ui_with(Some(sample()), None)).join(" · ");
    assert!(line.contains("e: env"), "{line}");
    assert!(line.contains("l: files"), "{line}");
    let key = hint_key("e").expect("e hint");
    assert_eq!(key.code, KeyCode::Char('e'));
    let key = hint_key("l").expect("l hint");
    assert_eq!(key.code, KeyCode::Char('l'));
    let help = help_lines()
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(help.contains("environment, open files"), "{help}");
}

/// The trace overlay renders its lines, scrolls back with k, and
/// following resumes at the tail. Built directly — no tracer needed.
#[test]
fn the_trace_overlay_renders_and_scrolls() {
    let mut ui = ui_with(Some(sample()), None);
    ui.trace = Some(TraceUi {
        pid: 101,
        name: "worker-01".to_string(),
        lines: (0..40).map(|i| format!("read = {i:#x}")).collect(),
        back: 0,
        handle: None,
    });
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter()
            .any(|row| row.contains("trace of worker-01 (pid 101)"))
    );
    // Tail view: the newest lines are the last table rows.
    assert!(rows.iter().any(|row| row.contains("read = 0x27")));
    // k scrolls away from the tail; the window shows older lines
    // (16 visible rows: 24–39 of 40).
    ui.trace_scroll(true);
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("lines 24–39 of 40")));
    // j back to the tail resumes following.
    ui.trace_scroll(false);
    ui.trace_scroll(false);
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("read = 0x27")));
    // Esc closes.
    handle_key(&mut ui, KeyEvent::from(KeyCode::Esc));
    assert!(ui.trace.is_none());
}

/// An empty trace overlay says so.
#[test]
fn the_trace_overlay_starts_empty() {
    let mut ui = ui_with(Some(sample()), None);
    ui.trace = Some(TraceUi {
        pid: 42,
        name: "quiet".to_string(),
        lines: Vec::new(),
        back: 0,
        handle: None,
    });
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("(no syscalls yet)")));
}

/// Pressing `s` on a pid the OS refuses (a gone pid on Linux; on
/// macOS every pid) reports the OS's error in the status line and
/// leaves the overlay closed.
#[test]
fn s_reports_a_failed_start_and_stays_closed() {
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(NO_SUCH_PID);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('s')));
    assert!(ui.trace.is_none());
    let notice = ui.notice.clone().expect("trace error notice");
    assert!(
        notice.contains("ptrace") || notice.contains("not available"),
        "{notice}"
    );
}

/// With a live tracer (CI Linux: the test's own sleep child), `s`
/// opens the overlay, lines arrive, and Esc stops the tracer and
/// lets the process run again (decision 0060: Esc used to leave it
/// frozen in a tracing stop until ztop quit).
#[cfg(target_os = "linux")]
#[test]
fn s_traces_a_child_and_esc_stops() {
    // Short sleeps in a loop: the shell completes a `wait4` per
    // round, well within the deadline (a single long sleep never
    // completes, and the nanosleep runs in the untraced child).
    let child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("while :; do sleep 0.05; done")
        .spawn()
        .expect("spawn the traced child");
    let finish = |mut child: std::process::Child| {
        child.kill().expect("kill the traced child");
        let _ = child.wait();
    };
    let pid = child.id();
    let mut ui = ui_with(Some(sample()), None);
    ui.cursor = Some(pid);
    handle_key(&mut ui, KeyEvent::from(KeyCode::Char('s')));
    if ui.trace.is_none() {
        // A sandbox may refuse the attach outright (decision 0040):
        // the feature is verified on hosts where the attach works.
        eprintln!(
            "skipping: the environment refuses the attach: {:?}",
            ui.notice
        );
        finish(child);
        return;
    }
    // Poll with a deadline instead of
    // sleeping a fixed slice — CI machines vary in speed.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        ui.poll_trace();
        let has_line = ui
            .trace
            .as_ref()
            .expect("trace")
            .lines
            .iter()
            .any(|line| line.contains("wait4"));
        if has_line {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let lines = ui.trace.as_ref().expect("trace").lines.clone();
    handle_key(&mut ui, KeyEvent::from(KeyCode::Esc));
    let closed = ui.trace.is_none();
    // After Esc the child must not stay parked in a tracing stop.
    let state = || {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                let rest = stat.rsplit_once(')')?.1.to_string();
                rest.trim_start().chars().next()
            })
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let mut seen = state();
    while std::time::Instant::now() < deadline && matches!(seen, Some('t' | 'T')) {
        std::thread::sleep(std::time::Duration::from_millis(20));
        seen = state();
    }
    finish(child);
    assert!(
        lines.iter().any(|line| line.contains("wait4")),
        "expected a wait4 line, got {lines:?}"
    );
    assert!(closed);
    assert!(
        !matches!(seen, Some('t' | 'T')),
        "the process stayed stopped after Esc: {seen:?}"
    );
}

/// The status hints and help carry the trace key.
#[test]
fn the_status_hints_replay_the_trace_key() {
    let line = status_parts(&ui_with(Some(sample()), None)).join(" · ");
    assert!(line.contains("s: trace"), "{line}");
    let key = hint_key("s").expect("s hint");
    assert_eq!(key.code, KeyCode::Char('s'));
    let help = help_lines()
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(help.contains("syscall trace"), "{help}");
}

/// Regression (audit F-02): in a remote view the environment, open
/// files and trace keys read the process with the same pid on this
/// machine, under the remote process's name.
#[test]
fn a_remote_view_reads_nothing_from_this_machine() {
    let mut ui = ui_with(Some(sample()), None);
    ui.remote = true;
    ui.cursor = Some(std::process::id());
    ui.open_detail(DetailKind::Environment);
    assert!(ui.detail.is_none());
    assert_eq!(ui.notice.as_deref(), Some(REMOTE_DETAIL_NOTICE));
    ui.notice = None;
    ui.open_detail(DetailKind::OpenFiles);
    assert!(ui.detail.is_none());
    ui.open_trace();
    assert!(ui.trace.is_none());
    assert_eq!(ui.notice.as_deref(), Some(REMOTE_DETAIL_NOTICE));
}
