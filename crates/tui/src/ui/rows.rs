// SPDX-License-Identifier: MIT OR Apache-2.0
//! The process rows: which are visible, in what order, how the tree
//! nests them, and where the cursor is.

use ztop_core::model::Process;

use crate::ui::{SortKey, TreeRow, Ui};

impl Ui {
    /// Does a process pass the current name and user filters?
    ///
    /// The name match is a case-insensitive substring; an empty prompt
    /// matches everything.
    pub fn visible(&self, process: &Process) -> bool {
        if process.is_thread && !self.show_user_threads {
            return false;
        }
        if process.kernel_thread && !self.show_kernel_threads {
            return false;
        }
        if !self.pid_filter.is_empty() && !self.pid_filter.contains(&process.pid) {
            return false;
        }
        if let Some(user) = &self.user_filter
            && &process.user != user
        {
            return false;
        }
        if let Some(pattern) = &self.filter {
            let pattern = pattern.to_lowercase();
            if !pattern.is_empty() && !process.name.to_lowercase().contains(&pattern) {
                return false;
            }
        }
        true
    }

    /// The processes the table shows, filtered and in display order. The
    /// cursor, the draw path and the tests all use this one ordering.
    pub fn ordered_visible(&self) -> Vec<&Process> {
        let mut procs: Vec<&Process> = self
            .sample
            .as_ref()
            .map(|s| s.processes.iter().filter(|p| self.visible(p)).collect())
            .unwrap_or_default();
        procs.sort_by(|a, b| self.compare(a, b));
        procs
    }

    /// The ordering rule for the flat list and for tree siblings.
    fn compare(&self, a: &Process, b: &Process) -> std::cmp::Ordering {
        let ord = match self.sort {
            SortKey::Pid => a.pid.cmp(&b.pid),
            SortKey::User => a.user.cmp(&b.user),
            SortKey::Cpu => a.cpu_percent.total_cmp(&b.cpu_percent),
            SortKey::Mem => a.mem_percent.total_cmp(&b.mem_percent),
            SortKey::Resident => a.resident_bytes.cmp(&b.resident_bytes),
            SortKey::Virtual => a.virtual_bytes.cmp(&b.virtual_bytes),
            SortKey::Shared => a.shared_bytes.cmp(&b.shared_bytes),
            SortKey::Priority => a.priority.cmp(&b.priority),
            SortKey::Nice => a.nice.cmp(&b.nice),
            SortKey::TotalTime => a.total_time_ns.cmp(&b.total_time_ns),
            SortKey::Start => a.start_time_secs.cmp(&b.start_time_secs),
            SortKey::Processor => a.processor.cmp(&b.processor),
            SortKey::Parent => a.parent.cmp(&b.parent),
            SortKey::Name => a.name.cmp(&b.name),
            // The command falls back to the short name, the same text the
            // NAME column shows when no command line was recorded.
            SortKey::Command => a
                .command
                .as_deref()
                .unwrap_or(&a.name)
                .cmp(b.command.as_deref().unwrap_or(&b.name)),
        };
        if self.descending { ord.reverse() } else { ord }
    }

    /// Select the process on visible row `index` (0 = the first visible
    /// row); a click past the last row leaves the cursor where it is.
    pub fn select_visible_row(&mut self, index: usize) {
        let pid = self.ordered_rows().get(index).map(|row| row.process.pid);
        if let Some(pid) = pid {
            self.cursor = Some(pid);
        }
    }

    /// Switch between the flat list and the tree view.
    pub fn toggle_tree(&mut self) {
        self.tree = !self.tree;
    }

    /// Fold or unfold the subtree of the cursor's process. A row without
    /// children has nothing to fold; the cursor then stays where it is.
    pub fn toggle_collapse(&mut self) {
        let Some(selected) = self.cursor else {
            return;
        };
        if self.has_visible_descendants(selected) {
            if self.collapsed.contains(&selected) {
                self.collapsed.remove(&selected);
            } else {
                self.collapsed.insert(selected);
            }
        }
    }

    /// Does any visible process descend from this pid?
    fn has_visible_descendants(&self, pid: u32) -> bool {
        let parents = self.parents();
        self.sample.as_ref().is_some_and(|sample| {
            sample
                .processes
                .iter()
                .any(|p| self.visible(p) && descends_from(p, pid, &parents))
        })
    }

    /// Each process's parent in the current sample, by pid: built once
    /// per question, so walking up the tree costs a lookup per step
    /// instead of a scan of every process.
    pub(crate) fn parents(&self) -> std::collections::HashMap<u32, Option<u32>> {
        self.sample
            .as_ref()
            .map(|sample| sample.processes.iter().map(|p| (p.pid, p.parent)).collect())
            .unwrap_or_default()
    }

    /// The rows the table shows, filtered and in display order: a flat
    /// list when tree view is off, otherwise processes grouped under their
    /// parents with siblings in sort order. A matched child of an
    /// unmatched parent becomes a root; a folded row hides its subtree and
    /// reports how many visible descendants it hides.
    pub fn ordered_rows(&self) -> Vec<TreeRow<'_>> {
        let procs = self.ordered_visible();
        if !self.tree {
            return procs
                .into_iter()
                .map(|process| TreeRow {
                    process,
                    depth: 0,
                    hidden: 0,
                })
                .collect();
        }
        // One pass to index the rows and one to group them: looking up
        // each parent by a scan made this quadratic (audit F-30).
        let shown: std::collections::HashSet<u32> = procs.iter().map(|p| p.pid).collect();
        let mut children: std::collections::HashMap<u32, Vec<&Process>> = Default::default();
        let mut roots: Vec<&Process> = Vec::new();
        for p in &procs {
            match p.parent.filter(|pid| *pid != p.pid && shown.contains(pid)) {
                Some(parent) => children.entry(parent).or_default().push(p),
                None => roots.push(p),
            }
        }
        // An explicit stack instead of recursion: a server can report a
        // parent chain as deep as it likes, and recursion that deep ran
        // out of stack. Each pid is placed once, so a parent cycle
        // ends; its members, which no root reaches, become roots.
        fn walk<'a>(
            start: &[&'a Process],
            children: &std::collections::HashMap<u32, Vec<&'a Process>>,
            collapsed: &std::collections::BTreeSet<u32>,
            placed: &mut std::collections::HashSet<u32>,
            rows: &mut Vec<TreeRow<'a>>,
        ) {
            let mut stack: Vec<(&'a Process, usize)> =
                start.iter().rev().map(|p| (*p, 0)).collect();
            while let Some((p, depth)) = stack.pop() {
                if !placed.insert(p.pid) {
                    continue;
                }
                let folded = collapsed.contains(&p.pid);
                rows.push(TreeRow {
                    process: p,
                    depth: depth.min(MAX_TREE_DEPTH),
                    hidden: if folded {
                        hide_below(p.pid, children, placed)
                    } else {
                        0
                    },
                });
                if !folded && let Some(kids) = children.get(&p.pid) {
                    stack.extend(kids.iter().rev().map(|k| (*k, depth + 1)));
                }
            }
        }
        let mut rows = Vec::with_capacity(procs.len());
        let mut placed = std::collections::HashSet::new();
        walk(&roots, &children, &self.collapsed, &mut placed, &mut rows);
        let left: Vec<&Process> = procs
            .iter()
            .copied()
            .filter(|p| !placed.contains(&p.pid))
            .collect();
        walk(&left, &children, &self.collapsed, &mut placed, &mut rows);
        rows
    }

    /// Move the cursor down one visible row (or onto the first row).
    pub fn select_next(&mut self) {
        let rows = self.ordered_rows();
        if rows.is_empty() {
            return;
        }
        let index = rows
            .iter()
            .position(|r| Some(r.process.pid) == self.cursor)
            .map_or(0, |i| (i + 1).min(rows.len() - 1));
        self.cursor = Some(rows[index].process.pid);
        if self.follow.is_some() {
            self.follow = self.cursor;
        }
    }

    /// Move the cursor up one visible row (or onto the first row).
    pub fn select_prev(&mut self) {
        let rows = self.ordered_rows();
        if rows.is_empty() {
            return;
        }
        let index = rows
            .iter()
            .position(|r| Some(r.process.pid) == self.cursor)
            .map_or(0, |i| i.saturating_sub(1));
        self.cursor = Some(rows[index].process.pid);
        if self.follow.is_some() {
            self.follow = self.cursor;
        }
    }

    /// Turn follow on for the cursor's process, or off when it is already
    /// following. Without a cursor there is nothing to follow.
    pub fn toggle_follow(&mut self) {
        if self.follow.is_some() {
            self.follow = None;
        } else {
            self.follow = self.cursor;
        }
    }
}

/// The deepest indent the tree view draws; deeper rows line up at this
/// depth instead of pushing their names off the screen.
pub(crate) const MAX_TREE_DEPTH: usize = 32;

/// Does `process` descend from `ancestor`, by the `parents` map? A
/// parent cycle ends the walk.
pub(crate) fn descends_from(
    process: &Process,
    ancestor: u32,
    parents: &std::collections::HashMap<u32, Option<u32>>,
) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut parent = process.parent;
    while let Some(pid) = parent {
        if pid == ancestor {
            return true;
        }
        if !seen.insert(pid) {
            return false;
        }
        parent = parents.get(&pid).copied().flatten();
    }
    false
}

/// Mark every row below a folded `pid` as placed, so none of them shows,
/// and return how many there were. No recursion, and a cycle ends it.
fn hide_below(
    pid: u32,
    children: &std::collections::HashMap<u32, Vec<&Process>>,
    placed: &mut std::collections::HashSet<u32>,
) -> usize {
    let mut stack = vec![pid];
    let mut count = 0;
    while let Some(next) = stack.pop() {
        for kid in children.get(&next).map(Vec::as_slice).unwrap_or_default() {
            if placed.insert(kid.pid) {
                count += 1;
                stack.push(kid.pid);
            }
        }
    }
    count
}
