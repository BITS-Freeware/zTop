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
    /// either way, except the sensors, which a collector may read less
    /// often still (decisions 0097 and 0103).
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

    /// Start a sample for a caller that must not wait on it, such as
    /// the TUI's event loop. The default samples at once and returns
    /// the result; a collector that samples on another thread
    /// ([`Background`]) returns `None` and hands the result to
    /// [`Collector::ready_sample`] when it lands.
    fn begin_sample(&mut self) -> Option<Result<Sample, CollectError>> {
        Some(self.sample())
    }

    /// The result of the sample [`Collector::begin_sample`] started, once
    /// it is ready; `None` while it is still being taken (and always for
    /// a collector that samples at once).
    fn ready_sample(&mut self) -> Option<Result<Sample, CollectError>> {
        None
    }
}

/// What [`Background`]'s worker thread is asked to do.
enum Job {
    Sample,
    WantThreads(bool),
    WantProcessesEvery(std::time::Duration),
    Execute(
        Plan,
        std::sync::mpsc::Sender<Vec<(u32, Result<(), String>)>>,
    ),
}

/// A collector that runs another on its own thread, so a slow sample
/// (a remote agent that does not answer, up to its timeout) never holds
/// up the caller. Before this the TUI's event loop sat in a failed
/// fetch for up to five seconds with every key unanswered (audit F-22).
///
/// [`Collector::sample`] still waits for the result; the event loop
/// uses [`Collector::begin_sample`] and [`Collector::ready_sample`]
/// instead. Dropping it lets the worker finish what it is doing and
/// end.
pub struct Background {
    jobs: std::sync::mpsc::Sender<Job>,
    results: std::sync::mpsc::Receiver<Result<Sample, CollectError>>,
    in_flight: bool,
    local: bool,
}

impl Background {
    /// Move `inner` onto a worker thread.
    pub fn new<C: Collector + Send + 'static>(mut inner: C) -> std::io::Result<Self> {
        let local = inner.is_local();
        let (jobs, inbox) = std::sync::mpsc::channel::<Job>();
        let (outbox, results) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("ztop-sampler".to_string())
            .spawn(move || {
                for job in inbox {
                    match job {
                        Job::Sample => {
                            if outbox.send(inner.sample()).is_err() {
                                return;
                            }
                        }
                        Job::WantThreads(wanted) => inner.want_threads(wanted),
                        Job::WantProcessesEvery(interval) => inner.want_processes_every(interval),
                        Job::Execute(plan, reply) => {
                            let _ = reply.send(inner.execute_plan(&plan));
                        }
                    }
                }
            })?;
        Ok(Self {
            jobs,
            results,
            in_flight: false,
            local,
        })
    }

    fn worker_gone() -> CollectError {
        CollectError::Io(std::io::Error::other("the sampling thread ended"))
    }
}

impl Collector for Background {
    fn sample(&mut self) -> Result<Sample, CollectError> {
        if !self.in_flight && self.jobs.send(Job::Sample).is_err() {
            return Err(Self::worker_gone());
        }
        self.in_flight = false;
        self.results
            .recv()
            .unwrap_or_else(|_| Err(Self::worker_gone()))
    }

    fn begin_sample(&mut self) -> Option<Result<Sample, CollectError>> {
        if self.in_flight {
            return None;
        }
        if self.jobs.send(Job::Sample).is_err() {
            return Some(Err(Self::worker_gone()));
        }
        self.in_flight = true;
        None
    }

    fn ready_sample(&mut self) -> Option<Result<Sample, CollectError>> {
        if !self.in_flight {
            return None;
        }
        match self.results.try_recv() {
            Ok(result) => {
                self.in_flight = false;
                Some(result)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.in_flight = false;
                Some(Err(Self::worker_gone()))
            }
        }
    }

    fn execute_plan(&mut self, plan: &Plan) -> Vec<(u32, Result<(), String>)> {
        let (reply, answer) = std::sync::mpsc::channel();
        if self.jobs.send(Job::Execute(plan.clone(), reply)).is_err() {
            return plan
                .pids
                .iter()
                .map(|pid| (*pid, Err("the sampling thread ended".to_string())))
                .collect();
        }
        answer.recv().unwrap_or_else(|_| {
            plan.pids
                .iter()
                .map(|pid| (*pid, Err("the sampling thread ended".to_string())))
                .collect()
        })
    }

    fn want_threads(&mut self, wanted: bool) {
        let _ = self.jobs.send(Job::WantThreads(wanted));
    }

    fn want_processes_every(&mut self, interval: std::time::Duration) {
        let _ = self.jobs.send(Job::WantProcessesEvery(interval));
    }

    fn is_local(&self) -> bool {
        self.local
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A collector whose samples take `delay` and fail with how many
    /// were taken, which is all the test needs to tell them apart.
    struct Slow {
        delay: Duration,
        taken: u32,
    }

    impl Collector for Slow {
        fn sample(&mut self) -> Result<Sample, CollectError> {
            std::thread::sleep(self.delay);
            self.taken += 1;
            Err(CollectError::Io(std::io::Error::other(format!(
                "sample-{}",
                self.taken
            ))))
        }

        fn is_local(&self) -> bool {
            false
        }
    }

    /// Regression (audit F-22): a slow sample held the caller for its
    /// whole length. In the background, starting one returns at once
    /// and the result arrives later.
    #[test]
    fn a_slow_sample_does_not_hold_the_caller() {
        let mut background = Background::new(Slow {
            delay: Duration::from_millis(400),
            taken: 0,
        })
        .expect("worker");
        assert!(!background.is_local());
        let started = Instant::now();
        assert!(background.begin_sample().is_none());
        assert!(background.ready_sample().is_none(), "not ready yet");
        // A second start while one is in flight starts nothing more.
        assert!(background.begin_sample().is_none());
        assert!(started.elapsed() < Duration::from_millis(200));
        let deadline = Instant::now() + Duration::from_secs(5);
        let first = loop {
            if let Some(result) = background.ready_sample() {
                break result.expect_err("the fake fails").to_string();
            }
            assert!(Instant::now() < deadline, "the sample never arrived");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(first.ends_with("sample-1"), "{first}");
        // The blocking form still works and takes the next one.
        let second = background.sample().expect_err("the fake fails").to_string();
        assert!(second.ends_with("sample-2"), "{second}");
    }

    /// A collector that records what it was asked for, and whose thread
    /// ends when it is asked for a sample.
    struct Recorder(std::sync::mpsc::Sender<String>);

    impl Collector for Recorder {
        fn sample(&mut self) -> Result<Sample, CollectError> {
            panic!("the test ends the sampling thread here");
        }

        fn execute_plan(&mut self, plan: &Plan) -> Vec<(u32, Result<(), String>)> {
            plan.pids.iter().map(|pid| (*pid, Ok(()))).collect()
        }

        fn want_threads(&mut self, wanted: bool) {
            self.0.send(format!("threads {wanted}")).expect("the test");
        }

        fn want_processes_every(&mut self, interval: Duration) {
            self.0
                .send(format!("every {interval:?}"))
                .expect("the test");
        }
    }

    /// Everything but sampling reaches the collector as well, and a
    /// sampling thread that has ended is an error, not a wait forever.
    #[test]
    fn the_background_passes_requests_on_and_reports_its_end() {
        let (sender, asked) = std::sync::mpsc::channel();
        let mut background = Background::new(Recorder(sender)).expect("worker");
        assert!(background.is_local());
        let plan = Plan {
            pids: vec![7, 8],
            action: control::Control::Signal(0),
        };
        background.want_threads(true);
        background.want_processes_every(Duration::from_secs(5));
        assert_eq!(background.execute_plan(&plan), [(7, Ok(())), (8, Ok(()))]);
        assert_eq!(
            asked.iter().take(2).collect::<Vec<_>>(),
            ["threads true", "every 5s"]
        );

        assert!(background.ready_sample().is_none(), "none was started");
        let ended = "the sampling thread ended";
        let error = background.sample().expect_err("it panicked").to_string();
        assert!(error.contains(ended), "{error}");
        for (_, result) in background.execute_plan(&plan) {
            assert_eq!(result, Err(ended.to_string()));
        }
        let error = background
            .begin_sample()
            .expect("at once")
            .expect_err("gone");
        assert!(error.to_string().contains(ended), "{error}");
    }
}
