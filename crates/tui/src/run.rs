// SPDX-License-Identifier: MIT OR Apache-2.0
//! The run loop: owns the terminal and the collector, samples on time,
//! and redraws.

use std::io::{self, Stdout};
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

use ztop_core::collector::{CollectError, Collector};
use ztop_core::control::{self, Control, Plan};
use ztop_core::model::Sample;

use crate::config::Config;
use crate::draw::draw;
use crate::input::{handle_key_with, handle_mouse};
use crate::ui::{SortKey, Ui};

/// A stand-in collector for platforms whose live sampler has not landed yet.
///
/// Always reports [`CollectError::Unavailable`]; the TUI shows the message in
/// the header while the process table stays empty.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableCollector;

impl Collector for UnavailableCollector {
    fn sample(&mut self) -> Result<Sample, CollectError> {
        Err(CollectError::Unavailable {
            origin: "ztop",
            what: "live sampling on this platform",
        })
    }

    fn execute_plan(&mut self, plan: &Plan) -> Vec<(u32, Result<(), String>)> {
        plan.pids
            .iter()
            .map(|pid| (*pid, Err("not available on this platform".to_string())))
            .collect()
    }
}

/// Terminal handle over the crossterm backend.
type Tui = Terminal<CrosstermBackend<Stdout>>;

/// Run the TUI until the user quits, sampling from `collector`.
///
/// `pids` is the `ztop -p` list: when it is not empty, the table lists only
/// those processes.
///
/// `flags` carries the rest of the command line: read-only mode, the
/// starting user filter and sort key, and the refresh delay.
///
/// Returns when the user presses `q`, `Esc` or `Ctrl-C`; terminal state is
/// restored even when drawing or sampling fails.
pub fn run(
    collector: &mut dyn Collector,
    pids: &[u32],
    config: Config,
    flags: RunFlags,
) -> io::Result<()> {
    restore_on_panic();
    enable_raw_mode()?;
    let result = run_inner(collector, pids, config, flags);
    restore()?;
    result
}

/// The `ztop` command-line flags that shape the run: read-only mode, the
/// starting user filter and sort key, and the refresh delay. Display
/// preferences like the theme stay in `Config`, which the setup screen
/// saves; these flags are per-run.
#[derive(Debug, Clone)]
pub struct RunFlags {
    /// Refuse every action that changes the system.
    pub readonly: bool,
    /// Show only this user's processes at startup (`-u`).
    pub user: Option<String>,
    /// Sort by this key at startup (`-s`).
    pub sort: Option<SortKey>,
    /// Seconds between samples (`-d`), at least [`MIN_DELAY`].
    pub delay: Duration,
    /// The signal menu's catalog when the target isn't this machine:
    /// the remote agent's own numbering, or empty when it could not be
    /// read. `None` uses this machine's.
    pub signals: Option<Vec<(String, i32)>>,
}

/// The smallest refresh delay the event loop accepts: below it the loop
/// would spin and eat the machine it watches.
pub const MIN_DELAY: Duration = Duration::from_millis(100);

fn run_inner(
    collector: &mut dyn Collector,
    pids: &[u32],
    config: Config,
    flags: RunFlags,
) -> io::Result<()> {
    execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let result = event_loop(&mut terminal, collector, pids, config, flags);
    execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture)?;
    result
}

/// Put the terminal back before a panic message prints. Without this a
/// panic anywhere under [`run`] (audit M1 found one in the protocol
/// client) left the shell in raw mode on the alternate screen. The hook
/// wraps whatever hook was installed, once per process.
fn restore_on_panic() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = restore();
            previous(info);
        }));
    });
}

fn restore() -> io::Result<()> {
    disable_raw_mode()?;
    execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture)?;
    Ok(())
}

/// Shape the first frame from the command line: read-only mode, the
/// starting user filter, the starting sort key. The delay lives in
/// `flags` and is used by the event loop directly.
pub(crate) fn apply_flags(ui: &mut Ui, flags: &RunFlags) {
    ui.readonly = flags.readonly;
    if let Some(signals) = &flags.signals {
        ui.signals = signals.clone();
    }
    if let Some(user) = &flags.user {
        ui.user_filter = Some(user.clone());
    }
    if let Some(key) = flags.sort {
        ui.sort_by(key);
    }
}

fn event_loop(
    terminal: &mut Tui,
    collector: &mut dyn Collector,
    pids: &[u32],
    config: Config,
    flags: RunFlags,
) -> io::Result<()> {
    let mut ui = Ui::with_config(config);
    apply_flags(&mut ui, &flags);
    ui.pid_filter = pids.iter().copied().collect();
    ui.remote = !collector.is_local();
    collector.want_threads(ui.show_user_threads);
    ui.apply(collector.sample());
    // While a trace overlay is open, or a background sample is on its
    // way, the loop wakes in short slices so the tracer's lines and the
    // sample reach the screen promptly; samples still start on the
    // normal cadence.
    let slice = flags.delay.min(Duration::from_millis(150));
    let mut pacer = Pacer::new(flags.delay, std::time::Instant::now());
    let mut waiting = false;
    loop {
        let area = terminal.draw(|frame| draw(frame, &ui))?.area;
        ui.poll_trace();
        let wait = pacer.wait(
            std::time::Instant::now(),
            ui.trace.is_some() || waiting,
            slice,
        );
        if event::poll(wait)? {
            let event = event::read()?;
            if let Event::Key(key) = event {
                if key.kind == KeyEventKind::Press && handle_key_with(&mut ui, collector, key) {
                    return Ok(());
                }
            } else if let Event::Mouse(mouse) = event
                && let Some(key) = handle_mouse(&mut ui, mouse.kind, mouse.column, mouse.row, area)
                && handle_key_with(&mut ui, collector, key)
            {
                return Ok(());
            }
        }
        if waiting && let Some(result) = collector.ready_sample() {
            waiting = false;
            if !ui.paused {
                ui.apply(result);
            }
        }
        // Keys no longer push the next sample back: it starts when the
        // delay since the last one has passed, however busy the keyboard
        // is (audit F-22).
        if !waiting && pacer.due(std::time::Instant::now()) && !ui.paused {
            collector.want_threads(ui.show_user_threads);
            match collector.begin_sample() {
                Some(result) => ui.apply(result),
                None => waiting = true,
            }
        }
        if ui.redraw_requested {
            // Ctrl-L: drop what the terminal thinks is on screen so the
            // next frame repaints everything from scratch.
            terminal.clear()?;
            ui.redraw_requested = false;
        }
    }
}

/// When the event loop takes its next sample: every `delay`, measured
/// from the last one, not from the last key.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pacer {
    delay: Duration,
    next: std::time::Instant,
}

impl Pacer {
    pub(crate) fn new(delay: Duration, now: std::time::Instant) -> Self {
        Self {
            delay,
            next: now + delay,
        }
    }

    /// How long to wait for a key: until the next sample is due, or at
    /// most `slice` when the loop must also wake for something else.
    pub(crate) fn wait(&self, now: std::time::Instant, sliced: bool, slice: Duration) -> Duration {
        let left = self.next.saturating_duration_since(now);
        if sliced { left.min(slice) } else { left }
    }

    /// Whether a sample is due at `now`; when it is, the next one is
    /// set a whole delay later.
    pub(crate) fn due(&mut self, now: std::time::Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + self.delay;
        true
    }
}

/// What a refused action says in the status line, shared by the signal
/// menu and the plan executor.
pub(crate) const READ_ONLY_NOTICE: &str = "read-only: signals and renice are disabled";

pub(crate) const NO_SIGNAL_CATALOG_NOTICE: &str =
    "no signals: the agent's signal list could not be read, so its numbers are unknown";

/// What the environment, open-files and trace keys say in a remote view.
pub(crate) const REMOTE_DETAIL_NOTICE: &str =
    "remote view: environment, open files and trace read this machine, so they are off";

/// Execute a control plan against the collector (the local machine by
/// default, the remote agent for a connect session) and record the
/// outcome in the status line for one refresh.
pub(crate) fn run_plan(ui: &mut Ui, collector: &mut dyn Collector, plan: &Plan) {
    if ui.readonly {
        ui.notice = Some(READ_ONLY_NOTICE.to_string());
        return;
    }
    let results = collector.execute_plan(plan);
    let ok = results.iter().filter(|(_, result)| result.is_ok()).count();
    let failed = results.len() - ok;
    let label = match plan.action {
        Control::Signal(sig) => format!("signal {}", control::signal_name(sig)),
        Control::Renice(delta) => format!("renice {delta:+}"),
        Control::IoPriority(value) => format!("io priority {value:#05x}"),
        Control::Affinity(mask) => format!("affinity {mask:#x}"),
    };
    ui.notice = Some(if failed == 0 {
        format!("{label}: {ok} pid(s)")
    } else {
        let mut notice = format!("{label}: {ok} ok, {failed} failed");
        if let Some(first) = results
            .into_iter()
            .filter_map(|(_, result)| result.err())
            .next()
        {
            notice.push_str(&format!(": {first}"));
        }
        notice
    });
}
