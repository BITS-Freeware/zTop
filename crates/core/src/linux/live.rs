// SPDX-License-Identifier: MIT OR Apache-2.0
//! The running host as the source of a Linux sample.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::assemble::{Assembler, DeviceFiles, Source};
use crate::collector::{CollectError, Collector};
use crate::model::{Gpu, Sample};

/// How old the temperatures, the fans, and the battery may be while
/// somebody watches, and while nobody does. Some drivers wait for the
/// hardware on every file, and a machine can have a hundred of them
/// (decision 0103).
const SENSORS_EVERY: Duration = Duration::from_secs(5);
const IDLE_SENSORS_EVERY: Duration = Duration::from_secs(30);

/// Reads `/proc` and `/sys` on the running Linux host.
///
/// Process CPU percentages are measured between process scans: the
/// first sample reports 0.0 for every process, later samples the share
/// of wall time since the previous scan, like `htop`.
#[derive(Debug)]
pub struct LinuxCollector {
    host: Host,
    assembler: Assembler,
}

impl Default for LinuxCollector {
    fn default() -> Self {
        let mut assembler = Assembler::default();
        assembler.sensors.set_every(SENSORS_EVERY);
        Self {
            host: Host::at("/"),
            assembler,
        }
    }
}

impl Collector for LinuxCollector {
    fn want_threads(&mut self, wanted: bool) {
        self.assembler.threads = wanted;
    }

    fn want_processes_every(&mut self, interval: Duration) {
        self.assembler.process_every = interval;
        // Nobody reads the list, so nobody watches the sensors either.
        self.assembler.sensors.set_every(if interval.is_zero() {
            SENSORS_EVERY
        } else {
            IDLE_SENSORS_EVERY
        });
    }

    fn sample(&mut self) -> Result<Sample, CollectError> {
        self.assembler.sample(&self.host, Instant::now())
    }
}

/// The files below `root`: `/` for the running host, another directory
/// in tests.
#[derive(Debug)]
struct Host {
    root: PathBuf,
    page_size: u64,
}

impl Host {
    fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            page_size: page_size(),
        }
    }

    /// Where `path`, as the running host names it, lies below the root.
    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }

    /// One file as text, with bytes that are not UTF-8 replaced.
    fn read(&self, path: &str) -> std::io::Result<String> {
        fs::read(self.path(path)).map(|bytes| {
            String::from_utf8(bytes)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
        })
    }
}

impl Source for Host {
    type Error = CollectError;

    fn required(&self, path: &'static str) -> Result<String, CollectError> {
        Ok(self.read(path)?)
    }

    fn unparsed(&self, path: &'static str, what: &'static str) -> CollectError {
        CollectError::Unavailable { origin: path, what }
    }

    /// A file that cannot be read, because the kernel lacks it, this
    /// user may not, or its process has exited, is absent.
    fn optional(&self, path: &str) -> Result<Option<String>, CollectError> {
        Ok(self.read(path).ok())
    }

    fn pids(&self) -> Result<Vec<u32>, CollectError> {
        let mut pids = Vec::new();
        for entry in fs::read_dir(self.path("/proc"))? {
            pids.extend(number(&entry?.file_name()));
        }
        Ok(pids)
    }

    fn tasks(&self, pid: u32) -> Vec<u32> {
        fs::read_dir(self.path(&format!("/proc/{pid}/task")))
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| number(&entry.file_name()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn devices(
        &self,
        class: &str,
        wanted: fn(&str) -> bool,
    ) -> Result<Vec<DeviceFiles>, CollectError> {
        let class = self.path(&format!("/sys/class/{class}"));
        Ok(file_names(&class)
            .into_iter()
            .map(|device| {
                let dir = class.join(&device);
                let files = file_names(&dir)
                    .into_iter()
                    .filter(|file| wanted(file))
                    .filter_map(|file| {
                        let text = fs::read_to_string(dir.join(&file)).ok()?;
                        Some((file, text))
                    })
                    .collect();
                (device, files)
            })
            .collect())
    }

    fn timestamp_ms(&self) -> Result<u64, CollectError> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_millis() as u64)
            .map_err(|_| CollectError::Unavailable {
                origin: "clock",
                what: "the wall clock",
            })
    }

    fn hostname(&self) -> Result<String, CollectError> {
        Ok(self
            .required("/proc/sys/kernel/hostname")?
            .trim()
            .to_string())
    }

    fn page_size(&self) -> u64 {
        self.page_size
    }

    /// Links (`/dev/mapper/*`, `/dev/disk/by-*`) resolve to their target
    /// (`dm-0`, `sda1`), and an alias with no node (`/dev/root`)
    /// resolves through the mount point's device number in
    /// `/sys/dev/block`.
    fn device_name(&self, source: &str, mount: &str) -> Option<String> {
        use std::os::unix::fs::MetadataExt;
        let name_of = |path: &Path| path.file_name()?.to_str().map(str::to_string);
        if let Ok(path) = fs::canonicalize(source) {
            return name_of(&path);
        }
        let dev = fs::metadata(mount).ok()?.dev();
        let (major, minor) = (libc::major(dev), libc::minor(dev));
        let link = fs::read_link(self.path(&format!("/sys/dev/block/{major}:{minor}"))).ok()?;
        name_of(&link)
    }

    /// Capacity through `statvfs`. Used is what an unprivileged user
    /// cannot have: `f_frsize * (f_blocks - f_bavail)`.
    fn disk_usage(&self, mount: &str) -> Option<(u64, u64, f64)> {
        let path = std::ffi::CString::new(mount).ok()?;
        let mut st = unsafe { std::mem::zeroed::<libc::statvfs>() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
            return None;
        }
        let total = st.f_frsize * st.f_blocks;
        let used = total.saturating_sub(st.f_frsize * st.f_bavail);
        let share = if total > 0 {
            used as f64 / total as f64 * 100.0
        } else {
            0.0
        };
        Some((total, used, share))
    }

    fn user_name(&self, uid: u64) -> String {
        user_name(uid)
    }

    fn gpus(&self) -> Vec<Gpu> {
        crate::linux_gpu::collect()
    }
}

/// A directory name that is a plain number, as pids and tids are.
fn number(name: &std::ffi::OsStr) -> Option<u32> {
    let name = name.to_str()?;
    name.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| name.parse().ok())?
}

/// Sorted file names of one directory, empty when it is absent.
fn file_names(path: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(path) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The kernel's page size: 4 KiB on most hosts, 16 KiB or 64 KiB on
/// some arm64 kernels (audit F-26).
fn page_size() -> u64 {
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size > 0 { size as u64 } else { 4096 }
}

/// The name of `uid` from the password database, or the number when it
/// has none (a container's user, or no NSS).
fn user_name(uid: u64) -> String {
    let Ok(id) = libc::uid_t::try_from(uid) else {
        return uid.to_string();
    };
    let mut buffer = vec![0u8; 4096];
    loop {
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                id,
                &mut entry,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 4, 0);
            continue;
        }
        if rc != 0 || found.is_null() || entry.pw_name.is_null() {
            return uid.to_string();
        }
        let name = unsafe { std::ffi::CStr::from_ptr(entry.pw_name) };
        return match name.to_str() {
            Ok(name) if !name.is_empty() => name.to_string(),
            _ => uid.to_string(),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// A directory laid out like a host's root, `(path, bytes)`.
    fn fake_root(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("ztop-host-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let required: [(&str, &[u8]); 5] = [
            ("proc/stat", b"cpu0 1 0 1 8 0 0 0 0 0 0\nbtime 1000000\n"),
            (
                "proc/meminfo",
                b"MemTotal: 1048576 kB\nMemAvailable: 10 kB\n",
            ),
            ("proc/loadavg", b"0.10 0.20 0.30 1/42 4000\n"),
            ("proc/uptime", b"12.50 40.00\n"),
            ("proc/sys/kernel/hostname", b"host-a\n"),
        ];
        for (path, bytes) in required.iter().chain(files) {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(&path, bytes).expect("write");
        }
        root
    }

    fn sample(root: &Path) -> Sample {
        let mut collector = LinuxCollector {
            host: Host::at(root),
            assembler: Assembler::default(),
        };
        let sample = collector.sample();
        let _ = fs::remove_dir_all(root);
        sample.expect("a sample")
    }

    /// The collector itself reads the sensors now and then (decision
    /// 0103): sooner while somebody watches than while nobody does.
    #[test]
    fn sensors_are_older_while_nobody_watches() {
        let temp = "sys/class/hwmon/hwmon0/temp1_input";
        let root = fake_root("sensors", &[(temp, b"45000\n")]);
        let mut collector = LinuxCollector {
            host: Host::at(&root),
            ..LinuxCollector::default()
        };
        let start = Instant::now();
        let read = |collector: &mut LinuxCollector, after: Duration| {
            collector
                .assembler
                .sample(&collector.host, start + after)
                .expect("a sample")
                .sensors
                .temps[0]
                .celsius
                .value
        };
        let second = Duration::from_secs(1);
        assert_eq!(read(&mut collector, Duration::ZERO), 45.0);
        fs::write(root.join(temp), "60000\n").expect("write");
        assert_eq!(read(&mut collector, SENSORS_EVERY - second), 45.0);
        collector.want_processes_every(second);
        assert_eq!(read(&mut collector, SENSORS_EVERY), 45.0);
        assert_eq!(read(&mut collector, IDLE_SENSORS_EVERY - second), 45.0);
        collector.want_processes_every(Duration::ZERO);
        assert_eq!(read(&mut collector, IDLE_SENSORS_EVERY - second), 60.0);
        let _ = fs::remove_dir_all(root);
    }

    /// Regression (audit F-04): `stat`, `status` and `comm` were read as
    /// UTF-8, and all three carry the process name, so a name of invalid
    /// bytes failed every read: the process showed as `pid-N`, user `?`,
    /// state `?`, no CPU, no memory, no parent.
    #[test]
    fn a_name_with_invalid_utf8_keeps_its_owner_state_and_usage() {
        let name: &[u8] = b"\xff\xfehid";
        let stat = [
            b"4242 (",
            name,
            b") R 1 1 1 0 -1 4194560 0 0 0 0 150 50 0 0 20 0 1 0 100 4096000 125 1 1 1 0 0 0 0 \
              0 0 0 0 0 0 17 3 0 0 0 0 0\n",
        ]
        .concat();
        let status = [
            b"Name:\t",
            name,
            b"\nState:\tR (running)\nPPid:\t1\nUid:\t4000000\t0\t0\t0\nVmRSS:\t500 kB\n",
        ]
        .concat();
        let root = fake_root(
            "utf8",
            &[
                ("proc/4242/stat", &stat),
                ("proc/4242/status", &status),
                ("proc/4242/comm", &[name, b"\n"].concat()),
                ("proc/4242/cmdline", b"./\xff\xfehid\0--quiet\0"),
            ],
        );
        let sample = sample(&root);
        assert_eq!(sample.hostname, "host-a");
        let [row] = sample.processes.as_slice() else {
            panic!("one row");
        };
        assert_eq!(row.pid, 4242);
        assert!(row.name.ends_with("hid"), "{}", row.name);
        assert_eq!(row.state, "R");
        // A uid no password entry names stays a number.
        assert_eq!(row.user, "4000000");
        assert_eq!(row.parent, Some(1));
        assert_eq!(row.resident_bytes, 500 * 1024);
        assert_eq!(row.total_time_ns, Some(200 * 10_000_000));
        assert_eq!(
            row.command.as_deref(),
            Some("./\u{fffd}\u{fffd}hid --quiet")
        );
    }

    #[test]
    fn tasks_and_devices_are_listed_from_the_host() {
        let root = fake_root(
            "lists",
            &[
                ("proc/4400/comm", b"app\n"),
                ("proc/4400/task/4400/comm", b"app\n"),
                ("proc/4400/task/4401/comm", b"worker\n"),
                ("sys/class/hwmon/hwmon0/name", b"nvme\n"),
                ("sys/class/hwmon/hwmon0/temp1_input", b"49850\n"),
                ("sys/class/power_supply/BAT0/capacity", b"71\n"),
            ],
        );
        let sample = sample(&root);
        let pids: Vec<u32> = sample.processes.iter().map(|row| row.pid).collect();
        assert_eq!(pids, [4400, 4401]);
        assert_eq!(sample.sensors.temps[0].label, "nvme");
        assert_eq!(
            sample.sensors.battery.expect("a battery").percent.value,
            71.0
        );
    }

    #[test]
    fn a_host_without_a_required_file_is_an_error() {
        let root = fake_root("missing", &[]);
        fs::remove_file(root.join("proc/meminfo")).expect("remove");
        let result = LinuxCollector {
            host: Host::at(&root),
            assembler: Assembler::default(),
        }
        .sample();
        let _ = fs::remove_dir_all(&root);
        assert!(matches!(result, Err(CollectError::Io(_))));
    }

    /// The user column names the user (audit F-27).
    #[test]
    fn users_are_named() {
        assert_eq!(user_name(0), "root");
        assert_eq!(user_name(4_000_000), "4000000");
    }

    /// `/dev/root` is what some kernels call the root filesystem, with
    /// no such node: the mount point's device number names it instead.
    #[test]
    fn an_alias_without_a_node_is_named_by_its_device_number() {
        let root = fake_root("alias", &[]);
        let dev = fs::metadata(&root).expect("metadata").dev();
        let links = root.join("sys/dev/block");
        fs::create_dir_all(&links).expect("dir");
        std::os::unix::fs::symlink(
            "../../devices/pci0/block/sda/sda1",
            links.join(format!("{}:{}", libc::major(dev), libc::minor(dev))),
        )
        .expect("link");
        let mount = root.to_str().expect("utf-8").to_string();
        let name = Host::at(&root).device_name("/dev/ztop-no-such-node", &mount);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(name.as_deref(), Some("sda1"));
    }

    #[test]
    fn a_mount_that_is_gone_has_no_capacity() {
        let host = Host::at("/");
        assert!(
            host.disk_usage("/")
                .is_some_and(|(total, used, _)| used <= total)
        );
        assert_eq!(host.disk_usage("/no/such/mount/ztop"), None);
    }
}
