// SPDX-License-Identifier: MIT OR Apache-2.0
//! The one place a Linux [`Sample`] is put together (decision 0086).
//!
//! [`Assembler`] asks a [`Source`] for the text of each file, runs the
//! parsers over it, and works out rates against the previous sample. The
//! live collector hands it the running host and a replay hands it a
//! recorded fixture, so whatever one of them reads, the other does too.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use super::{
    PidData, PidIo, PidStat, USER_HZ, core_rates, counter_rate, detect_container, has_row,
    hwmon_file_is_read, io_rates, is_kernel_thread, memory_from, parse_cpuinfo_frequencies,
    parse_hwmon, parse_pid_cmdline, parse_pid_io, parse_pid_stat, parse_pid_statm,
    parse_pid_status, parse_power_supply, parse_pressure, parse_proc_diskstats, parse_proc_loadavg,
    parse_proc_loadavg_entities, parse_proc_meminfo, parse_proc_mounts_with, parse_proc_net_dev,
    parse_proc_stat, parse_proc_uptime, power_supply_file_is_read, process_row, system_text,
};
use crate::model::{
    AppleSilicon, Cpu, CpuTimes, Disk, Gpu, Metric, NetIf, Pressure, Process, Sample, Sensors, Unit,
};
use crate::power::Every;

/// The files of one `/sys/class` device: its directory name and the
/// `(file name, contents)` pairs that were asked for, sorted by name.
pub(crate) type DeviceFiles = (String, Vec<(String, String)>);

/// Where the text behind a Linux sample comes from.
///
/// Paths are the ones a running host uses (`/proc/stat`,
/// `/proc/42/status`), whatever the source keeps them as.
pub(crate) trait Source {
    /// What a source that cannot serve a sample fails with.
    type Error;

    /// The text of a file every Linux host has.
    fn required(&self, path: &'static str) -> Result<String, Self::Error>;

    /// The error for a required file whose text did not parse; `what`
    /// names what it holds.
    fn unparsed(&self, path: &'static str, what: &'static str) -> Self::Error;

    /// The text of a file a host may lack, or that may go away while it
    /// is read, as a process's files do. Bytes that are not UTF-8 are
    /// replaced: `stat`, `status` and `comm` all carry the process name,
    /// which may hold any bytes (audit F-04).
    fn optional(&self, path: &str) -> Result<Option<String>, Self::Error>;

    /// The process ids under `/proc`.
    fn pids(&self) -> Result<Vec<u32>, Self::Error>;

    /// The task ids under `/proc/<pid>/task`.
    fn tasks(&self, pid: u32) -> Vec<u32>;

    /// The devices of `/sys/class/<class>` in name order, each with the
    /// files `wanted` accepts by name. Only those may be opened: some
    /// hwmon drivers run a bus transaction on every read, and a
    /// directory holds many attributes the parsers never look at (audit
    /// M9).
    fn devices(
        &self,
        class: &str,
        wanted: fn(&str) -> bool,
    ) -> Result<Vec<DeviceFiles>, Self::Error>;

    /// When the text was read, in milliseconds since the Unix epoch.
    fn timestamp_ms(&self) -> Result<u64, Self::Error>;

    /// The name of the host the text describes.
    fn hostname(&self) -> Result<String, Self::Error>;

    /// The page size `statm` counts in.
    fn page_size(&self) -> u64;

    /// The kernel's name for the block device a `/proc/mounts` line
    /// mounts, or `None` to leave the line out.
    fn device_name(&self, source: &str, mount: &str) -> Option<String>;

    /// The total bytes, used bytes, and used share of the filesystem at
    /// `mount`, for a source that can ask.
    fn disk_usage(&self, mount: &str) -> Option<(u64, u64, f64)>;

    /// The name to show for a user id.
    fn user_name(&self, uid: u64) -> String;

    /// The discrete GPUs.
    fn gpus(&self) -> Vec<Gpu>;
}

/// Turns a [`Source`] into samples, keeping what rates need in between.
///
/// Process CPU percentages are measured between process scans: the
/// first sample reports 0.0 for every process, later samples the share
/// of wall time since the previous scan, like `htop`.
#[derive(Debug)]
pub(crate) struct Assembler {
    prev: Option<Prev>,
    /// The last process scan, for rates and for repeating the list
    /// between scans.
    scan: Option<Scan>,
    /// Read every task as a thread row; see `Collector::want_threads`.
    pub(crate) threads: bool,
    /// How old the last scan may be before a sample scans again.
    pub(crate) process_every: Duration,
    /// The last temperatures, fans, and battery, and how old they may be
    /// before a sample reads them again.
    pub(crate) sensors: Every<Sensors>,
    /// User names by uid, resolved once each.
    users: HashMap<u64, String>,
}

impl Default for Assembler {
    fn default() -> Self {
        Self {
            prev: None,
            scan: None,
            threads: true,
            process_every: Duration::ZERO,
            sensors: Every::new(Duration::ZERO),
            users: HashMap::new(),
        }
    }
}

/// One process scan: when it ran, its rows, and the per-pid counters
/// the next scan's rates start from.
#[derive(Debug)]
struct Scan {
    at: Instant,
    /// Whether this scan read thread rows.
    threads: bool,
    rows: Vec<Process>,
    kernel_threads: usize,
    pids: HashMap<u32, PidStat>,
    ios: HashMap<u32, PidIo>,
}

/// State from the previous sample needed for rates.
#[derive(Debug)]
struct Prev {
    at: Instant,
    cores: Vec<CpuTimes>,
    /// Core numbers offline in the previous sample.
    offline: Vec<usize>,
    /// Per-device byte counters keyed by device name.
    disks: HashMap<String, (u64, u64)>,
    /// Per-interface byte counters keyed by interface name.
    net: HashMap<String, (u64, u64)>,
}

impl Assembler {
    /// One sample of `source`, read at `now`.
    pub(crate) fn sample<S: Source>(
        &mut self,
        source: &S,
        now: Instant,
    ) -> Result<Sample, S::Error> {
        let timestamp_ms = source.timestamp_ms()?;
        let hostname = source.hostname()?;

        let stat = parsed(source, "/proc/stat", "CPU times", parse_proc_stat)?;
        let meminfo = parsed(source, "/proc/meminfo", "memory", parse_proc_meminfo)?;
        let (load_avg, entities) = parsed(source, "/proc/loadavg", "load averages", |text| {
            Some((parse_proc_loadavg(text)?, parse_proc_loadavg_entities(text)))
        })?;
        let uptime = parsed(source, "/proc/uptime", "uptime", parse_proc_uptime)?;

        let secs = self
            .prev
            .as_ref()
            .map(|prev| now.duration_since(prev.at).as_secs_f64());
        let (busy_percent, state_percent) = match (self.prev.as_ref(), secs) {
            (Some(prev), Some(secs)) => {
                core_rates(&stat.cores, &stat.offline, &prev.cores, &prev.offline, secs)
            }
            _ => (
                vec![0.0; stat.cores.len()],
                vec![CpuTimes::default(); stat.cores.len()],
            ),
        };
        let disks = self.disks(source, secs)?;
        let net = self.net(source, secs)?;
        let sensors = self.sensors.try_get(now, || sensors(source))?;

        // The process list: scanned afresh unless the last scan is
        // younger than the interval asked for, in which case its rows
        // are repeated (audit F-28).
        if !self.scan_is_fresh(now) {
            self.scan = Some(self.scan_processes(source, now, meminfo.total, stat.btime)?);
        }
        let (processes, kernel_threads) = self
            .scan
            .as_ref()
            .map(|scan| (scan.rows.clone(), scan.kernel_threads))
            .unwrap_or_default();

        self.prev = Some(Prev {
            at: now,
            cores: stat.cores.clone(),
            offline: stat.offline.clone(),
            disks: disks
                .iter()
                .map(|disk| (disk.name.clone(), (disk.read_bytes, disk.write_bytes)))
                .collect(),
            net: net
                .iter()
                .map(|iface| (iface.name.clone(), (iface.rx_bytes, iface.tx_bytes)))
                .collect(),
        });

        Ok(Sample {
            timestamp_ms,
            hostname,
            system: system_text(
                &source
                    .optional("/proc/sys/kernel/osrelease")?
                    .unwrap_or_default(),
            ),
            cpu: Cpu {
                busy_percent,
                state_percent,
                cores: stat.cores,
                frequency_mhz: parse_cpuinfo_frequencies(
                    &source.optional("/proc/cpuinfo")?.unwrap_or_default(),
                ),
                offline: stat.offline,
            },
            memory: memory_from(meminfo),
            load_avg,
            uptime: Metric::available(uptime, Unit::Seconds),
            threads: match entities {
                Some((_, total)) => Metric::available(total as f64, Unit::Count),
                None => Metric::unavailable(Unit::Count),
            },
            kernel_threads: Metric::available(kernel_threads as f64, Unit::Count),
            processes,
            disks,
            net,
            sensors,
            pressure: pressure(source)?,
            apple_silicon: AppleSilicon::default(),
            gpus: source.gpus(),
        })
    }

    /// The block devices, with rates since the previous sample and the
    /// capacity of those that are mounted.
    fn disks<S: Source>(&self, source: &S, secs: Option<f64>) -> Result<Vec<Disk>, S::Error> {
        let Some(text) = source.optional("/proc/diskstats")? else {
            return Ok(Vec::new());
        };
        let mounts = source.optional("/proc/mounts")?.unwrap_or_default();
        let mounts =
            parse_proc_mounts_with(&mounts, |device, mount| source.device_name(device, mount));
        let mut disks = parse_proc_diskstats(&text, &mounts);
        for disk in &mut disks {
            let previous = self
                .prev
                .as_ref()
                .and_then(|prev| prev.disks.get(&disk.name));
            disk.read_rate = counter_rate(disk.read_bytes, previous.map(|(read, _)| *read), secs);
            disk.write_rate =
                counter_rate(disk.write_bytes, previous.map(|(_, write)| *write), secs);
            if !disk.mount.is_empty()
                && let Some((total, used, share)) = source.disk_usage(&disk.mount)
            {
                disk.total_bytes = total;
                disk.used_bytes = used;
                disk.usage_pct = share;
            }
        }
        Ok(disks)
    }

    /// The network interfaces, with rates since the previous sample.
    fn net<S: Source>(&self, source: &S, secs: Option<f64>) -> Result<Vec<NetIf>, S::Error> {
        let mut net = source
            .optional("/proc/net/dev")?
            .as_deref()
            .map(parse_proc_net_dev)
            .unwrap_or_default();
        for iface in &mut net {
            let previous = self
                .prev
                .as_ref()
                .and_then(|prev| prev.net.get(&iface.name));
            iface.rx_rate = counter_rate(iface.rx_bytes, previous.map(|(rx, _)| *rx), secs);
            iface.tx_rate = counter_rate(iface.tx_bytes, previous.map(|(_, tx)| *tx), secs);
        }
        Ok(net)
    }

    /// Whether the last scan may stand in for a new one at `now`: it
    /// read what is wanted now and is younger than the interval asked
    /// for.
    fn scan_is_fresh(&self, now: Instant) -> bool {
        self.scan.as_ref().is_some_and(|scan| {
            scan.threads == self.threads
                && !self.process_every.is_zero()
                && now.duration_since(scan.at) < self.process_every
        })
    }

    /// Read every process (and, with `threads`, every task) into rows,
    /// with CPU and I/O rates since the previous scan.
    fn scan_processes<S: Source>(
        &mut self,
        source: &S,
        now: Instant,
        total_mem_bytes: u64,
        btime: Option<u64>,
    ) -> Result<Scan, S::Error> {
        let pids = read_pids(source, self.threads)?;
        let previous = self.scan.as_ref();
        let secs = previous.map(|scan| now.duration_since(scan.at).as_secs_f64());
        let mut rows: Vec<Process> = Vec::new();
        let mut kernel_threads = 0;
        for (pid, data) in &pids {
            // A process that exited during the scan leaves an entry
            // with nothing readable: no row for it (audit F-25).
            if !has_row(data) {
                continue;
            }
            let cpu_percent = match (previous, data.stat.as_ref(), secs) {
                (Some(previous), Some(current), Some(secs)) if secs > 0.0 => {
                    let ticks = previous.pids.get(pid).map_or(0, |old| {
                        current
                            .utime_jiffies
                            .saturating_sub(old.utime_jiffies)
                            .saturating_add(current.stime_jiffies.saturating_sub(old.stime_jiffies))
                    });
                    ticks as f64 / USER_HZ / secs * 100.0
                }
                _ => 0.0,
            };
            let mut row = process_row(*pid, data, total_mem_bytes, cpu_percent, btime);
            if let Some(uid) = data.status.as_ref().and_then(|status| status.uid) {
                row.user = self
                    .users
                    .entry(uid)
                    .or_insert_with(|| source.user_name(uid))
                    .clone();
            }
            (row.io.read_rate, row.io.write_rate) = io_rates(
                data.io,
                previous.and_then(|scan| scan.ios.get(pid)).copied(),
                secs,
            );
            if is_kernel_thread(*pid, data) {
                kernel_threads += 1;
            }
            rows.push(row);
        }
        Ok(Scan {
            at: now,
            threads: self.threads,
            rows,
            kernel_threads,
            pids: pids
                .iter()
                .filter_map(|(pid, data)| data.stat.map(|stat| (*pid, stat)))
                .collect(),
            ios: pids
                .iter()
                .filter_map(|(pid, data)| data.io.map(|io| (*pid, io)))
                .collect(),
        })
    }
}

/// A required file, parsed.
fn parsed<S: Source, T>(
    source: &S,
    path: &'static str,
    what: &'static str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<T, S::Error> {
    parse(&source.required(path)?).ok_or_else(|| source.unparsed(path, what))
}

/// The files of every process, and with `threads` of every task, keyed
/// by pid or tid.
fn read_pids<S: Source>(source: &S, threads: bool) -> Result<BTreeMap<u32, PidData>, S::Error> {
    let page_size = source.page_size();
    let mut pids: BTreeMap<u32, PidData> = BTreeMap::new();
    for pid in source.pids()? {
        let file = |name: &str| source.optional(&format!("/proc/{pid}/{name}"));
        let data = pids.entry(pid).or_default();
        data.stat = file("stat")?.and_then(|text| parse_pid_stat(&text));
        data.status = file("status")?.map(|text| parse_pid_status(&text));
        data.comm = file("comm")?;
        data.command = file("cmdline")?.and_then(|text| parse_pid_cmdline(&text));
        data.io = file("io")?.and_then(|text| parse_pid_io(&text));
        data.statm = file("statm")?.and_then(|text| parse_pid_statm(&text, page_size));
        // Container membership: the tasks of a process share its cgroup,
        // so the group's value is copied onto the thread rows below
        // rather than read again per task.
        data.cgroup = file("cgroup")?.and_then(|text| detect_container(&text));
        if !threads {
            continue;
        }
        let container = data.cgroup.clone();
        // Thread rows: every task except the leader (the process's own
        // row) becomes a row of its own, keyed by tid; the group travels
        // in `tgid` because a task's `PPid` is the process's parent, not
        // the group.
        for tid in source.tasks(pid) {
            if tid == pid {
                continue;
            }
            let file = |name: &str| source.optional(&format!("/proc/{pid}/task/{tid}/{name}"));
            let thread = pids.entry(tid).or_default();
            thread.is_thread = true;
            thread.tgid = Some(pid);
            thread.cgroup = container.clone();
            thread.stat = file("stat")?.and_then(|text| parse_pid_stat(&text));
            thread.status = file("status")?.map(|text| parse_pid_status(&text));
            thread.comm = file("comm")?;
        }
    }
    Ok(pids)
}

/// Pressure stall information: all three files must read and parse. One
/// missing (a kernel without PSI, or PSI disabled) hides the meters
/// rather than showing half a picture.
fn pressure<S: Source>(source: &S) -> Result<Option<Pressure>, S::Error> {
    let read = |path: &str| -> Result<_, S::Error> {
        Ok(source.optional(path)?.as_deref().and_then(parse_pressure))
    };
    Ok(
        match (
            read("/proc/pressure/cpu")?,
            read("/proc/pressure/memory")?,
            read("/proc/pressure/io")?,
        ) {
            (Some(cpu), Some(memory), Some(io)) => Some(Pressure { cpu, memory, io }),
            _ => None,
        },
    )
}

/// Temperatures and fans of every hwmon chip, and the first battery.
fn sensors<S: Source>(source: &S) -> Result<Sensors, S::Error> {
    let mut temps = Vec::new();
    let mut fans = Vec::new();
    for (chip, files) in source.devices("hwmon", hwmon_file_is_read)? {
        let (mut chip_temps, mut chip_fans) = parse_hwmon(&chip, &files);
        temps.append(&mut chip_temps);
        fans.append(&mut chip_fans);
    }
    let battery = source
        .devices("power_supply", power_supply_file_is_read)?
        .iter()
        .find_map(|(_, files)| parse_power_supply(files));
    Ok(Sensors {
        temps,
        fans,
        battery,
        // No unprivileged GPU or system power source is wired up on
        // Linux yet; hwmon power inputs are future work.
        gpu_watts: Metric::unavailable(Unit::Watts),
        system_watts: Metric::unavailable(Unit::Watts),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A host held in memory: files by path, and every path asked for.
    #[derive(Debug, Default, Clone)]
    pub(crate) struct FakeHost {
        files: BTreeMap<String, String>,
        pub(crate) asked: RefCell<Vec<String>>,
    }

    impl FakeHost {
        /// A host with the required files and nothing else.
        pub(crate) fn new() -> Self {
            Self::default()
                .with(
                    "/proc/stat",
                    "cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 100 0 100 800 0 0 0 0 0 0\nbtime 1000000\n",
                )
                .with(
                    "/proc/meminfo",
                    "MemTotal: 1048576 kB\nMemFree: 1000 kB\nMemAvailable: 524288 kB\n",
                )
                .with("/proc/loadavg", "0.10 0.20 0.30 1/42 4000\n")
                .with("/proc/uptime", "12.50 40.00\n")
        }

        pub(crate) fn with(mut self, path: &str, text: impl Into<String>) -> Self {
            self.files.insert(path.to_string(), text.into());
            self
        }

        fn without(mut self, path: &str) -> Self {
            self.files.remove(path);
            self
        }

        /// The numeric names directly under `dir`.
        fn ids(&self, dir: &str) -> Vec<u32> {
            let mut ids: Vec<u32> = self
                .files
                .keys()
                .filter_map(|path| path.strip_prefix(dir)?.split('/').next()?.parse().ok())
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        }
    }

    impl Source for FakeHost {
        type Error = String;

        fn required(&self, path: &'static str) -> Result<String, String> {
            self.optional(path)?.ok_or_else(|| format!("no {path}"))
        }

        fn unparsed(&self, path: &'static str, what: &'static str) -> String {
            format!("{path} holds no {what}")
        }

        fn optional(&self, path: &str) -> Result<Option<String>, String> {
            self.asked.borrow_mut().push(path.to_string());
            Ok(self.files.get(path).cloned())
        }

        fn pids(&self) -> Result<Vec<u32>, String> {
            Ok(self.ids("/proc/"))
        }

        fn tasks(&self, pid: u32) -> Vec<u32> {
            self.ids(&format!("/proc/{pid}/task/"))
        }

        fn devices(
            &self,
            class: &str,
            wanted: fn(&str) -> bool,
        ) -> Result<Vec<DeviceFiles>, String> {
            let mut devices: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
            for (path, text) in &self.files {
                let Some((device, file)) = path
                    .strip_prefix(&format!("/sys/class/{class}/"))
                    .and_then(|rest| rest.split_once('/'))
                else {
                    continue;
                };
                let files = devices.entry(device.to_string()).or_default();
                if wanted(file) {
                    self.asked.borrow_mut().push(path.clone());
                    files.push((file.to_string(), text.clone()));
                }
            }
            Ok(devices.into_iter().collect())
        }

        fn timestamp_ms(&self) -> Result<u64, String> {
            Ok(1_700_000_000_000)
        }

        fn hostname(&self) -> Result<String, String> {
            Ok("host-a".to_string())
        }

        fn page_size(&self) -> u64 {
            16 * 1024
        }

        fn device_name(&self, source: &str, _mount: &str) -> Option<String> {
            source.strip_prefix("/dev/").map(str::to_string)
        }

        fn disk_usage(&self, mount: &str) -> Option<(u64, u64, f64)> {
            (mount == "/").then_some((1000, 250, 25.0))
        }

        fn user_name(&self, uid: u64) -> String {
            format!("user-{uid}")
        }

        fn gpus(&self) -> Vec<Gpu> {
            Vec::new()
        }
    }

    /// A `stat` line with the given flags and CPU jiffies.
    fn stat_line(pid: u32, comm: &str, flags: u64, utime: u64, stime: u64) -> String {
        format!(
            "{pid} ({comm}) R 1 {pid} {pid} 0 -1 {flags} 0 0 0 0 {utime} {stime} 0 0 20 0 1 0 \
             100 4096000 125 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n"
        )
    }

    fn status_text(name: &str, uid: u32) -> String {
        format!(
            "Name:\t{name}\nState:\tR (running)\nPPid:\t1\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n\
             VmSize:\t    1000 kB\nVmRSS:\t     500 kB\nThreads:\t2\n"
        )
    }

    /// A process with a `stat` and a `status`.
    fn process(host: FakeHost, pid: u32, name: &str, flags: u64, jiffies: u64) -> FakeHost {
        host.with(
            &format!("/proc/{pid}/stat"),
            stat_line(pid, name, flags, jiffies, 0),
        )
        .with(&format!("/proc/{pid}/status"), status_text(name, 7))
    }

    fn pids(sample: &Sample) -> Vec<u32> {
        sample.processes.iter().map(|row| row.pid).collect()
    }

    /// A process with every file filled in, as one row: each file the
    /// scan reads lands in the sample whatever the source is.
    #[test]
    fn a_process_row_carries_every_file() {
        let id = "0123456789abcdef".repeat(4);
        let host = process(FakeHost::new(), 42, "app", 0, 30)
            .with("/proc/42/comm", "app\n")
            .with("/proc/42/cmdline", "app\0--quiet\0")
            .with("/proc/42/io", "read_bytes: 4096\nwrite_bytes: 512\n")
            .with("/proc/42/statm", "1000 125 3 1 0 1 0\n")
            .with("/proc/42/cgroup", format!("0::/docker/{id}\n"));
        let sample = Assembler::default()
            .sample(&host, Instant::now())
            .expect("a sample");
        let [row] = sample.processes.as_slice() else {
            panic!("one row, got {:?}", pids(&sample));
        };
        assert_eq!(row.name, "app");
        assert_eq!(row.user, "user-7");
        assert_eq!(row.command.as_deref(), Some("app --quiet"));
        assert_eq!(row.shared_bytes, Some(3 * 16 * 1024), "in the host's pages");
        assert_eq!(row.io.read_bytes, Some(4096));
        assert_eq!(row.total_time_ns, Some(300_000_000));
        let container = row.container.as_ref().expect("a container");
        assert_eq!(container.runtime, "docker");
        assert_eq!(container.id, "0123456789ab");
        assert_eq!(sample.hostname, "host-a");
        assert_eq!(sample.threads, Metric::available(42.0, Unit::Count));
    }

    /// Every rate, worked by hand over two samples two seconds apart.
    #[test]
    fn rates_come_from_the_previous_sample() {
        let disk =
            |read: u64, write: u64| format!("8 0 vda 1 0 {read} 0 1 0 {write} 0 0 0 0 0 0 0 0\n");
        let net = |rx: u64, tx: u64| {
            format!("Inter-|\n face |\n eth0: {rx} 1 0 0 0 0 0 0 {tx} 1 0 0 0 0 0 0\n")
        };
        let first = process(FakeHost::new(), 42, "app", 0, 100)
            .with("/proc/42/io", "read_bytes: 1000\nwrite_bytes: 0\n")
            .with("/proc/diskstats", disk(10, 20))
            .with("/proc/mounts", "/dev/vda / ext4 rw 0 0\n")
            .with("/proc/net/dev", net(1000, 2000));
        let second = process(FakeHost::new(), 42, "app", 0, 150)
            .with(
                "/proc/stat",
                "cpu0 150 0 100 950 0 0 0 0 0 0\nbtime 1000000\n",
            )
            .with("/proc/42/io", "read_bytes: 5000\nwrite_bytes: 0\n")
            .with("/proc/diskstats", disk(14, 20))
            .with("/proc/mounts", "/dev/vda / ext4 rw 0 0\n")
            .with("/proc/net/dev", net(3000, 2000));
        let mut assembler = Assembler::default();
        let start = Instant::now();
        let before = assembler.sample(&first, start).expect("first");
        assert_eq!(before.cpu.busy_percent, [0.0]);
        assert_eq!(before.processes[0].cpu_percent, 0.0);
        assert_eq!(before.disks[0].read_rate, None);
        assert_eq!(before.net[0].rx_rate, None);

        let after = assembler
            .sample(&second, start + Duration::from_secs(2))
            .expect("second");
        // 50 busy jiffies of 200.
        assert_eq!(after.cpu.busy_percent, [25.0]);
        assert_eq!(after.cpu.state_percent[0].user, 25.0);
        // 50 jiffies are half a second of two.
        assert_eq!(after.processes[0].cpu_percent, 25.0);
        assert_eq!(after.processes[0].io.read_rate, Some(2000.0));
        assert_eq!(after.processes[0].io.write_rate, Some(0.0));
        assert_eq!(after.disks[0].read_rate, Some(1024.0));
        assert_eq!(after.disks[0].write_rate, Some(0.0));
        assert_eq!(after.disks[0].total_bytes, 1000);
        assert_eq!(after.disks[0].usage_pct, 25.0);
        assert_eq!(after.net[0].rx_rate, Some(1000.0));
        assert_eq!(after.net[0].tx_rate, Some(0.0));
    }

    #[test]
    fn sensors_and_the_battery_reach_the_sample() {
        let host = FakeHost::new()
            .with("/sys/class/hwmon/hwmon0/name", "coretemp\n")
            .with("/sys/class/hwmon/hwmon0/temp1_input", "45000\n")
            .with("/sys/class/hwmon/hwmon1/name", "nct\n")
            .with("/sys/class/hwmon/hwmon1/fan1_input", "1200\n")
            .with("/sys/class/power_supply/AC/online", "1\n")
            .with("/sys/class/power_supply/BAT0/capacity", "80\n");
        let sensors = Assembler::default()
            .sample(&host, Instant::now())
            .expect("a sample")
            .sensors;
        assert_eq!(sensors.temps[0].label, "coretemp");
        assert_eq!(sensors.temps[0].celsius.value, 45.0);
        assert_eq!(sensors.fans[0].rpm.value, 1200.0);
        assert_eq!(sensors.battery.expect("a battery").percent.value, 80.0);
    }

    /// Regression (decision 0103): every sample read every sensor file,
    /// which is slow on a machine with many of them. They are read once
    /// per interval, and the last readings stand in between.
    #[test]
    fn sensors_are_read_once_per_interval() {
        let temp = "/sys/class/hwmon/hwmon0/temp1_input";
        let capacity = "/sys/class/power_supply/BAT0/capacity";
        let mut host = FakeHost::new()
            .with("/sys/class/hwmon/hwmon0/name", "chip\n")
            .with(temp, "45000\n")
            .with(capacity, "80\n");
        let start = Instant::now();
        let mut assembler = Assembler::default();
        // What a sample shows, and how many sensor files it opened.
        let read = |assembler: &mut Assembler, host: &FakeHost, after: u64| {
            host.asked.borrow_mut().clear();
            let sensors = assembler
                .sample(host, start + Duration::from_secs(after))
                .expect("a sample")
                .sensors;
            let opened = host
                .asked
                .borrow()
                .iter()
                .filter(|path| path.starts_with("/sys/class/"))
                .count();
            (
                sensors.temps[0].celsius.value,
                sensors.battery.expect("a battery").percent.value,
                opened,
            )
        };
        assert_eq!(read(&mut assembler, &host, 0), (45.0, 80.0, 3));
        assert_eq!(
            read(&mut assembler, &host, 1),
            (45.0, 80.0, 3),
            "every sample by default, as a replay needs"
        );
        assembler.sensors.set_every(Duration::from_secs(30));
        host = host.with(temp, "60000\n").with(capacity, "79\n");
        for after in 2..31 {
            assert_eq!(read(&mut assembler, &host, after), (45.0, 80.0, 0));
        }
        assert_eq!(read(&mut assembler, &host, 31), (60.0, 79.0, 3));
        // Somebody starts to watch: the readings may not be as old.
        host = host.with(temp, "70000\n");
        assert_eq!(read(&mut assembler, &host, 40), (60.0, 79.0, 0));
        assembler.sensors.set_every(Duration::from_secs(5));
        assert_eq!(read(&mut assembler, &host, 41), (70.0, 79.0, 3));
    }

    #[test]
    fn pressure_needs_all_three_files() {
        let line = "some avg10=1.00 avg60=2.00 avg300=3.00 total=4\n";
        let host = FakeHost::new()
            .with("/proc/pressure/cpu", line)
            .with("/proc/pressure/memory", line)
            .with("/proc/pressure/io", line);
        let read = |host: &FakeHost| {
            Assembler::default()
                .sample(host, Instant::now())
                .expect("a sample")
                .pressure
        };
        assert!(read(&host).is_some());
        assert!(read(&host.without("/proc/pressure/io")).is_none());
    }

    #[test]
    fn a_required_file_must_be_there_and_parse() {
        let sample = |host: FakeHost| Assembler::default().sample(&host, Instant::now());
        for path in [
            "/proc/stat",
            "/proc/meminfo",
            "/proc/loadavg",
            "/proc/uptime",
        ] {
            let missing = sample(FakeHost::new().without(path)).expect_err("missing");
            assert_eq!(missing, format!("no {path}"));
            let bad = sample(FakeHost::new().with(path, "?")).expect_err("unparsed");
            assert!(bad.starts_with(&format!("{path} holds no ")), "{bad}");
        }
    }

    /// Regression (audit F-25): a process that exited during the scan,
    /// its directory listed but nothing in it readable, left a ghost row
    /// in the live list.
    #[test]
    fn a_process_that_exits_mid_scan_leaves_no_row() {
        let host = process(FakeHost::new(), 4300, "alive", 0, 1).with("/proc/4301/.gone", "");
        let sample = Assembler::default()
            .sample(&host, Instant::now())
            .expect("a sample");
        assert_eq!(pids(&sample), [4300]);
    }

    /// Thread rows are read only while they are wanted (audit F-03,
    /// F-28), and carry their group's pid and container.
    #[test]
    fn thread_rows_are_read_only_while_wanted() {
        let host = process(FakeHost::new(), 4400, "app", 0, 1)
            .with("/proc/4400/cgroup", "0::/lxc/box\n")
            .with("/proc/4400/task/4400/stat", stat_line(4400, "app", 0, 1, 1))
            .with(
                "/proc/4400/task/4401/stat",
                stat_line(4401, "worker", 0, 1, 1),
            )
            .with("/proc/4400/task/4401/status", status_text("worker", 0));
        let mut assembler = Assembler::default();
        let with = assembler.sample(&host, Instant::now()).expect("a sample");
        assert_eq!(pids(&with), [4400, 4401]);
        let thread = &with.processes[1];
        assert!(thread.is_thread);
        assert_eq!(thread.parent, Some(4400));
        assert_eq!(thread.container, with.processes[0].container);
        assert!(thread.container.is_some());

        assembler.threads = false;
        host.asked.borrow_mut().clear();
        let without = assembler.sample(&host, Instant::now()).expect("a sample");
        assert_eq!(pids(&without), [4400]);
        assert!(
            !host.asked.borrow().iter().any(|path| path.contains("task")),
            "no task file is opened while nobody wants thread rows"
        );
    }

    /// The kernel names its own threads by a flag, so pid 1 and a
    /// container's first process (parent 0) are not counted as kernel
    /// threads (audit F-24).
    #[test]
    fn kernel_threads_are_found_by_their_flag() {
        let host = process(FakeHost::new(), 1, "init", 0x0040_0100, 1);
        let host = process(host, 2, "kthreadd", 0x0020_8040, 0);
        let host = process(host, 9, "kworker/0:1", 0x0420_8060, 0);
        let sample = Assembler::default()
            .sample(&host, Instant::now())
            .expect("a sample");
        let kernel: Vec<u32> = sample
            .processes
            .iter()
            .filter(|row| row.kernel_thread)
            .map(|row| row.pid)
            .collect();
        assert_eq!(kernel, [2, 9]);
        assert_eq!(sample.kernel_threads, Metric::available(2.0, Unit::Count));
    }

    /// While nobody reads the list the agent asks for it every few
    /// seconds; in between, the last scan stands in (audit F-28).
    #[test]
    fn a_young_scan_stands_in_only_when_allowed() {
        let one = process(FakeHost::new(), 4500, "app", 0, 1);
        let two = process(one.clone(), 4501, "new", 0, 1);
        let start = Instant::now();
        let mut assembler = Assembler::default();
        let read = |assembler: &mut Assembler, host: &FakeHost, after: u64| {
            pids(
                &assembler
                    .sample(host, start + Duration::from_secs(after))
                    .expect("a sample"),
            )
        };
        assert_eq!(read(&mut assembler, &one, 0), [4500]);
        assert_eq!(
            read(&mut assembler, &two, 1),
            [4500, 4501],
            "every sample scans by default"
        );
        assembler.process_every = Duration::from_secs(5);
        assert_eq!(read(&mut assembler, &one, 2), [4500, 4501], "repeated");
        assert_eq!(read(&mut assembler, &one, 7), [4500], "too old to repeat");
        assembler.threads = false;
        assert_eq!(
            read(&mut assembler, &two, 8),
            [4500, 4501],
            "a scan with thread rows does not stand in for one without"
        );
    }
}
