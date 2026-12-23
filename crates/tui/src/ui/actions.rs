// SPDX-License-Identifier: MIT OR Apache-2.0
//! Acting on processes: tags, the signal menu, and the priority and
//! affinity pickers. A method here only plans; the run loop carries the
//! plan out.

use ztop_core::control::{self, Control, Plan};

use crate::run::{NO_SIGNAL_CATALOG_NOTICE, READ_ONLY_NOTICE};
use crate::ui::rows::descends_from;
use crate::ui::{MenuKind, Ui};

impl Ui {
    /// Tag or untag the cursor's process (Space).
    pub fn toggle_tag(&mut self) {
        if let Some(pid) = self.cursor {
            if self.tags.contains(&pid) {
                self.tags.remove(&pid);
            } else {
                self.tags.insert(pid);
            }
        }
    }

    /// Tag every visible descendant of the cursor's process (`c`).
    pub fn tag_children(&mut self) {
        let Some(selected) = self.cursor else {
            return;
        };
        let Some(sample) = &self.sample else {
            return;
        };
        let parents = self.parents();
        let mut children = Vec::new();
        for process in &sample.processes {
            if process.pid != selected
                && self.visible(process)
                && descends_from(process, selected, &parents)
            {
                children.push(process.pid);
            }
        }
        self.tags.extend(children);
    }

    /// Clear every tag (`U`).
    pub fn untag_all(&mut self) {
        self.tags.clear();
    }

    /// Every pid a control action applies to: the tagged set when any
    /// process is tagged, otherwise the cursor's process.
    pub(crate) fn targets(&self) -> Vec<u32> {
        if !self.tags.is_empty() {
            self.tags.iter().copied().collect()
        } else {
            self.cursor.iter().copied().collect()
        }
    }

    /// Open the signal menu (F9) over the tag set, or the cursor's process
    /// when nothing is tagged. Any open prompt closes first; without a
    /// target the menu stays closed.
    pub fn open_menu(&mut self) {
        self.open_picker(MenuKind::Signals);
    }

    /// Open one of the pickers (the signal menu, the I/O priority picker,
    /// or the CPU affinity picker) over the tagged rows or the cursor.
    ///
    /// Read-only mode refuses; a screen with no target leaves the menu
    /// closed.
    pub fn open_picker(&mut self, kind: MenuKind) {
        self.filter = None;
        self.search = None;
        if self.readonly {
            self.notice = Some(READ_ONLY_NOTICE.to_string());
            return;
        }
        if kind == MenuKind::Signals && self.signals.is_empty() {
            self.notice = Some(NO_SIGNAL_CATALOG_NOTICE.to_string());
            return;
        }
        if !self.targets().is_empty() {
            self.menu_kind = kind;
            self.menu = Some(0);
        }
    }

    /// Close the signal menu without acting (Esc).
    pub fn close_menu(&mut self) {
        self.menu = None;
    }

    /// The picker's row count: the signals, the I/O priority classes and
    /// levels, or one row per core plus all-cores. Zero when the affinity
    /// picker has no sample to count cores from.
    pub(crate) fn menu_len(&self) -> usize {
        match self.menu_kind {
            MenuKind::Signals => self.signals.len(),
            MenuKind::IoPriority => control::io_priority_options().len(),
            MenuKind::Affinity => self.sample.as_ref().map_or(0, |s| {
                control::affinity_options(s.cpu.busy_percent.len()).len()
            }),
        }
    }

    /// Move the menu selection down, wrapping at the end.
    pub fn menu_next(&mut self) {
        if let Some(selected) = self.menu {
            let count = self.menu_len();
            if count > 0 {
                self.menu = Some((selected + 1) % count);
            }
        }
    }

    /// Move the menu selection up, wrapping at the top.
    pub fn menu_prev(&mut self) {
        if let Some(selected) = self.menu {
            let count = self.menu_len();
            if count > 0 {
                self.menu = Some((selected + count - 1) % count);
            }
        }
    }

    /// Turn the menu's selection into a plan over the targets and close
    /// the menu; `None` when the menu is closed, the targets vanished
    /// while it was open, or the affinity picker has no sample to list
    /// cores from.
    pub fn confirm_menu(&mut self) -> Option<Plan> {
        let selected = self.menu.take()?;
        let action = match self.menu_kind {
            MenuKind::Signals => Control::Signal(self.signals.get(selected)?.1),
            MenuKind::IoPriority => Control::IoPriority(control::io_priority_options()[selected].1),
            MenuKind::Affinity => {
                let cores = self.sample.as_ref().map_or(0, |s| s.cpu.busy_percent.len());
                let options = control::affinity_options(cores);
                if selected >= options.len() {
                    return None;
                }
                Control::Affinity(options[selected].1)
            }
        };
        let pids = self.targets();
        (!pids.is_empty()).then_some(Plan { pids, action })
    }

    /// A plan to shift every target's nice value by `delta` (F7 raises
    /// priority, F8 lowers it); `None` when there is no target.
    pub fn renice_plan(&self, delta: i32) -> Option<Plan> {
        let pids = self.targets();
        (!pids.is_empty()).then_some(Plan {
            pids,
            action: Control::Renice(delta),
        })
    }
}
