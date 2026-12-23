// SPDX-License-Identifier: MIT OR Apache-2.0
//! The name filter, the user filter, and the incremental search.

use crate::ui::Ui;

impl Ui {
    /// Open or close the name-filter prompt. Closing discards the pattern;
    /// opening starts from an empty prompt and closes the search prompt —
    /// the two share the keyboard.
    pub fn toggle_filter(&mut self) {
        match self.filter {
            Some(_) => self.filter = None,
            None => {
                self.search = None;
                self.filter = Some(String::new());
            }
        }
    }

    /// Type one character into the open filter prompt.
    pub fn filter_push(&mut self, c: char) {
        if let Some(text) = &mut self.filter {
            text.push(c);
        }
    }

    /// Erase the last character from the open filter prompt.
    pub fn filter_pop(&mut self) {
        if let Some(text) = &mut self.filter {
            text.pop();
        }
    }

    /// Close the filter prompt without clearing the text (Enter).
    pub fn close_filter(&mut self) {
        self.filter = None;
    }

    /// Open or close the incremental-search prompt. Closing discards the
    /// pattern and keeps the cursor where the search left it; opening
    /// starts from an empty prompt and closes the filter prompt — the two
    /// share the keyboard.
    pub fn toggle_search(&mut self) {
        if self.search.is_some() {
            self.search = None;
        } else {
            self.filter = None;
            self.search = Some(String::new());
        }
    }

    /// Close the search prompt, keeping the cursor where it jumped.
    pub fn close_search(&mut self) {
        self.search = None;
    }

    /// Type one character into the open search prompt and re-run the
    /// search from the cursor.
    pub fn search_push(&mut self, c: char) {
        if let Some(text) = &mut self.search {
            text.push(c);
        }
        self.search_scan(0);
    }

    /// Erase the last character from the open search prompt and re-run the
    /// search from the cursor.
    pub fn search_pop(&mut self) {
        if let Some(text) = &mut self.search {
            text.pop();
        }
        self.search_scan(0);
    }

    /// Jump the cursor to the next match after it (F3 again while the
    /// prompt is open), wrapping around the table.
    pub fn search_next(&mut self) {
        self.search_scan(1);
    }

    /// Scan the visible rows for the first one whose name contains the
    /// open search pattern, case-insensitively, starting `skip` rows after
    /// the cursor and wrapping around. Moves the cursor (and re-pins
    /// follow) there; with no match — or an empty prompt — the cursor
    /// stays put. `skip` 0 re-checks the cursor's own row first, so
    /// editing the pattern keeps the cursor while it still matches.
    fn search_scan(&mut self, skip: isize) {
        let Some(pattern) = self.search.as_deref() else {
            return;
        };
        let pattern = pattern.to_lowercase();
        if pattern.is_empty() {
            return;
        }
        let rows = self.ordered_rows();
        if rows.is_empty() {
            return;
        }
        let len = rows.len() as isize;
        let start = rows
            .iter()
            .position(|r| Some(r.process.pid) == self.cursor)
            .map_or(0, |i| i as isize);
        for step in 0..len {
            let index = (start + skip + step).rem_euclid(len) as usize;
            if rows[index].process.name.to_lowercase().contains(&pattern) {
                self.cursor = Some(rows[index].process.pid);
                if self.follow.is_some() {
                    self.follow = self.cursor;
                }
                return;
            }
        }
    }

    /// Cycle the user filter through the users present in the current
    /// sample: all users, then each user in sorted order, then back to all.
    ///
    /// When the filtered user's processes disappear from a later sample the
    /// filter wraps back to "all users" on the next press.
    pub fn cycle_user_filter(&mut self) {
        let users: Vec<&str> = self
            .sample
            .as_ref()
            .map(|s| {
                let mut users: Vec<&str> = s.processes.iter().map(|p| p.user.as_str()).collect();
                users.sort_unstable();
                users.dedup();
                users
            })
            .unwrap_or_default();
        self.user_filter = match (&self.user_filter, users.as_slice()) {
            (None, [first, ..]) => Some((*first).to_string()),
            (Some(current), rest) => {
                // The next user after `current` in sorted order, wrapping to
                // "all users" past the last (or when `current` vanished).
                rest.iter()
                    .skip_while(|u| **u != current.as_str())
                    .nth(1)
                    .map(|u| (*u).to_string())
            }
            (None, []) => None,
        };
    }
}
