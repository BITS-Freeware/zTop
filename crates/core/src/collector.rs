// SPDX-License-Identifier: MIT OR Apache-2.0
//! The collector interface every platform source implements.

use crate::control::{self, Plan};
use crate::model::Sample;

/// Errors a collector can hit.
#[derive(Debug, thiserror::Error)]
pub enum CollectError {
    /// Reading a host source (sysctl, /proc, IOKit, ...) failed.
    #[error("reading a host source failed: {0}")]
    Io(#[from] std::io::Error),
    /// The host does not provide this source at all; collectors report it as
    /// an unavailable [`crate::model::Metric`] instead of failing the sample.
    /// thiserror reserves the field name `source` for the wrapped cause, so
    /// the name of the missing source is called `origin` here.
    #[error("this host does not provide {what} ({origin})")]
    Unavailable {
        origin: &'static str,
        what: &'static str,
    },
}

/// One platform source of [`Sample`]s.
///
/// Collectors are pull-based: the TUI, the agent and the recorder all call
/// [`Collector::sample`] on their own cadence. A collector must be cheap
/// enough to run about once per second and must never block the caller for
/// long; anything slow belongs in its own thread or task.
pub trait Collector {
    /// Take one sample of the host.
    fn sample(&mut self) -> Result<Sample, CollectError>;

    /// Execute a control plan (signals, renice, and the Linux-only
    /// tweaks). The default runs the action on this machine — the local
    /// collector's behavior, unchanged since before remote views
    /// existed. A replay collector refuses instead (its pids are not
    /// real), and a remote collector forwards the plan to its agent,
    /// which decides by its own rules.
    fn execute_plan(&mut self, plan: &Plan) -> Vec<(u32, Result<(), String>)> {
        control::execute(plan)
    }

    /// Whether the next samples should carry thread rows (Linux task
    /// entries). The TUI asks for them only while its threads toggle
    /// shows them, and the agent only while a client asks; reading
    /// every task is most of a busy host's sampling cost. A collector
    /// without thread rows ignores this.
    fn want_threads(&mut self, wanted: bool) {
        let _ = wanted;
    }

    /// How often the process list must be read afresh: `ZERO` (the
    /// default) means every sample; a longer interval lets a collector
    /// repeat its last list in between, which the agent asks for while
    /// nobody reads the list. Host-wide metrics are read every sample
    /// either way.
    fn want_processes_every(&mut self, interval: std::time::Duration) {
        let _ = interval;
    }

    /// Whether the processes this collector reports run on this
    /// machine, so that reading their environment, open files or
    /// syscalls here reads the process the row names. A remote
    /// collector's pids belong to another machine (audit F-02), and a
    /// replay's to no machine at all.
    fn is_local(&self) -> bool {
        true
    }
}
