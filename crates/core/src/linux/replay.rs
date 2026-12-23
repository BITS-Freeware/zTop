// SPDX-License-Identifier: MIT OR Apache-2.0
//! A recorded fixture as the source of a Linux sample.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

use super::assemble::{Assembler, DeviceFiles, Source};
use super::{FixtureSampleError, bad_source, device_basename, missing_source};
use crate::fixture::{Fixture, entry_name};
use crate::model::{Gpu, Sample};

/// The page size of the hosts the fixtures were recorded on, which
/// replay assumes (decision 0014). The live collector asks the kernel.
const RECORDED_PAGE_SIZE: u64 = 4096;

/// Builds a [`Sample`] from a recorded fixture directory.
///
/// The directory is one [`Fixture`] capture (see `ztop capture`): a
/// `manifest.json` plus the verbatim text of each recorded source under
/// `data/`. The hostname comes from the directory name, the timestamp
/// from the manifest, users stay numeric (`/etc/passwd` is not
/// recorded), and every rate is zero or absent because a fixture has no
/// interval to measure against. Everything else is what the live
/// collector would have shown, because the same assembler builds it.
///
/// # Errors
///
/// Returns [`FixtureSampleError`] when reading the fixture fails, a
/// required source is missing, or a required source does not parse.
pub fn sample_from_fixture(dir: &Path) -> Result<Sample, FixtureSampleError> {
    Assembler::default().sample(&Recorded::open(dir)?, Instant::now())
}

/// A fixture, with the processes and tasks its entry names list.
#[derive(Debug)]
struct Recorded {
    fixture: Fixture,
    hostname: String,
    tasks: BTreeMap<u32, BTreeSet<u32>>,
}

impl Recorded {
    fn open(dir: &Path) -> Result<Self, FixtureSampleError> {
        let fixture = Fixture::open(dir)?;
        let mut tasks: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        for name in fixture.entry_names() {
            if let Some((pid, tid)) = split_pid_entry(name) {
                tasks.entry(pid).or_default().extend(tid);
            }
        }
        Ok(Self {
            fixture,
            hostname: dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("unknown")
                .to_string(),
            tasks,
        })
    }

    /// The text of the entry called `name`, if it was recorded.
    fn entry(&self, name: &str) -> Result<Option<String>, FixtureSampleError> {
        if !self.fixture.has(name) {
            return Ok(None);
        }
        let bytes = self.fixture.entry_bytes(name)?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

impl Source for Recorded {
    type Error = FixtureSampleError;

    fn required(&self, path: &'static str) -> Result<String, FixtureSampleError> {
        self.optional(path)?
            .ok_or_else(|| missing_source(&entry_name(path)))
    }

    fn unparsed(&self, path: &'static str, _what: &'static str) -> FixtureSampleError {
        bad_source(&entry_name(path))
    }

    fn optional(&self, path: &str) -> Result<Option<String>, FixtureSampleError> {
        self.entry(&entry_name(path))
    }

    fn pids(&self) -> Result<Vec<u32>, FixtureSampleError> {
        Ok(self.tasks.keys().copied().collect())
    }

    fn tasks(&self, pid: u32) -> Vec<u32> {
        self.tasks
            .get(&pid)
            .map(|tasks| tasks.iter().copied().collect())
            .unwrap_or_default()
    }

    fn devices(
        &self,
        class: &str,
        wanted: fn(&str) -> bool,
    ) -> Result<Vec<DeviceFiles>, FixtureSampleError> {
        let prefix = format!("{}-", entry_name(&format!("/sys/class/{class}")));
        let mut devices: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
        for name in self.fixture.entry_names() {
            // A device's name may hold a hyphen; its files' names do not.
            let Some((device, file)) = name
                .strip_prefix(&prefix)
                .and_then(|rest| rest.rsplit_once('-'))
            else {
                continue;
            };
            let files = devices.entry(device).or_default();
            if wanted(file)
                && let Some(text) = self.entry(name)?
            {
                files.push((file.to_string(), text));
            }
        }
        Ok(devices
            .into_iter()
            .map(|(device, mut files)| {
                files.sort();
                (device.to_string(), files)
            })
            .collect())
    }

    fn timestamp_ms(&self) -> Result<u64, FixtureSampleError> {
        Ok(self.fixture.manifest().captured_at_unix * 1000)
    }

    fn hostname(&self) -> Result<String, FixtureSampleError> {
        Ok(self.hostname.clone())
    }

    fn page_size(&self) -> u64 {
        RECORDED_PAGE_SIZE
    }

    fn device_name(&self, source: &str, _mount: &str) -> Option<String> {
        device_basename(source)
    }

    /// Never this machine's filesystems: a recording shows none.
    fn disk_usage(&self, _mount: &str) -> Option<(u64, u64, f64)> {
        None
    }

    /// Never this machine's users: the number, as recorded.
    fn user_name(&self, uid: u64) -> String {
        uid.to_string()
    }

    /// GPUs are not recorded (decision 0034).
    fn gpus(&self) -> Vec<Gpu> {
        Vec::new()
    }
}

/// The process, and for a task entry the task, that a per-process entry
/// name belongs to: `proc-42-status` is process 42, and
/// `proc-300-task-301-stat` is task 301 of process 300.
fn split_pid_entry(name: &str) -> Option<(u32, Option<u32>)> {
    let number = |text: &str| -> Option<u32> {
        text.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| text.parse().ok())?
    };
    let (pid, file) = name.strip_prefix("proc-")?.split_once('-')?;
    let pid = number(pid)?;
    match file.strip_prefix("task-") {
        Some(rest) => {
            let (tid, _) = rest.split_once('-')?;
            Some((pid, Some(number(tid)?)))
        }
        None => Some((pid, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{CapturedInput, write_fixture};

    /// Writes a fixture of `extra` over a minimal host and replays it.
    fn replay(tag: &str, extra: Vec<CapturedInput>) -> Sample {
        let dir = std::env::temp_dir().join(format!("ztop-replay-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut inputs = vec![
            CapturedInput::text("proc-stat", "cpu0 1 0 1 8 0 0 0 0 0 0\n"),
            CapturedInput::text("proc-meminfo", "MemTotal: 1000 kB\nMemFree: 10 kB\n"),
            CapturedInput::text("proc-loadavg", "0.10 0.20 0.30 1/42 4000\n"),
            CapturedInput::text("proc-uptime", "12.50 40.00\n"),
        ];
        inputs.extend(extra);
        write_fixture(&dir, "linux", "k", &inputs).expect("write");
        let sample = sample_from_fixture(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        sample.expect("a sample")
    }

    #[test]
    fn pid_entry_names_split_into_pid_and_task() {
        assert_eq!(split_pid_entry("proc-1-stat"), Some((1, None)));
        assert_eq!(split_pid_entry("proc-42-cgroup"), Some((42, None)));
        assert_eq!(split_pid_entry("proc-stat"), None);
        assert_eq!(split_pid_entry("proc-sys-kernel-osrelease"), None);
        assert_eq!(split_pid_entry("proc--stat"), None);
        assert_eq!(split_pid_entry("proc-+1-stat"), None);
        assert_eq!(
            split_pid_entry("proc-300-task-301-stat"),
            Some((300, Some(301)))
        );
        assert_eq!(split_pid_entry("proc-300-task-x-stat"), None);
    }

    /// Regression: a replay had its own list of the per-process files it
    /// knew, without `statm` and `cgroup`, and read no sensors at all,
    /// so it dropped shared memory, containers, temperatures, fans, and
    /// the battery that `ztop capture` had recorded.
    #[test]
    fn a_replay_shows_everything_the_capture_recorded() {
        let sample = replay(
            "everything",
            vec![
                CapturedInput::text("proc-42-comm", "app\n"),
                CapturedInput::text("proc-42-statm", "1000 125 3 1 0 1 0\n"),
                CapturedInput::text("proc-42-cgroup", "0::/lxc/box\n"),
                CapturedInput::text("proc-42-task-43-comm", "worker\n"),
                CapturedInput::text("sys-class-hwmon-hwmon0-name", "nvme\n"),
                CapturedInput::text("sys-class-hwmon-hwmon0-temp1_input", "49850\n"),
                CapturedInput::text("sys-class-hwmon-hwmon0-fan1_input", "900\n"),
                CapturedInput::text("sys-class-power_supply-cw2015-battery-capacity", "71\n"),
            ],
        );
        let app = &sample.processes[0];
        assert_eq!(app.shared_bytes, Some(3 * 4096));
        assert_eq!(app.container.as_ref().expect("a container").id, "box");
        let worker = &sample.processes[1];
        assert!(worker.is_thread);
        assert_eq!(worker.parent, Some(42));
        assert_eq!(sample.sensors.temps[0].celsius.value, 49.85);
        assert_eq!(sample.sensors.fans[0].rpm.value, 900.0);
        assert_eq!(
            sample.sensors.battery.expect("a battery").percent.value,
            71.0
        );
    }

    /// A process whose name or arguments are not UTF-8 is recorded as
    /// bytes, and replays as the live collector shows it.
    #[test]
    fn bytes_that_are_not_utf8_replay_as_they_show_live() {
        let sample = replay(
            "bytes",
            vec![
                CapturedInput::bytes("proc-42-comm", b"\xffhid\n".to_vec()),
                CapturedInput::bytes("proc-42-cmdline", b"./\xffhid\0-q\0".to_vec()),
            ],
        );
        assert_eq!(sample.processes[0].name, "\u{fffd}hid");
        assert_eq!(
            sample.processes[0].command.as_deref(),
            Some("./\u{fffd}hid -q")
        );
    }
}
