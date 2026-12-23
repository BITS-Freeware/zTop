// SPDX-License-Identifier: MIT OR Apache-2.0
//! The overlays about one process: environment, open files, and the
//! syscall trace.

use crate::run::REMOTE_DETAIL_NOTICE;
use crate::ui::{Detail, DetailKind, TraceUi, Ui};

impl Ui {
    /// Open the detail overlay (environment or open files) for the first
    /// tagged row, else the cursor's row, reading live from the OS now.
    ///
    /// A failed read keeps the overlay closed and reports the OS error in
    /// the status line; a read is passive, so read-only mode allows it.
    pub fn open_detail(&mut self, kind: DetailKind) {
        if self.remote {
            self.notice = Some(REMOTE_DETAIL_NOTICE.to_string());
            return;
        }
        let Some(pid) = self.targets().into_iter().next() else {
            return;
        };
        let name = self
            .sample
            .as_ref()
            .and_then(|s| s.processes.iter().find(|p| p.pid == pid))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("pid {pid}"));
        let read = match kind {
            DetailKind::Environment => ztop_core::detail::environment(pid),
            DetailKind::OpenFiles => ztop_core::detail::open_files(pid),
        };
        match read {
            Ok(lines) => {
                self.detail = Some(Detail {
                    kind,
                    pid,
                    name,
                    lines,
                    top: 0,
                });
            }
            Err(error) => self.notice = Some(error),
        }
    }

    /// Close the detail overlay (Esc or q).
    pub fn close_detail(&mut self) {
        self.detail = None;
    }

    /// Scroll the detail overlay one line down (j) or up (k), stopping at
    /// the list's ends.
    pub fn detail_scroll(&mut self, down: bool) {
        if let Some(detail) = &mut self.detail {
            let last = detail.lines.len().saturating_sub(1);
            if down {
                detail.top = (detail.top + 1).min(last);
            } else {
                detail.top = detail.top.saturating_sub(1);
            }
        }
    }

    /// Start tracing the first tagged row (else the cursor's row): the
    /// tracer attaches with ptrace on its own thread and records one
    /// line per completed syscall. Failures (another user's process,
    /// a gone pid, a platform without tracing) report on the status
    /// line and leave the overlay closed. Observation only, so
    /// read-only mode allows it.
    pub fn open_trace(&mut self) {
        if self.remote {
            self.notice = Some(REMOTE_DETAIL_NOTICE.to_string());
            return;
        }
        let Some(pid) = self.targets().into_iter().next() else {
            return;
        };
        let name = self
            .sample
            .as_ref()
            .and_then(|s| s.processes.iter().find(|p| p.pid == pid))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("pid {pid}"));
        match ztop_core::trace::start(pid) {
            Ok(handle) => {
                self.trace = Some(TraceUi {
                    pid,
                    name,
                    lines: Vec::new(),
                    back: 0,
                    handle: Some(handle),
                });
            }
            Err(error) => self.notice = Some(error),
        }
    }

    /// Close the trace overlay (Esc or q): dropping the tracer stops
    /// its thread and detaches from the process.
    pub fn close_trace(&mut self) {
        self.trace = None;
    }

    /// Take the tracer's new lines into the overlay. While the view is
    /// scrolled back, new lines do not move the window (they land
    /// below it); the ring cap drops old lines and shifts the window
    /// with them.
    pub fn poll_trace(&mut self) {
        const MAX_LINES: usize = 10_000;
        let Some(trace) = &mut self.trace else {
            return;
        };
        let Some(handle) = &trace.handle else {
            return;
        };
        let drained = handle.drain();
        let added = drained.len();
        if added == 0 {
            return;
        }
        if trace.back > 0 {
            trace.back += added;
        }
        trace.lines.extend(drained);
        if trace.lines.len() > MAX_LINES {
            let dropped = trace.lines.len() - MAX_LINES;
            trace.lines.drain(..dropped);
            trace.back = trace.back.saturating_sub(dropped);
        }
    }

    /// Scroll the trace overlay one line toward the tail (j) or away
    /// from it (k). Scrolling back to the newest line resumes tail
    /// following.
    pub fn trace_scroll(&mut self, up: bool) {
        if let Some(trace) = &mut self.trace {
            if up {
                let last = trace.lines.len().saturating_sub(1);
                trace.back = (trace.back + 1).min(last);
            } else {
                trace.back = trace.back.saturating_sub(1);
            }
        }
    }
}
