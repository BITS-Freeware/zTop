// SPDX-License-Identifier: MIT OR Apache-2.0
//! What the terminal interface knows: the last sample, the sort, the
//! filters, and which screen or prompt is open. Nothing here draws or
//! reads the terminal.

mod actions;
mod overlays;
pub(crate) mod rows;
mod search;
mod setup;

use std::str::FromStr;

use ztop_core::collector::CollectError;
use ztop_core::control;
use ztop_core::model::{Process, Sample};

use crate::config::Config;
use crate::draw::header::cpu_percent_mean;
use crate::draw::meters::{memory_gauge, swap_gauge};

/// Which process column the table is sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Pid,
    User,
    Cpu,
    Mem,
    Resident,
    Virtual,
    Shared,
    Priority,
    Nice,
    TotalTime,
    Start,
    Processor,
    Parent,
    Name,
    Command,
}

/// Parse a `ztop -s` sort-key name: one of `pid user cpu mem res virt shr
/// pri nice time start core ppid name command`. Unknown names are an
/// error so a typo never silently sorts differently than expected.
impl FromStr for SortKey {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let key = match text {
            "pid" => Self::Pid,
            "user" => Self::User,
            "cpu" => Self::Cpu,
            "mem" => Self::Mem,
            "res" => Self::Resident,
            "virt" => Self::Virtual,
            "shr" => Self::Shared,
            "pri" => Self::Priority,
            "nice" => Self::Nice,
            "time" => Self::TotalTime,
            "start" => Self::Start,
            "core" => Self::Processor,
            "ppid" => Self::Parent,
            "name" => Self::Name,
            "command" => Self::Command,
            _ => {
                return Err(format!(
                    "unknown sort key {text:?} (expected one of pid, user, cpu, mem, res, \
                     virt, shr, pri, nice, time, start, core, ppid, name, command)"
                ));
            }
        };
        Ok(key)
    }
}

/// One row of the process table: a process plus its tree depth (always 0
/// when tree view is off) and how many visible descendants a fold on it
/// hides (always 0 outside tree view).
pub struct TreeRow<'a> {
    pub process: &'a Process,
    pub depth: usize,
    pub hidden: usize,
}

/// How the table is currently sorted, for the status line.
pub(crate) fn sort_label(sort: SortKey, descending: bool) -> String {
    let name = match sort {
        SortKey::Pid => "pid",
        SortKey::User => "user",
        SortKey::Cpu => "cpu",
        SortKey::Mem => "mem",
        SortKey::Resident => "res",
        SortKey::Virtual => "virt",
        SortKey::Shared => "shr",
        SortKey::Priority => "pri",
        SortKey::Nice => "nice",
        SortKey::TotalTime => "time",
        SortKey::Start => "start",
        SortKey::Processor => "cpu-core",
        SortKey::Parent => "ppid",
        SortKey::Name => "name",
        SortKey::Command => "command",
    };
    format!("{name}{}", if descending { " ↓" } else { " ↑" })
}

/// Which screen the UI shows. The process table is the default; the Apple
/// Silicon screen (`a`) shows chip, power and cluster metrics that only make
/// sense on Apple Silicon Macs, the GPU screen (`g`) lists discrete cards
/// (Linux), and the setup screen (F2) edits the options
/// that are saved to the config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    ProcessTable,
    AppleSilicon,
    Gpus,
    Disk,
    Network,
    /// Per-process disk I/O: who is reading and writing, at what rate.
    Io,
    Thermal,
    Setup,
}

/// Which picker the shared menu popup shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MenuKind {
    /// The signal menu (F9, K).
    #[default]
    Signals,
    /// The Linux I/O priority picker (I).
    IoPriority,
    /// The Linux CPU affinity picker (A).
    Affinity,
}

/// Which pane of the setup screen (F2) is showing: the main options or
/// one of the editors it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetupPane {
    /// The main options list.
    #[default]
    Main,
    /// The meter-layout editor: which meters the header shows, in which
    /// column, in which order.
    Meters,
    /// The table-column editor: which optional columns are forced shown
    /// or hidden, and which keep the width tiering.
    Columns,
}

/// Which detail read the overlay shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailKind {
    /// The process's environment, one `KEY=VALUE` line per entry.
    Environment,
    /// The process's open file descriptors, sorted by fd.
    OpenFiles,
}

/// The open detail overlay: one process's environment or open files,
/// read live from the OS when the overlay opened (never part of a
/// sample), scrolled from the top.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    /// Which read the lines carry.
    pub kind: DetailKind,
    /// The pid the read was taken from.
    pub pid: u32,
    /// The process name when the sample still has it, else `pid N`.
    pub name: String,
    /// The read's lines, in OS order (sorted by fd for open files).
    pub lines: Vec<String>,
    /// The first visible line.
    pub top: usize,
}

/// The syscall-trace overlay: the tracer runs on its own thread and
/// this state carries its recorded lines to the screen. `back` is how
/// many lines back from the newest the view ends at — 0 follows the
/// tail, so new syscalls appear as they happen. Dropping the state
/// (which drops the tracer handle) stops the tracer thread and
/// detaches from the process.
pub struct TraceUi {
    /// The traced pid.
    pub pid: u32,
    /// The process name when the sample still has it, else `pid N`.
    pub name: String,
    /// The recorded lines, oldest first, capped at 10,000.
    pub lines: Vec<String>,
    /// How far back from the newest line the view ends at.
    pub back: usize,
    pub(crate) handle: Option<ztop_core::trace::TraceHandle>,
}

impl std::fmt::Debug for TraceUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TraceUi")
            .field("pid", &self.pid)
            .field("name", &self.name)
            .field("lines", &self.lines.len())
            .field("back", &self.back)
            .finish()
    }
}

impl Clone for TraceUi {
    // A clone carries no tracer: the thread is owned once, by the
    // original. A clone is a display-only snapshot.
    fn clone(&self) -> Self {
        Self {
            pid: self.pid,
            name: self.name.clone(),
            lines: self.lines.clone(),
            back: self.back,
            handle: None,
        }
    }
}

/// Everything the render needs: the last sample, the last error, the sort,
/// and the active filters.
///
/// A failed sample keeps the last good one and records the error, so a
/// transient collector failure does not blank the screen.
#[derive(Debug, Clone)]
pub struct Ui {
    pub sample: Option<Sample>,
    pub error: Option<String>,
    pub sort: SortKey,
    pub descending: bool,
    /// Name filter. `Some` means the filter prompt is open; an empty string
    /// matches everything, so opening the filter never hides rows by itself.
    pub filter: Option<String>,
    /// When set, only this user's processes are listed.
    pub user_filter: Option<String>,
    /// Pids passed with `ztop -p`. An empty set lists every process; a
    /// non-empty set hides every process whose pid is not in it.
    pub pid_filter: std::collections::BTreeSet<u32>,
    /// The highlighted process, by pid. The cursor stays on the same pid
    /// across samples when it still exists.
    pub cursor: Option<u32>,
    /// Follow mode: re-select this pid on every sample, htop-style. When the
    /// followed process disappears, follow mode ends.
    pub follow: Option<u32>,
    /// Tree view: group processes under their parents instead of sorting
    /// them into one flat list.
    pub tree: bool,
    /// Pids whose subtree is folded away in tree mode.
    pub collapsed: std::collections::BTreeSet<u32>,
    /// Incremental search prompt. `Some` means the prompt is open; the
    /// cursor follows the next row whose name matches the pattern.
    pub search: Option<String>,
    /// Pids tagged with Space (and `c` for children). Actions apply to
    /// every tagged process at once.
    pub tags: std::collections::BTreeSet<u32>,
    /// The open signal menu's selected row index, when the menu is open.
    pub menu: Option<usize>,
    /// Which picker the menu shows: the signal menu (F9/K) or the I/O
    /// priority and CPU affinity pickers (I/A).
    pub menu_kind: MenuKind,
    /// The open detail overlay (environment or open files).
    pub detail: Option<Detail>,
    /// The open syscall-trace overlay: the tracer thread records the
    /// traced process's syscalls into it until it is closed.
    pub trace: Option<TraceUi>,
    /// The F1 help overlay is open; every key closes it.
    pub help: bool,
    /// The last control action's outcome, shown in the status line until
    /// the next sample arrives.
    pub notice: Option<String>,
    /// Which screen is showing (process table, Apple Silicon or setup).
    pub screen: Screen,
    /// The saved setup: theme and display options, edited on the setup
    /// screen (F2) and saved to the config file when it closes.
    pub config: Config,
    /// The setup screen's selected row.
    pub setup_select: usize,
    /// Which setup pane is open: the main options or the meter-layout
    /// editor.
    pub setup_pane: SetupPane,
    /// Where the setup screen (F2) returns to when it closes.
    pub setup_return: Screen,
    /// Pids seen in the previous sample, so a just-arrived process can
    /// be highlighted as new.
    pub seen: std::collections::BTreeSet<u32>,
    /// Show the processes' userland threads as their own rows (Linux
    /// task entries), htop's H. Off by default: one row per process.
    pub show_user_threads: bool,
    /// Show the kernel threads' rows, htop's hide-kernel-threads. On by
    /// default, matching the `kthr` count in the header.
    pub show_kernel_threads: bool,
    /// Show the program path in the name column when the OS reports
    /// one, htop's p. On by default: the path is the more informative
    /// name when it exists.
    pub show_path: bool,
    /// Recent average CPU busy percentages, for the graph meter style.
    pub avg_history: Vec<f64>,
    /// Recent per-core CPU busy percentages, for the graph meter style.
    pub cpu_history: Vec<Vec<f64>>,
    /// Recent memory used-ratios, for the graph meter style.
    pub mem_history: Vec<f64>,
    /// Recent swap used-ratios, for the graph meter style.
    pub swap_history: Vec<f64>,
    /// Recent load (first average over the core count), for the graph
    /// style of the load meter.
    pub load_history: Vec<f64>,
    /// Recent battery charge ratios, for the graph style of the battery
    /// meter.
    pub battery_history: Vec<f64>,
    /// Paused: the picture is frozen and no new samples arrive, but the
    /// keys (and actions) keep working.
    pub paused: bool,
    /// Read-only run (`ztop --readonly`): every action that changes the
    /// system — signals, renice — is refused.
    pub readonly: bool,
    /// The samples come from another machine (`ztop connect`). Reading
    /// a process's environment, open files or syscalls happens on this
    /// machine, where the same pid names a different process, so those
    /// are refused (audit F-02).
    pub remote: bool,
    /// The signal menu's catalog, `(name, number)`, numbered as the
    /// target machine numbers them: this machine's for a local run, the
    /// agent's own (`GET /v1/control`) for `ztop connect`, since macOS
    /// and Linux number STOP, TSTP and CONT differently. Empty when the
    /// agent's catalog could not be read, and then the menu refuses
    /// rather than guess.
    pub signals: Vec<(String, i32)>,
    /// A Ctrl-L arrived: the event loop clears the screen so the next
    /// frame repaints everything.
    pub redraw_requested: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            sample: None,
            error: None,
            sort: SortKey::Cpu,
            descending: true,
            filter: None,
            user_filter: None,
            pid_filter: std::collections::BTreeSet::new(),
            cursor: None,
            follow: None,
            tree: false,
            collapsed: std::collections::BTreeSet::new(),
            search: None,
            tags: std::collections::BTreeSet::new(),
            menu: None,
            menu_kind: MenuKind::Signals,
            detail: None,
            trace: None,
            help: false,
            show_user_threads: false,
            show_kernel_threads: true,
            show_path: true,
            avg_history: Vec::new(),
            cpu_history: Vec::new(),
            mem_history: Vec::new(),
            swap_history: Vec::new(),
            load_history: Vec::new(),
            battery_history: Vec::new(),
            notice: None,
            screen: Screen::ProcessTable,
            config: Config::default(),
            setup_select: 0,
            setup_pane: SetupPane::Main,
            setup_return: Screen::ProcessTable,
            seen: std::collections::BTreeSet::new(),
            paused: false,
            readonly: false,
            remote: false,
            signals: control::common_signals()
                .iter()
                .map(|(name, number)| ((*name).to_string(), *number))
                .collect(),
            redraw_requested: false,
        }
    }
}

impl Ui {
    pub fn new() -> Self {
        Self::default()
    }

    /// Move to the next sort key in cycle order.
    pub fn cycle_sort(&mut self) {
        self.sort = match self.sort {
            SortKey::Pid => SortKey::User,
            SortKey::User => SortKey::Cpu,
            SortKey::Cpu => SortKey::Mem,
            SortKey::Mem => SortKey::Resident,
            SortKey::Resident => SortKey::Virtual,
            SortKey::Virtual => SortKey::Shared,
            SortKey::Shared => SortKey::Nice,
            SortKey::Nice => SortKey::TotalTime,
            SortKey::TotalTime => SortKey::Start,
            SortKey::Start => SortKey::Processor,
            SortKey::Processor => SortKey::Parent,
            SortKey::Parent => SortKey::Priority,
            SortKey::Priority => SortKey::Name,
            SortKey::Name => SortKey::Command,
            SortKey::Command => SortKey::Pid,
        };
    }

    /// Flip between ascending and descending order.
    pub fn toggle_direction(&mut self) {
        self.descending = !self.descending;
    }

    /// Switch to the Apple Silicon screen, or back to the process table
    /// when already on it.
    ///
    /// The screen state is per-view, so each keeps its own settings.
    pub fn toggle_screen(&mut self) {
        self.goto_screen(Screen::AppleSilicon);
    }

    /// Switch to one of the extra screens, or back to the process table
    /// when the screen is already showing: every screen key (`a`, `d`,
    /// `n`, `t`) is an absolute address and a second press returns.
    ///
    /// The setup screen consumes every key and holds until it is finished,
    /// so it cannot be toggled away.
    pub fn goto_screen(&mut self, screen: Screen) {
        if self.screen == Screen::Setup {
            return;
        }
        self.screen = if self.screen == screen {
            Screen::ProcessTable
        } else {
            screen
        };
    }

    /// Cycle thread visibility, htop's H (show userland threads) and K
    /// (hide kernel threads) on one key: kernel threads shown and
    /// userland threads hidden by default, then userland threads shown
    /// too, then kernel threads hidden as well, then back to the start.
    pub fn cycle_threads(&mut self) {
        let (user, kernel) = if !self.show_user_threads && self.show_kernel_threads {
            (true, true)
        } else if self.show_user_threads && self.show_kernel_threads {
            (true, false)
        } else {
            (false, true)
        };
        self.show_user_threads = user;
        self.show_kernel_threads = kernel;
    }

    /// Build the UI with a saved setup loaded from the config file: the
    /// theme comes from it, and so does the tree view's initial state.
    pub fn with_config(config: Config) -> Self {
        Self {
            config: config.clone(),
            tree: config.start_in_tree,
            ..Default::default()
        }
    }

    /// The setup main pane's row count.
    pub(crate) const SETUP_ROWS: usize = 8;

    /// Sort by one key directly (a mouse click on the header): clicking
    /// the key already sorting flips the direction, otherwise the new key
    /// starts descending like the default sort.
    pub fn sort_by(&mut self, key: SortKey) {
        if self.sort == key {
            self.toggle_direction();
        } else {
            self.sort = key;
            self.descending = true;
        }
    }

    /// Store a fresh sample, or keep the last good one and record the error.
    ///
    /// The cursor rides along by pid: a followed process is re-selected on
    /// every sample, a plain cursor keeps its pid while it still exists, and
    /// a vanished followed process ends follow mode.
    pub fn apply(&mut self, result: Result<Sample, CollectError>) {
        match result {
            Ok(sample) => {
                let exists =
                    |pid: u32, sample: &Sample| sample.processes.iter().any(|p| p.pid == pid);
                if let Some(followed) = self.follow {
                    if exists(followed, &sample) {
                        self.cursor = Some(followed);
                    } else {
                        self.follow = None;
                        self.cursor = None;
                    }
                } else if let Some(selected) = self.cursor
                    && !exists(selected, &sample)
                {
                    self.cursor = None;
                }
                // Tags and folds are kept by pid only while the pid still
                // names the same process: present, and started at the
                // same time. Otherwise a tag outlived its process and a
                // later signal went to whatever reused the pid (audit
                // F-12).
                if let Some(previous) = &self.sample {
                    let starts = |sample: &Sample| -> std::collections::HashMap<u32, Option<u64>> {
                        sample
                            .processes
                            .iter()
                            .map(|p| (p.pid, p.start_time_secs))
                            .collect()
                    };
                    let before = starts(previous);
                    let now = starts(&sample);
                    let same = |pid: &u32| match (before.get(pid), now.get(pid)) {
                        (_, None) => false,
                        (Some(Some(was)), Some(Some(is))) => was == is,
                        _ => true,
                    };
                    self.tags.retain(same);
                    self.collapsed.retain(same);
                    if let Some(selected) = self.cursor
                        && !same(&selected)
                    {
                        self.cursor = None;
                        self.follow = None;
                    }
                }
                // Remember this sample's pids as the previous generation,
                // so the next sample can tell which processes are new.
                self.seen = sample.processes.iter().map(|p| p.pid).collect();
                self.remember_history(&sample);
                self.sample = Some(sample);
                self.error = None;
                // A control notice lives for exactly one refresh.
                self.notice = None;
            }
            Err(err) => self.error = Some(err.to_string()),
        }
    }

    /// Push this sample's meter values onto the graph-style histories,
    /// trimmed to [`HISTORY_LEN`] entries.
    fn remember_history(&mut self, sample: &Sample) {
        let push = |history: &mut Vec<f64>, value: f64| {
            history.push(value.clamp(0.0, 1.0));
            if history.len() > HISTORY_LEN {
                history.remove(0);
            }
        };
        if let Some(mean) = cpu_percent_mean(sample) {
            push(&mut self.avg_history, mean / 100.0);
        }
        if self.cpu_history.len() != sample.cpu.busy_percent.len() {
            self.cpu_history = vec![Vec::new(); sample.cpu.busy_percent.len()];
        }
        for (history, percent) in self
            .cpu_history
            .iter_mut()
            .zip(sample.cpu.busy_percent.iter())
        {
            push(history, percent / 100.0);
        }
        let (mem_ratio, _) = memory_gauge(&sample.memory, 40);
        push(&mut self.mem_history, mem_ratio);
        let (swap_ratio, _) = swap_gauge(&sample.memory);
        push(&mut self.swap_history, swap_ratio);
        if let Some(battery) = &sample.sensors.battery
            && battery.percent.available
            && battery.percent.value >= 0.0
        {
            push(&mut self.battery_history, battery.percent.value / 100.0);
        }
        if cpu_percent_mean(sample).is_some() {
            let cores = sample.cpu.busy_percent.len().max(1) as f64;
            push(&mut self.load_history, sample.load_avg[0] / cores);
        }
    }
}

/// How many samples the graph meter style keeps.
const HISTORY_LEN: usize = 120;
