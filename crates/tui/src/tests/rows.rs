// SPDX-License-Identifier: MIT OR Apache-2.0
//! Filters, search, the cursor, and the tree.

use super::*;

#[test]
fn the_name_filter_narrows_and_the_status_shows_it() {
    let mut ui = ui_with(Some(sample()), None);
    ui.toggle_filter();
    for c in "worker-01".chars() {
        ui.filter_push(c);
    }
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-01")));
    assert!(!rows.iter().any(|row| row.contains("worker-02")));
    assert!(
        rows.iter().any(|row| row.contains("filter:/worker-01")),
        "status shows the pattern: {:?}",
        rows.iter().find(|row| row.contains("tab: sort"))
    );

    // Erasing characters widens the match again.
    for _ in 0..6 {
        ui.filter_pop();
    }
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-02")));
    assert!(rows.iter().any(|row| row.contains("filter:/wor")));

    // Closing the prompt discards the pattern entirely.
    ui.close_filter();
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-01")));
    assert!(!rows.iter().any(|row| row.contains("filter:/")));
}

#[test]
fn the_user_filter_cycles_through_the_sample_users() {
    let mut sample = sample();
    sample.processes[0].user = "bob".to_string(); // worker-01 -> bob
    let mut ui = ui_with(Some(sample), None);

    // All users first.
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-01")));
    assert!(rows.iter().any(|row| row.contains("worker-02")));
    assert!(!rows.iter().any(|row| row.contains("user:")));

    // alice: bob's process is hidden.
    ui.cycle_user_filter();
    let rows = render(&ui, 80, 24);
    assert!(!rows.iter().any(|row| row.contains("worker-01")));
    assert!(rows.iter().any(|row| row.contains("worker-02")));
    assert!(rows.iter().any(|row| row.contains("user:alice")));

    // bob: only worker-01 remains.
    ui.cycle_user_filter();
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-01")));
    assert!(!rows.iter().any(|row| row.contains("worker-02")));
    assert!(rows.iter().any(|row| row.contains("user:bob")));

    // Past the last user wraps back to all.
    ui.cycle_user_filter();
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-01")));
    assert!(rows.iter().any(|row| row.contains("worker-02")));
}

#[test]
fn the_pid_filter_lists_only_the_requested_pids() {
    let mut ui = ui_with(Some(sample()), None);
    ui.pid_filter = [7u32, 12].into_iter().collect();

    // Only the requested rows survive, and the status line names them.
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-07")));
    assert!(rows.iter().any(|row| row.contains("worker-12")));
    assert!(!rows.iter().any(|row| row.contains("worker-01")));
    assert!(rows.iter().any(|row| row.contains("pids:2")));

    // An empty set lists everything again.
    ui.pid_filter.clear();
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-01")));
    assert!(!rows.iter().any(|row| row.contains("pids:")));
}

#[test]
fn the_pid_filter_applies_in_tree_mode() {
    let mut ui = ui_with(Some(sample_with_tree()), None);
    ui.tree = true;
    // Only pid 4 (a leaf under 2 under 1) survives; with its ancestors
    // filtered away it becomes a root row.
    ui.pid_filter = [4u32].into_iter().collect();

    let rows: Vec<_> = ui
        .ordered_rows()
        .iter()
        .map(|row| row.process.pid)
        .collect();
    assert_eq!(rows, vec![4]);

    // The subtree relationship still renders when the parent matches.
    ui.pid_filter = [2u32, 4].into_iter().collect();
    let rows: Vec<_> = ui
        .ordered_rows()
        .iter()
        .map(|row| (row.process.pid, row.depth))
        .collect();
    assert_eq!(rows, vec![(2, 0), (4, 1)]);
}

#[test]
fn j_and_k_move_the_cursor_over_visible_rows() {
    let mut ui = ui_with(Some(sample()), None);

    // No cursor until the first key press; then the first visible row
    // (cpu desc: worker-01 has the highest cpu).
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("worker-12")));
    ui.select_next();
    assert_eq!(ui.cursor, Some(1));

    // Down twice more lands on worker-03; up once walks back.
    ui.select_next();
    ui.select_next();
    assert_eq!(ui.cursor, Some(3));
    ui.select_prev();
    assert_eq!(ui.cursor, Some(2));

    // The top row stops the cursor; it never wraps.
    for _ in 0..12 {
        ui.select_prev();
    }
    assert_eq!(ui.cursor, Some(1));
}

#[test]
fn follow_reselects_the_pid_after_apply() {
    let mut ui = ui_with(Some(sample()), None);
    ui.select_next();
    ui.select_next(); // cursor on pid 2 (second row, cpu desc)
    ui.toggle_follow();
    assert_eq!(ui.follow, Some(2));

    // A fresh sample in which pid 2 sinks to the bottom of the cpu order
    // still leaves the cursor on it.
    let mut next = sample();
    for process in &mut next.processes {
        if process.pid == 2 {
            process.cpu_percent = 0.1;
        }
    }
    ui.apply(Ok(next));
    assert_eq!(ui.cursor, Some(2));
    assert_eq!(ui.follow, Some(2));

    // Moving the cursor while following re-pins follow to the new row
    // (one row up from the bottom of the new order is pid 12).
    ui.select_prev();
    assert_eq!(ui.follow, Some(12));
}

#[test]
fn follow_ends_when_the_process_vanishes() {
    let mut ui = ui_with(Some(sample()), None);
    ui.select_next();
    ui.toggle_follow();
    assert_eq!(ui.follow, Some(1));

    let mut next = sample();
    next.processes.retain(|p| p.pid != 1);
    ui.apply(Ok(next));
    assert_eq!(ui.follow, None);
    assert_eq!(ui.cursor, None);
}

#[test]
fn a_plain_cursor_keeps_its_pid_and_dies_with_it() {
    let mut ui = ui_with(Some(sample()), None);
    for _ in 0..5 {
        ui.select_next();
    }
    assert_eq!(ui.cursor, Some(5));

    // Same pid in a new sample keeps the cursor despite reordering.
    let mut next = sample();
    for process in &mut next.processes {
        if process.pid == 5 {
            process.cpu_percent = 0.0;
        }
    }
    ui.apply(Ok(next));
    assert_eq!(ui.cursor, Some(5));
    assert_eq!(ui.follow, None);

    // The pid vanishing clears the cursor but never starts follow.
    let mut gone = sample();
    gone.processes.retain(|p| p.pid != 5);
    ui.apply(Ok(gone));
    assert_eq!(ui.cursor, None);
    assert_eq!(ui.follow, None);
}

#[test]
fn the_cursor_scrolls_to_stay_visible() {
    let mut ui = ui_with(Some(sample()), None);
    // Walk deep into the table; the fold at 80x10 is 4 process rows.
    for _ in 0..8 {
        ui.select_next();
    }
    assert_eq!(ui.cursor, Some(8)); // worker-08
    let rows = render(&ui, 80, 11);
    assert!(rows.iter().any(|row| row.contains("worker-08")));
    assert!(
        !rows.iter().any(|row| row.contains("worker-01")),
        "the top of the list scrolled away"
    );
    assert!(rows.iter().any(|row| row.contains("worker-05")));
    assert!(
        rows.iter().any(|row| row.contains("PID")),
        "the table header stays visible"
    );
}

#[test]
fn tree_groups_children_under_their_parents() {
    let mut s = sample();
    for (pid, parent) in [(2u32, Some(1u32)), (3, Some(1)), (4, Some(2))] {
        s.processes[(pid - 1) as usize].parent = parent;
    }
    let ui = ui_with(Some(s), None);
    // Flat mode is unchanged by the parent links.
    let flat: Vec<u32> = ui.ordered_rows().iter().map(|r| r.process.pid).collect();
    assert_eq!(flat, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    let mut tree_ui = ui_with(Some(sample_with_tree()), None);
    tree_ui.toggle_tree();
    let rows = tree_ui.ordered_rows();
    let pids: Vec<u32> = rows.iter().map(|r| r.process.pid).collect();
    // worker-01 (cpu 100) roots the tree; its children 2 and 3 follow in
    // sort order, 4 nests under 2, then the other roots.
    assert_eq!(pids, vec![1, 2, 4, 3, 5, 6, 7, 8, 9, 10, 11, 12]);
    let depths: Vec<usize> = rows.iter().map(|r| r.depth).collect();
    assert_eq!(depths, vec![0, 1, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn a_fold_hides_the_subtree_and_reports_the_count() {
    let mut ui = ui_with(Some(sample_with_tree()), None);
    ui.toggle_tree();
    ui.cursor = Some(1);
    ui.toggle_collapse();
    assert_eq!(ui.collapsed, std::iter::once(1).collect());
    let rows = ui.ordered_rows();
    assert_eq!(rows.len(), 9, "three descendants fold away");
    assert_eq!(rows[0].process.pid, 1);
    assert_eq!(rows[0].hidden, 3);
    assert_eq!(rows[1].process.pid, 5);
    // Unfolding brings the whole subtree back.
    ui.toggle_collapse();
    assert!(ui.collapsed.is_empty());
    assert_eq!(ui.ordered_rows().len(), 12);
}

#[test]
fn folding_needs_a_cursor_with_children() {
    let mut ui = ui_with(Some(sample_with_tree()), None);
    ui.toggle_tree();
    // No cursor: nothing to fold.
    ui.toggle_collapse();
    assert!(ui.collapsed.is_empty());
    // worker-05 has no visible children: nothing to fold either.
    ui.cursor = Some(5);
    ui.toggle_collapse();
    assert!(ui.collapsed.is_empty());
}

#[test]
fn the_tree_render_indents_and_marks_folds() {
    let mut ui = ui_with(Some(sample_with_tree()), None);
    ui.toggle_tree();
    ui.cursor = Some(1);
    ui.toggle_collapse();
    let rows = render(&ui, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("worker-01 (+3)")),
        "the folded row reports its hidden descendants: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("worker-02")),
        "folded descendants stay hidden"
    );
    // Unfold and check the indent prefix on a grandchild.
    ui.toggle_collapse();
    let rows = render(&ui, 80, 24);
    assert!(rows.iter().any(|row| row.contains("└─ worker-04")));
    assert!(rows.iter().any(|row| row.contains("└─ worker-02")));
}

#[test]
fn f3_search_jumps_to_the_next_name_match() {
    let mut ui = ui_with(Some(sample()), None);
    ui.toggle_search();
    for c in "07".chars() {
        ui.search_push(c);
    }
    assert_eq!(ui.cursor, Some(7), "the first match of \"07\" is worker-07");
    // Closing keeps the cursor where the search left it.
    ui.close_search();
    assert_eq!(ui.cursor, Some(7));
    assert!(ui.search.is_none());
    // A wider pattern keeps the cursor while its row still matches.
    ui.toggle_search();
    for c in "wor".chars() {
        ui.search_push(c);
    }
    assert_eq!(ui.cursor, Some(7));
    // F3 again moves to the next match after the cursor.
    ui.search_next();
    assert_eq!(ui.cursor, Some(8), "the next worker after 7 is worker-08");
    // A pattern with no match leaves the cursor alone; backspacing back
    // to a matching pattern re-finds the current row.
    ui.search_push('z');
    assert_eq!(ui.cursor, Some(8));
    let status = status_line(&ui).to_string();
    assert!(status.contains("search:/worz"), "status: {status}");
    ui.search_pop();
    assert_eq!(ui.cursor, Some(8));
}

#[test]
fn the_search_repins_follow() {
    let mut ui = ui_with(Some(sample()), None);
    ui.toggle_search();
    for c in "02".chars() {
        ui.search_push(c);
    }
    assert_eq!(ui.cursor, Some(2));
    ui.toggle_follow();
    // Re-open with a fresh pattern: the jump drags follow along.
    ui.close_search();
    ui.toggle_search();
    for c in "05".chars() {
        ui.search_push(c);
    }
    assert_eq!(ui.cursor, Some(5));
    assert_eq!(ui.follow, Some(5), "follow re-pins to the searched pid");
}

#[test]
fn apply_keeps_the_last_good_sample_on_error() {
    let mut ui = Ui::new();
    ui.apply(Err(CollectError::Unavailable {
        origin: "test",
        what: "nothing",
    }));
    assert!(ui.sample.is_none());
    assert!(ui.error.is_some());
    ui.apply(Ok(sample()));
    assert!(ui.error.is_none());
    assert_eq!(ui.sample.as_ref().expect("sample").processes.len(), 12);
    // A later failure keeps the good sample and records the error.
    ui.apply(Err(CollectError::Unavailable {
        origin: "test",
        what: "nothing",
    }));
    assert!(ui.sample.is_some());
    assert!(ui.error.is_some());
}

/// Regression (audit F-12): a tag outlived its process, so a later
/// signal went to whatever process reused the pid.
#[test]
fn tags_and_folds_end_with_their_process() {
    let mut ui = ui_with(Some(sample_with_tree()), None);
    ui.tags.insert(5);
    ui.collapsed.insert(2);
    // Pid 5 exits: its tag goes.
    let mut gone = sample_with_tree();
    gone.processes.retain(|p| p.pid != 5);
    ui.apply(Ok(gone));
    assert!(ui.tags.is_empty());
    assert_eq!(ui.collapsed, std::iter::once(2).collect());
    // Pid 5 comes back as a new process: nothing is tagged.
    ui.apply(Ok(sample_with_tree()));
    assert!(ui.targets().is_empty());
    // A pid reused between two samples, with a new start time, loses
    // its tag, its fold and the cursor too.
    ui.tags.insert(2);
    ui.cursor = Some(2);
    let mut reused = sample_with_tree();
    reused.processes[1].start_time_secs = Some(1_800_000_000);
    ui.apply(Ok(reused));
    assert!(ui.tags.is_empty());
    assert!(ui.collapsed.is_empty());
    assert!(ui.targets().is_empty());
    // A process that stays keeps its tag.
    ui.tags.insert(3);
    let mut same = sample_with_tree();
    same.processes[1].start_time_secs = Some(1_800_000_000);
    ui.apply(Ok(same));
    assert_eq!(ui.targets(), vec![3]);
}

/// Regression (audit F-30): a server could report a parent chain deep
/// enough to overflow the tree walk's stack, a parent cycle hid its
/// members, and a core count large enough to stall the layout.
#[test]
fn hostile_trees_and_core_counts_are_bounded() {
    let mut s = sample();
    let template = s.processes[0].clone();
    s.processes = (1..=200_000u32)
        .map(|pid| Process {
            pid,
            parent: (pid > 1).then(|| pid - 1),
            ..template.clone()
        })
        .collect();
    // Two processes that are each other's parent.
    for (pid, parent) in [(300_001u32, 300_002u32), (300_002, 300_001)] {
        s.processes.push(Process {
            pid,
            parent: Some(parent),
            ..template.clone()
        });
    }
    let mut ui = ui_with(Some(s), None);
    ui.toggle_tree();
    let rows = ui.ordered_rows();
    assert_eq!(
        rows.len(),
        200_002,
        "every row shows once, cycle members too"
    );
    assert!(rows.iter().all(|row| row.depth <= MAX_TREE_DEPTH));
    ui.cursor = Some(1);
    ui.toggle_collapse();
    let rows = ui.ordered_rows();
    assert_eq!(rows[0].hidden, 199_999);
    assert_eq!(rows.len(), 3);

    let mut wide = sample();
    wide.cpu.busy_percent = vec![50.0; 1_000_000];
    let ui = ui_with(Some(wide), None);
    assert_eq!(cpu_rows(&ui), MAX_CORE_ROWS as u16);
    let lines = draw_lines(&ui, 200, 40);
    assert!(lines.iter().any(|line| line.contains("+999872")));
}
