// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Linux collector: text parsers, one assembler, and two sources.
//!
//! - The parsers in this module are pure functions over the verbatim text
//!   of one file (decision 0007), so they run and are tested identically
//!   on every machine: the tests at the bottom cover edge cases with short
//!   synthetic texts, and `crates/core/tests/linux_fixtures.rs` pins every
//!   parsed field against the recorded fixtures under `tests/fixtures/`.
//! - `assemble` builds a sample from whatever source it is given
//!   (decision 0086).
//! - `live` is the running host, built on Linux only; `replay` is a
//!   recorded fixture, on every platform.
//!
//! Reading notes:
//! - CPU times arrive in jiffies and are converted with [`USER_HZ`], the
//!   fixed kernel/user ABI rate of 100 ticks per second.
//! - [`Memory::used`] is `MemTotal - MemAvailable`, the memory a running
//!   system cannot give back without swapping; [`Memory::free`] stays the
//!   literal `MemFree` value. Memory values are recorded in KiB by the
//!   kernel and converted to bytes here.
//! - The process user is the uid from `status`. The live source names it
//!   from the password database, which the fixtures do not record, so a
//!   replay shows the number.
//! - Per-core frequencies are not read: `/proc/cpuinfo` carries them only
//!   on some kernels; a block without a `cpu MHz` line reports
//!   unavailable.
//! - The first sample of a live collector cannot know an interval, so
//!   process CPU percentages start at 0.0 and later samples report the
//!   share of wall time since the previous sample, like `htop`.

use crate::fixture::FixtureError;
use crate::model::{
    Battery, BatteryState, Container, CpuTimes, Disk, Fan, Memory, Metric, NetIf, Process,
    ProcessIo, Psi, PsiAvg, TempSensor, Unit, core_percents,
};

/// Jiffies per second: the fixed `USER_HZ` of the kernel/user ABI.
const USER_HZ: f64 = 100.0;

/// Parsed `/proc/stat`: one [`CpuTimes`] per core, indexed by core number,
/// plus the boot time (`btime`) when the line is present.
#[derive(Debug, Clone, Default)]
pub struct ProcStat {
    pub(crate) cores: Vec<CpuTimes>,
    /// Core numbers below the highest listed one that `/proc/stat` did
    /// not list: offline CPUs. Their `cores` entries are zeros.
    pub(crate) offline: Vec<usize>,
    /// Boot time in Unix seconds; `None` when the `btime` line is
    /// missing, which turns every start time unavailable.
    pub(crate) btime: Option<u64>,
}

/// The highest core number `/proc/stat` may name: a line past it is a
/// corrupt source, not a machine.
const MAX_CORE_NUMBER: usize = 1 << 16;

/// Parses `/proc/stat` into per-core CPU times.
///
/// The kernel lists only online CPUs, so core numbers can have gaps
/// (SMT turned off at runtime, a hot-unplugged vCPU). Cores keep their
/// numbers: a missing core below the highest listed one is reported in
/// `offline` with zeroed times. Returns `None` when the text has no core
/// lines, when a core line does not parse, or when a core number repeats
/// or is absurdly large: a collector must not silently drop part of a
/// source. The aggregate `cpu` line and
/// every non-CPU line are ignored; the aggregate's kernel-side accounting
/// does not reliably equal the sum of the cores, so the collector only
/// reports per-core times.
pub fn parse_proc_stat(text: &str) -> Option<ProcStat> {
    let mut cores: Vec<(usize, CpuTimes)> = Vec::new();
    let mut btime = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            btime = rest.trim().parse().ok();
            continue;
        }
        let Some(rest) = line.strip_prefix("cpu") else {
            continue;
        };
        if rest.starts_with([' ', '\t']) {
            continue; // the aggregate `cpu` line
        }
        let (index, fields) = rest.split_once(' ')?;
        if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let index: usize = index.parse().ok()?;
        let times = parse_cpu_fields(fields)?;
        cores.push((index, times));
    }
    if cores.is_empty() {
        return None;
    }
    cores.sort_by_key(|(index, _)| *index);
    if cores.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    let highest = cores.last().map(|(index, _)| *index)?;
    if highest > MAX_CORE_NUMBER {
        return None;
    }
    let mut by_number = vec![None; highest + 1];
    for (index, times) in cores {
        by_number[index] = Some(times);
    }
    let offline = by_number
        .iter()
        .enumerate()
        .filter(|(_, times)| times.is_none())
        .map(|(index, _)| index)
        .collect();
    Some(ProcStat {
        cores: by_number
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect(),
        offline,
        btime,
    })
}

/// Per-core busy and per-state shares for the live sampler, with a core
/// that is offline now or was offline in the previous sample reporting
/// zeros: counters accumulated since boot are not an interval.
pub(crate) fn core_rates(
    current: &[CpuTimes],
    current_offline: &[usize],
    previous: &[CpuTimes],
    previous_offline: &[usize],
    interval_secs: f64,
) -> (Vec<f64>, Vec<CpuTimes>) {
    let mut busy = core_percents(current, previous, interval_secs);
    let mut states = crate::model::core_state_percents(current, previous, interval_secs);
    for index in current_offline.iter().chain(previous_offline) {
        if let Some(value) = busy.get_mut(*index) {
            *value = 0.0;
        }
        if let Some(value) = states.get_mut(*index) {
            *value = CpuTimes::default();
        }
    }
    (busy, states)
}

/// Parses the nine tick fields of one `cpuN` line, converting to seconds.
fn parse_cpu_fields(fields: &str) -> Option<CpuTimes> {
    let mut next = fields.split_whitespace();
    let mut tick = || next.next()?.parse::<f64>().ok();
    let user = tick()? / USER_HZ;
    let nice = tick()? / USER_HZ;
    let system = tick()? / USER_HZ;
    let idle = tick()? / USER_HZ;
    let io_wait = tick()? / USER_HZ;
    let irq = tick()? / USER_HZ;
    let soft_irq = tick()? / USER_HZ;
    let steal = tick()? / USER_HZ;
    let guest = tick()? / USER_HZ;
    Some(CpuTimes {
        user,
        nice,
        system,
        idle,
        io_wait,
        irq,
        soft_irq,
        steal,
        guest,
    })
}

/// Parsed `/proc/meminfo`, in bytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcMem {
    pub(crate) total: u64,
    pub(crate) available: u64,
    pub(crate) free: Option<u64>,
    pub(crate) buffers: Option<u64>,
    pub(crate) shared: Option<u64>,
    pub(crate) cache: Option<u64>,
    pub(crate) swap_total: u64,
    pub(crate) swap_free: u64,
}

/// Parses `/proc/meminfo`.
///
/// `MemTotal` is required; `MemAvailable` falls back to `MemFree` on old
/// kernels that do not report it.
pub fn parse_proc_meminfo(text: &str) -> Option<ProcMem> {
    let mut mem = ProcMem::default();
    let mut seen_total = false;
    let mut seen_available = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Some(number) = value.split_whitespace().next() else {
            continue;
        };
        let Ok(kib) = number.parse::<u64>() else {
            continue;
        };
        let bytes = kib.saturating_mul(1024);
        match key.trim() {
            "MemTotal" => {
                mem.total = bytes;
                seen_total = true;
            }
            "MemAvailable" => {
                mem.available = bytes;
                seen_available = true;
            }
            "MemFree" => mem.free = Some(bytes),
            "Buffers" => mem.buffers = Some(bytes),
            "Shmem" => mem.shared = Some(bytes),
            "Cached" => mem.cache = Some(bytes),
            "SwapTotal" => mem.swap_total = bytes,
            "SwapFree" => mem.swap_free = bytes,
            _ => {}
        }
    }
    if !seen_total {
        return None;
    }
    if !seen_available {
        mem.available = mem.free.unwrap_or(0);
    }
    Some(mem)
}

/// Parses the first three fields of `/proc/loadavg`.
pub fn parse_proc_loadavg(text: &str) -> Option<[f64; 3]> {
    let mut fields = text.split_whitespace();
    let one: f64 = fields.next()?.parse().ok()?;
    let five: f64 = fields.next()?.parse().ok()?;
    let fifteen: f64 = fields.next()?.parse().ok()?;
    Some([one, five, fifteen])
}

/// Parses the scheduling-entity counts from `/proc/loadavg`'s fourth
/// field (`1/262`): the currently runnable entities and the total
/// scheduling entities, which is the host's thread count.
pub fn parse_proc_loadavg_entities(text: &str) -> Option<(u64, u64)> {
    let field = text.split_whitespace().nth(3)?;
    let (running, total) = field.split_once('/')?;
    Some((running.parse().ok()?, total.parse().ok()?))
}

/// Parses the per-core frequencies in MHz from `/proc/cpuinfo`: one
/// metric per `processor` block, unavailable when a block carries no
/// `cpu MHz` line (some kernels and boards omit them).
pub fn parse_cpuinfo_frequencies(text: &str) -> Vec<Metric> {
    let mut frequencies = Vec::new();
    let mut current: Option<f64> = None;
    let mut saw_processor = false;
    for line in text.lines() {
        if line.starts_with("processor") {
            match current.take() {
                Some(mhz) => frequencies.push(Metric::available(mhz, Unit::Hertz)),
                None if saw_processor => frequencies.push(Metric::unavailable(Unit::Hertz)),
                None => {}
            }
            saw_processor = true;
        } else if let Some(rest) = line.strip_prefix("cpu MHz")
            && let Some(value) = rest.split(':').nth(1).and_then(|v| v.trim().parse().ok())
        {
            current = Some(value);
        }
    }
    match current.take() {
        Some(mhz) => frequencies.push(Metric::available(mhz, Unit::Hertz)),
        None if saw_processor => frequencies.push(Metric::unavailable(Unit::Hertz)),
        None => {}
    }
    frequencies
}

/// Parses the first field of `/proc/uptime`, in seconds.
pub fn parse_proc_uptime(text: &str) -> Option<f64> {
    text.split_whitespace().next()?.parse().ok()
}

/// Parses one `/proc/pressure/<resource>` file: the `some` line always,
/// the `full` line when the kernel writes one (cpu has none). Returns
/// `None` for unparseable or truncated text.
pub fn parse_pressure(text: &str) -> Option<Psi> {
    let mut some = None;
    let mut full = None;
    for line in text.lines() {
        let (kind, rest) = line.split_once(' ')?;
        let mut avg = PsiAvg::default();
        for field in rest.split_whitespace() {
            let (name, value) = field.split_once('=')?;
            let value: f64 = value.parse().ok()?;
            match name {
                "avg10" => avg.ten = value,
                "avg60" => avg.sixty = value,
                "avg300" => avg.three_hundred = value,
                // The `total=` microsecond counter is not needed here.
                "total" => {}
                _ => return None,
            }
        }
        match kind {
            "some" => some = Some(avg),
            "full" => full = Some(avg),
            _ => return None,
        }
    }
    Some(Psi { some: some?, full })
}

/// Builds the `Sample.system` string from `/proc/sys/kernel/osrelease`
/// text: "Linux <release>". Empty when the file is absent, so recorded
/// fixtures that predate the field stay honest instead of guessing.
fn system_text(osrelease: &str) -> String {
    let release = osrelease.trim();
    if release.is_empty() {
        String::new()
    } else {
        format!("Linux {release}")
    }
}

/// Parses `/proc/mounts` into a map of kernel device name (the name
/// `/proc/diskstats` uses, such as `vda` or `sda1`) → mount point.
///
/// Only `/dev/...` sources name block devices; the key is the path's
/// last component (`/dev/vda` → `vda`). The first mount of a device
/// wins, so `/` beats a later bind mount of the same device. The kernel
/// escapes spaces and other separators in mount points as octal
/// (`\040`); they are decoded. Lines that do not follow the field
/// layout are skipped, and so are disk images (`IMAGE_FILESYSTEMS`). The
/// live collector resolves links and aliases first
/// ([`parse_proc_mounts_with`]).
pub fn parse_proc_mounts(text: &str) -> std::collections::HashMap<String, String> {
    parse_proc_mounts_with(text, |source, _| device_basename(source))
}

/// Filesystems that are built full and never written to, such as the
/// squashfs of every installed snap. Without its mount point, a device
/// keeps its IO counters and has no share used; with it, it would read
/// as 100 percent full for good and hold every disk alert on.
const IMAGE_FILESYSTEMS: [&str; 4] = ["squashfs", "erofs", "iso9660", "cramfs"];

/// The last component of a `/dev/...` path.
fn device_basename(source: &str) -> Option<String> {
    source
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// [`parse_proc_mounts`] with the device naming supplied: `resolve`
/// gets each `/dev/...` source and its (decoded) mount point and
/// returns the kernel device name, or `None` to skip the line.
pub fn parse_proc_mounts_with(
    text: &str,
    resolve: impl Fn(&str, &str) -> Option<String>,
) -> std::collections::HashMap<String, String> {
    let mut mounts = std::collections::HashMap::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 2 || !fields[0].starts_with("/dev/") {
            continue;
        }
        if fields
            .get(2)
            .is_some_and(|fs| IMAGE_FILESYSTEMS.contains(fs))
        {
            continue;
        }
        let source = unescape_mount_field(fields[0]);
        let mount = unescape_mount_field(fields[1]);
        if let Some(name) = resolve(&source, &mount) {
            mounts.entry(name).or_insert(mount);
        }
    }
    mounts
}

/// Decode the kernel's octal escapes in a `/proc/mounts` field: `\040`
/// space, `\011` tab, `\012` newline, `\134` backslash. Anything else
/// stays as written.
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let value = (bytes[i + 1] - b'0') as u32 * 64
                + (bytes[i + 2] - b'0') as u32 * 8
                + (bytes[i + 3] - b'0') as u32;
            if let Ok(byte) = u8::try_from(value) {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `/proc/diskstats`, with mount points from `mounts`.
///
/// The kernel counts 512-byte sectors regardless of the device's real
/// sector size, so both byte totals are sector counts times 512. Usage
/// stays zeroed here so fixture replay never touches the host's
/// filesystems; the live source fills it through `statvfs`. Lines
/// that do not follow the field layout are skipped: device sets
/// legitimately differ between hosts.
pub fn parse_proc_diskstats(
    text: &str,
    mounts: &std::collections::HashMap<String, String>,
) -> Vec<Disk> {
    let mut disks = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(name) = fields.nth(2) else {
            continue;
        };
        let Ok(counters) = fields
            .map(|field| field.parse::<u64>())
            .collect::<Result<Vec<u64>, _>>()
        else {
            continue;
        };
        if counters.len() < 7 {
            continue;
        }
        let mount = mounts.get(name).cloned().unwrap_or_default();
        disks.push(Disk {
            name: name.to_string(),
            read_bytes: counters[2].saturating_mul(512),
            write_bytes: counters[6].saturating_mul(512),
            mount,
            total_bytes: 0,
            used_bytes: 0,
            usage_pct: 0.0,
            read_rate: None,
            write_rate: None,
        });
    }
    disks
}

/// Parses `/proc/net/dev`, skipping the two header lines.
///
/// Lines that do not follow the field layout are skipped.
pub fn parse_proc_net_dev(text: &str) -> Vec<NetIf> {
    let mut interfaces = Vec::new();
    for line in text.lines().skip(2) {
        let Some((name, counters)) = line.split_once(':') else {
            continue;
        };
        let counters: Vec<u64> = counters
            .split_whitespace()
            .map_while(|field| field.parse().ok())
            .collect();
        if counters.len() < 10 {
            continue;
        }
        interfaces.push(NetIf {
            name: name.trim().to_string(),
            rx_bytes: counters[0],
            rx_packets: counters[1],
            tx_bytes: counters[8],
            tx_packets: counters[9],
            rx_rate: None,
            tx_rate: None,
        });
    }
    interfaces
}

/// Parsed fields of one process's `status` file.
#[derive(Debug, Default)]
pub struct PidStatus {
    pub(crate) name: String,
    pub(crate) state: Option<String>,
    pub(crate) parent: Option<u32>,
    pub(crate) uid: Option<u64>,
    pub(crate) vm_size: u64,
    pub(crate) vm_rss: u64,
    pub(crate) threads: u32,
}

/// Parses the `status` fields the collectors use; missing lines stay at
/// their defaults.
pub fn parse_pid_status(text: &str) -> PidStatus {
    let mut status = PidStatus::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "Name" => status.name = value.trim().to_string(),
            "State" => {
                status.state = value.split_whitespace().next().map(str::to_string);
            }
            "PPid" => status.parent = value.trim().parse().ok(),
            "Uid" => {
                status.uid = value
                    .split_whitespace()
                    .next()
                    .and_then(|uid| uid.parse().ok());
            }
            "VmSize" => status.vm_size = kib_bytes(value),
            "VmRSS" => status.vm_rss = kib_bytes(value),
            "Threads" => status.threads = value.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    status
}

/// Converts a `status` memory value like `   25700 kB` to bytes.
fn kib_bytes(value: &str) -> u64 {
    value
        .split_whitespace()
        .next()
        .and_then(|number| number.parse::<u64>().ok())
        .map(|kib| kib.saturating_mul(1024))
        .unwrap_or(0)
}

/// The `stat` flags bit the kernel sets on its own threads
/// (`PF_KTHREAD`, `include/linux/sched.h`).
const PF_KTHREAD: u64 = 0x0020_0000;

/// Parsed fields from one process's `stat` file.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PidStat {
    /// The kernel's per-task flags (`stat` field 9); [`PF_KTHREAD`]
    /// marks a kernel thread.
    pub(crate) flags: u64,
    pub(crate) utime_jiffies: u64,
    pub(crate) stime_jiffies: u64,
    /// Scheduling priority (`stat` field 18).
    pub(crate) priority: i32,
    /// Nice value (`stat` field 19).
    pub(crate) nice: i32,
    /// Start time in jiffies since boot (`stat` field 22).
    pub(crate) start_jiffies: u64,
    /// Core the process last ran on (`stat` field 39).
    pub(crate) processor: u32,
}

/// Parses the per-process fields of `stat`, which sit after the
/// parenthesised command and must therefore not be split naively.
///
/// All parsed fields are mandatory: a `stat` line short enough to miss
/// one is treated as unparsed rather than half-known, matching the
/// fixture-parser rule that column drift must fail, not guess.
fn parse_pid_stat(text: &str) -> Option<PidStat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let mut fields = text[close + 1..].split_whitespace();
    // Field 3 (`state`) is the first after the command; `flags` is 9.
    let flags: u64 = fields.nth(6)?.parse().ok()?;
    let utime_jiffies: u64 = fields.nth(4)?.parse().ok()?;
    let stime_jiffies: u64 = fields.next()?.parse().ok()?;
    // Fields 16 and 17 (`cutime`, `cstime`) are skipped.
    let _cutime: i64 = fields.next()?.parse().ok()?;
    let _cstime: i64 = fields.next()?.parse().ok()?;
    let priority: i32 = fields.next()?.parse().ok()?;
    let nice: i32 = fields.next()?.parse().ok()?;
    let _num_threads: i64 = fields.next()?.parse().ok()?;
    let _itreal: i64 = fields.next()?.parse().ok()?;
    let start_jiffies: u64 = fields.next()?.parse().ok()?;
    // Fields 23 through 38 (`vsize` .. `exit_signal`) are skipped.
    for _ in 0..16 {
        let _skipped: &str = fields.next()?;
    }
    let processor: u32 = fields.next()?.parse().ok()?;
    Some(PidStat {
        flags,
        utime_jiffies,
        stime_jiffies,
        priority,
        nice,
        start_jiffies,
        processor,
    })
}

/// Shared memory bytes from one process's `statm` file: the third field
/// (shared pages) times `page_size`.
fn parse_pid_statm(text: &str, page_size: u64) -> Option<u64> {
    let shared_pages: u64 = text.split_whitespace().nth(2)?.parse().ok()?;
    Some(shared_pages.saturating_mul(page_size))
}

/// The full command line from one process's `cmdline` file: the
/// NUL-separated argv joined with single spaces. An empty file (kernel
/// threads have none) means no command line, not an empty one.
fn parse_pid_cmdline(text: &str) -> Option<String> {
    let argv: Vec<&str> = text.split('\0').filter(|arg| !arg.is_empty()).collect();
    if argv.is_empty() {
        return None;
    }
    Some(argv.join(" "))
}

/// Disk I/O counters from `/proc/<pid>/io` for one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PidIo {
    pub(crate) read_bytes: u64,
    pub(crate) write_bytes: u64,
}

/// Parses the `read_bytes` and `write_bytes` lines of `/proc/<pid>/io`.
///
/// Returns `None` when either counter is missing or unparsable: an `io`
/// file the kernel did not fill completely is better treated as
/// unavailable than half-known. `rchar`/`wchar` (cached traffic) and
/// `cancelled_write_bytes` are ignored, as is everything else.
pub(crate) fn parse_pid_io(text: &str) -> Option<PidIo> {
    let mut read_bytes = None;
    let mut write_bytes = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("read_bytes:") {
            read_bytes = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("write_bytes:") {
            write_bytes = rest.trim().parse().ok();
        }
    }
    Some(PidIo {
        read_bytes: read_bytes?,
        write_bytes: write_bytes?,
    })
}

/// Disk I/O rates between two samples, in bytes per second.
///
/// Rates are `Some` only when both samples saw the counters and the
/// interval is known and positive. A counter that went backwards, which
/// happens when a container's cgroup is reset, reports zero rather than
/// a negative rate.
pub(crate) fn io_rates(
    current: Option<PidIo>,
    previous: Option<PidIo>,
    seconds: Option<f64>,
) -> (Option<f64>, Option<f64>) {
    let (Some(current), Some(previous), Some(secs)) = (current, previous, seconds) else {
        return (None, None);
    };
    if secs <= 0.0 {
        return (None, None);
    }
    let rate = |current_bytes: u64, previous_bytes: u64| {
        Some((current_bytes.saturating_sub(previous_bytes) as f64) / secs)
    };
    (
        rate(current.read_bytes, previous.read_bytes),
        rate(current.write_bytes, previous.write_bytes),
    )
}

/// Rate of one monotonic counter between two samples, in units per
/// second.
///
/// `Some` only when the interval is known and positive and the counter
/// was seen before; a counter that went backwards, which happens when an
/// interface is recreated or a cgroup is reset, reports zero rather than
/// a negative rate. The same rule underlies the per-process and
/// per-disk rates.
fn counter_rate(current: u64, previous: Option<u64>, seconds: Option<f64>) -> Option<f64> {
    let secs = seconds?;
    if secs <= 0.0 {
        return None;
    }
    let previous = previous?;
    Some((current.saturating_sub(previous) as f64) / secs)
}

/// Everything recorded for one process, keyed by pid.
#[derive(Debug, Default)]
pub(crate) struct PidData {
    pub(crate) status: Option<PidStatus>,
    pub(crate) stat: Option<PidStat>,
    pub(crate) comm: Option<String>,
    pub(crate) command: Option<String>,
    pub(crate) io: Option<PidIo>,
    pub(crate) statm: Option<u64>,
    /// This entry is a task (thread) of the process `tgid`, not a
    /// process of its own; only the task walk sets it.
    pub(crate) is_thread: bool,
    /// For a task entry, the thread group's pid. Linux reports a task's
    /// `PPid` as the process's own parent, so the group has to travel
    /// with the entry.
    pub(crate) tgid: Option<u32>,
    /// The container this pid runs in, from `/proc/<pid>/cgroup`;
    /// `None` when the file is unreadable or names no container.
    pub(crate) cgroup: Option<Container>,
}

/// The container a cgroup path points into, when the path marks one.
///
/// Recognizes the layouts the common runtimes leave in the cgroup
/// hierarchy: docker's `/docker/<64 hex>` and `docker-<hex>.scope`
/// (which also covers Kubernetes pods that name their containers after
/// docker), podman's `libpod-<hex>.scope` and `/podman/<id>`,
/// containerd's `cri-containerd-<hex>.scope`, cri-o's `crio-<hex>.scope`,
/// LXC's `/lxc/<name>` and systemd-nspawn's `machine-<name>.scope`.
/// Everything else — plain systemd services, user sessions, the root
/// cgroup — is `None`: zTop shows a container only when the path says
/// so, never by guessing.
///
/// The id is the first 12 hex characters of the full run id, the shape
/// `docker ps` and friends print; LXC and nspawn have names instead.
pub(crate) fn detect_container(text: &str) -> Option<Container> {
    // `12:pids:/docker/abc…` (v1) or `0::/docker/abc…` (v2): the path
    // is everything after the last colon; cgroup paths cannot contain
    // one.
    let path = text.trim().rsplit(':').next()?.trim();
    // The id inside a scope or directory: the hex characters of the
    // segment, needing at least the 12 `docker ps` prints.
    let id_of = |segment: &str| -> Option<String> {
        let hex: String = segment.chars().filter(char::is_ascii_hexdigit).collect();
        (hex.len() >= 12).then(|| hex[..12].to_string())
    };
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    for (index, segment) in segments.iter().enumerate() {
        let next = segments.get(index + 1).copied().unwrap_or("");
        // Docker: `docker-<hex>.scope` under a systemd slice, or a
        // `docker` directory followed by the full id.
        let docker_scope = segment
            .strip_prefix("docker-")
            .and_then(|rest| rest.strip_suffix(".scope"))
            .and_then(id_of);
        if let Some(id) = docker_scope {
            return Some(Container {
                id,
                runtime: "docker".into(),
            });
        }
        if *segment == "docker"
            && let Some(id) = id_of(next)
        {
            return Some(Container {
                id,
                runtime: "docker".into(),
            });
        }
        // Podman keeps its own scope shape and podman-prefixed dirs.
        let podman_scope = segment
            .strip_prefix("libpod-")
            .and_then(|rest| rest.strip_suffix(".scope"))
            .and_then(id_of);
        if let Some(id) = podman_scope {
            return Some(Container {
                id,
                runtime: "podman".into(),
            });
        }
        if (*segment == "podman" || *segment == "libpod")
            && let Some(id) = id_of(next)
        {
            return Some(Container {
                id,
                runtime: "podman".into(),
            });
        }
        // The container runtimes behind Kubernetes name their scopes
        // after themselves.
        let cri_scope = segment
            .strip_prefix("cri-containerd-")
            .and_then(|rest| rest.strip_suffix(".scope"))
            .and_then(id_of);
        if let Some(id) = cri_scope {
            return Some(Container {
                id,
                runtime: "containerd".into(),
            });
        }
        let crio_scope = segment
            .strip_prefix("crio-")
            .and_then(|rest| rest.strip_suffix(".scope"))
            .and_then(id_of);
        if let Some(id) = crio_scope {
            return Some(Container {
                id,
                runtime: "cri-o".into(),
            });
        }
        // LXC: `/lxc/<container-name>` — a name, not a hex id.
        if *segment == "lxc" && !next.is_empty() {
            return Some(Container {
                id: next.to_string(),
                runtime: "lxc".into(),
            });
        }
        // systemd-nspawn: `machine-<name>.scope` under machine.slice.
        let machine_scope = segment
            .strip_prefix("machine-")
            .and_then(|rest| rest.strip_suffix(".scope"))
            .map(str::to_string);
        if let Some(name) = machine_scope {
            return Some(Container {
                id: name,
                runtime: "systemd-nspawn".into(),
            });
        }
    }
    None
}

/// Nanoseconds per jiffy at the ABI's fixed `USER_HZ` of 100.
const NANOS_PER_JIFFY: u64 = 10_000_000;

/// Whether `pid` is a kernel thread: its `stat` flags carry
/// [`PF_KTHREAD`]. Without a readable `stat`, kthreadd (pid 2) and its
/// children are. Before this (audit F-24) every process with parent 0
/// counted, which is also pid 1 and the first process of every
/// container. Thread rows are never kernel threads here; the threads
/// toggle filters them.
fn is_kernel_thread(pid: u32, data: &PidData) -> bool {
    if data.is_thread {
        return false;
    }
    match &data.stat {
        Some(stat) => stat.flags & PF_KTHREAD != 0,
        None => {
            pid == 2
                || data
                    .status
                    .as_ref()
                    .and_then(|status| status.parent)
                    .is_some_and(|parent| parent == 2)
        }
    }
}

/// Whether a pid's entry can make a row: one with neither a `status`
/// nor a `comm` has no name, which is what a process that exited
/// during the scan leaves behind.
fn has_row(data: &PidData) -> bool {
    data.status.is_some() || data.comm.is_some()
}

/// Builds one [`Process`] row.
///
/// The user is the numeric uid; the name falls back from `status` to
/// `comm` to `pid-<pid>`. Memory percentages use the recorded `MemTotal`.
/// `btime` (the boot time from `/proc/stat`) turns a `stat` start time
/// into a wall-clock start; without it the start stays unavailable.
fn process_row(
    pid: u32,
    data: &PidData,
    total_mem_bytes: u64,
    cpu_percent: f64,
    btime: Option<u64>,
) -> Process {
    let status = data.status.as_ref();
    let comm = data.comm.as_deref().map(str::trim_end);
    let name = match (status.map(|status| status.name.as_str()), comm) {
        (Some(name), _) if !name.is_empty() => name.to_string(),
        (_, Some(comm)) if !comm.is_empty() => comm.to_string(),
        _ => format!("pid-{pid}"),
    };
    let state = status
        .and_then(|status| status.state.as_deref())
        .unwrap_or("?")
        .to_string();
    let user = status
        .and_then(|status| status.uid)
        .map(|uid| uid.to_string())
        .unwrap_or_else(|| "?".to_string());
    let (virtual_bytes, resident_bytes, threads) = match status {
        Some(status) => (status.vm_size, status.vm_rss, status.threads),
        None => (0, 0, 0),
    };
    let mem_percent = if total_mem_bytes > 0 {
        resident_bytes as f64 / total_mem_bytes as f64 * 100.0
    } else {
        0.0
    };
    let start_time_secs = match (btime, data.stat.as_ref()) {
        (Some(boot), Some(stat)) => {
            Some(boot.saturating_add(stat.start_jiffies / (USER_HZ as u64)))
        }
        _ => None,
    };
    let parent = status.and_then(|status| status.parent);
    let kernel_thread = is_kernel_thread(pid, data);
    Process {
        pid,
        parent: if data.is_thread {
            data.tgid.or(parent)
        } else {
            parent
        },
        user,
        state,
        name,
        cpu_percent,
        mem_percent,
        virtual_bytes,
        resident_bytes,
        threads,
        priority: data.stat.as_ref().map(|stat| stat.priority),
        nice: data.stat.as_ref().map(|stat| stat.nice),
        shared_bytes: data.statm,
        total_time_ns: data.stat.as_ref().map(|stat| {
            // One jiffy is 10 ms (USER_HZ 100): multiplying straight to
            // nanoseconds, saturating, instead of by 10^9 and then
            // dividing, which overflowed past about 5.85 CPU-years
            // (audit F-23).
            stat.utime_jiffies
                .saturating_add(stat.stime_jiffies)
                .saturating_mul(NANOS_PER_JIFFY)
        }),
        start_time_secs,
        processor: data.stat.as_ref().map(|stat| stat.processor),
        command: data.command.clone(),
        is_thread: data.is_thread,
        kernel_thread,
        container: data.cgroup.clone(),
        io: ProcessIo {
            read_bytes: data.io.map(|io| io.read_bytes),
            write_bytes: data.io.map(|io| io.write_bytes),
            read_rate: None,
            write_rate: None,
        },
    }
}

/// Builds the [`Memory`] metrics from parsed `meminfo` values.
///
/// `used` is `MemTotal - MemAvailable`: the memory a running system
/// cannot give back without swapping.
fn memory_from(mem: ProcMem) -> Memory {
    Memory {
        total: Metric::available(mem.total as f64, Unit::Bytes),
        used: Metric::available(mem.total.saturating_sub(mem.available) as f64, Unit::Bytes),
        free: match mem.free {
            Some(free) => Metric::available(free as f64, Unit::Bytes),
            None => Metric::unavailable(Unit::Bytes),
        },
        buffers: match mem.buffers {
            Some(buffers) => Metric::available(buffers as f64, Unit::Bytes),
            None => Metric::unavailable(Unit::Bytes),
        },
        shared: match mem.shared {
            Some(shared) => Metric::available(shared as f64, Unit::Bytes),
            None => Metric::unavailable(Unit::Bytes),
        },
        cache: match mem.cache {
            Some(cache) => Metric::available(cache as f64, Unit::Bytes),
            None => Metric::unavailable(Unit::Bytes),
        },
        swap_total: Metric::available(mem.swap_total as f64, Unit::Bytes),
        swap_used: Metric::available(
            mem.swap_total.saturating_sub(mem.swap_free) as f64,
            Unit::Bytes,
        ),
        compressed: Metric::unavailable(Unit::Bytes),
    }
}

/// Labels one hwmon chip: the `name` file when present, else the
/// directory name (`hwmon0`).
fn hwmon_label(dir_name: &str, files: &[(String, String)]) -> String {
    files
        .iter()
        .find(|(name, _)| name == "name")
        .map(|(_, text)| text.trim().to_string())
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| dir_name.to_string())
}

/// Label for the temperature input `number`: its `tempN_label` file when
/// present, else the chip label.
fn temp_label(chip: &str, files: &[(String, String)], number: u32) -> String {
    let wanted = format!("temp{number}_label");
    files
        .iter()
        .find(|(name, _)| name == &wanted)
        .map(|(_, text)| text.trim().to_string())
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| chip.to_string())
}

/// The `N` of a numbered hwmon attribute such as `temp12_input`.
fn hwmon_number(name: &str, prefix: &str, suffix: &str) -> Option<u32> {
    let number = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
    number
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| number.parse().ok())?
}

/// Parses one hwmon directory's `tempN_input`/`fanN_input` files.
///
/// Files arrive as `(file name, contents)` pairs; a `tempN_label` file
/// overrides the chip label for that sensor. Sensors come out in the
/// order of their numbers, which may have gaps. The kernel reports
/// temperatures in millidegrees, which are converted to degrees.
fn parse_hwmon(dir_name: &str, files: &[(String, String)]) -> (Vec<TempSensor>, Vec<Fan>) {
    let chip = hwmon_label(dir_name, files);
    let inputs = |prefix: &str| {
        let mut inputs: Vec<(u32, f64)> = files
            .iter()
            .filter_map(|(name, text)| {
                let number = hwmon_number(name, prefix, "_input")?;
                Some((number, text.trim().parse().ok()?))
            })
            .collect();
        inputs.sort_by_key(|(number, _)| *number);
        inputs
    };
    let temps = inputs("temp")
        .into_iter()
        .map(|(number, millidegrees)| TempSensor {
            label: temp_label(&chip, files, number),
            celsius: Metric::available(millidegrees / 1000.0, Unit::Celsius),
        })
        .collect();
    let fans = inputs("fan")
        .into_iter()
        .map(|(_, rpm)| Fan {
            label: chip.clone(),
            rpm: Metric::available(rpm, Unit::RevolutionsPerMinute),
        })
        .collect();
    (temps, fans)
}

/// Whether the collector reads this hwmon attribute: exactly the
/// files [`parse_hwmon`] uses (`name`, `tempN_input`, `tempN_label`,
/// `fanN_input`).
fn hwmon_file_is_read(name: &str) -> bool {
    let numbered = |prefix, suffix| hwmon_number(name, prefix, suffix).is_some();
    name == "name"
        || numbered("temp", "_input")
        || numbered("temp", "_label")
        || numbered("fan", "_input")
}

/// Whether the collector reads this power-supply attribute:
/// exactly the files [`parse_power_supply`] uses.
fn power_supply_file_is_read(name: &str) -> bool {
    matches!(
        name,
        "capacity" | "scope" | "status" | "power_now" | "current_now" | "voltage_now"
    )
}

/// Parses one `/sys/class/power_supply/<supply>` directory.
///
/// Returns `None` when the supply reports no `capacity`, which is how
/// mains adapters look; a battery always reports its charge percentage.
/// A battery whose `scope` is `Device` belongs to a mouse, a keyboard, or
/// another peripheral, not to this host.
fn parse_power_supply(files: &[(String, String)]) -> Option<Battery> {
    if files
        .iter()
        .any(|(name, text)| name == "scope" && text.trim() == "Device")
    {
        return None;
    }
    let capacity = files
        .iter()
        .find(|(name, _)| name == "capacity")
        .and_then(|(_, text)| text.trim().parse::<u64>().ok())?;
    let state = files
        .iter()
        .find(|(name, _)| name == "status")
        .map(|(_, text)| battery_state(text))
        .unwrap_or(BatteryState::Unknown);
    Some(Battery {
        percent: Metric::available(capacity as f64, Unit::Percent),
        power_watts: power_watts(files),
        state,
    })
}

/// Battery power in watts: `power_now` in microwatts, or `current_now`
/// times `voltage_now` (microamps times microvolts) when the driver
/// reports those instead.
fn power_watts(files: &[(String, String)]) -> Metric {
    let read = |file: &str| -> Option<u64> {
        files
            .iter()
            .find(|(name, _)| name == file)
            .and_then(|(_, text)| text.trim().parse::<u64>().ok())
    };
    if let Some(microwatts) = read("power_now") {
        return Metric::available(microwatts as f64 / 1_000_000.0, Unit::Watts);
    }
    if let (Some(microamps), Some(microvolts)) = (read("current_now"), read("voltage_now")) {
        return Metric::available(
            microamps as f64 * microvolts as f64 / 1_000_000_000_000.0,
            Unit::Watts,
        );
    }
    Metric::unavailable(Unit::Watts)
}

/// Parses the `status` file of a power supply into a [`BatteryState`].
fn battery_state(text: &str) -> BatteryState {
    match text.trim() {
        "Charging" => BatteryState::Charging,
        "Discharging" => BatteryState::Discharging,
        "Full" => BatteryState::Full,
        _ => BatteryState::Unknown,
    }
}

/// Building a [`Sample`] from a fixture directory failed.
#[derive(Debug, thiserror::Error)]
pub enum FixtureSampleError {
    /// Reading the fixture directory failed.
    #[error("reading the fixture failed: {0}")]
    Fixture(#[from] FixtureError),
    /// A required source is missing from the fixture.
    #[error("the fixture is missing `{name}`")]
    MissingSource {
        /// Name of the missing entry, e.g. `proc-stat`.
        name: String,
    },
    /// A required source is present but did not parse.
    #[error("`{name}` did not parse")]
    BadSource {
        /// Name of the unparseable entry.
        name: String,
    },
    /// The manifest names a platform this build has no reader for.
    #[error("no fixture reader for platform {platform:?}")]
    UnknownPlatform {
        /// The recorded platform string, e.g. `linux` or `macos`.
        platform: String,
    },
}

pub(crate) fn missing_source(name: &str) -> FixtureSampleError {
    FixtureSampleError::MissingSource {
        name: name.to_string(),
    }
}

pub(crate) fn bad_source(name: &str) -> FixtureSampleError {
    FixtureSampleError::BadSource {
        name: name.to_string(),
    }
}

pub(crate) mod assemble;
#[cfg(target_os = "linux")]
mod live;
mod replay;

#[cfg(target_os = "linux")]
pub use live::LinuxCollector;
pub use replay::sample_from_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression (audit F-23): CPU time was converted as jiffies times
    /// 10^9 over 100, which overflowed (and panicked in a debug build)
    /// past about 5.85 CPU-years.
    #[test]
    fn total_cpu_time_survives_many_cpu_years() {
        let six_years: u64 = 6 * 365 * 86_400 * 100;
        let stat = PidStat {
            flags: 0,
            utime_jiffies: six_years,
            stime_jiffies: 0,
            priority: 20,
            nice: 0,
            start_jiffies: 0,
            processor: 0,
        };
        let data = PidData {
            stat: Some(stat),
            comm: Some("busy\n".to_string()),
            ..Default::default()
        };
        let row = process_row(7, &data, 1 << 30, 0.0, Some(u64::MAX));
        assert_eq!(row.total_time_ns, Some(six_years * 10_000_000));
        let huge = PidData {
            stat: Some(PidStat {
                utime_jiffies: u64::MAX,
                stime_jiffies: u64::MAX,
                start_jiffies: u64::MAX,
                ..stat
            }),
            comm: Some("busy\n".to_string()),
            ..Default::default()
        };
        let row = process_row(7, &huge, 1 << 30, 0.0, Some(u64::MAX));
        assert_eq!(row.total_time_ns, Some(u64::MAX));
        assert_eq!(row.start_time_secs, Some(u64::MAX));
        assert!(parse_proc_meminfo(&format!("MemTotal: {} kB\n", u64::MAX)).is_some());
    }

    /// Regression (audit F-26): shared memory assumed 4 KiB pages.
    #[test]
    fn shared_memory_uses_the_page_size_given() {
        assert_eq!(parse_pid_statm("10 5 3 1 0 2 0", 4096), Some(3 * 4096));
        assert_eq!(parse_pid_statm("10 5 3 1 0 2 0", 65536), Some(3 * 65536));
    }

    /// `flags` is `stat` field 9, read beside the rest.
    #[test]
    fn pid_stat_reads_the_flags_field() {
        let line = "9 (kworker/0:1) I 2 0 0 0 -1 69238880 0 0 0 0 7 3 0 0 20 0 1 0 50 0 0 \
                    18446744073709551615 0 0 0 0 0 0 0 2147483647 0 0 0 0 17 2 0 0 0 0 0";
        let stat = parse_pid_stat(line).expect("parses");
        assert_eq!(stat.flags, 69_238_880);
        assert!(stat.flags & PF_KTHREAD != 0);
        assert_eq!(stat.utime_jiffies, 7);
        assert_eq!(stat.stime_jiffies, 3);
        assert_eq!(stat.processor, 2);
    }

    #[test]
    fn proc_stat_parses_the_aggregate_away_and_orders_cores() {
        let text = "cpu  10 1 2 30 1 1 1 1 3 \
                    \ncpu1 1 0 1 4 0 0 0 0 0 \
                    \ncpu0 2 0 1 5 0 0 0 0 0 \
                    \nintr 123 \
                    \nctxt 456\n";
        let stat = parse_proc_stat(text).expect("stat parses");
        assert_eq!(stat.cores.len(), 2);
        assert_eq!(stat.cores[0].user, 0.02);
        assert_eq!(stat.cores[0].idle, 0.05);
        assert_eq!(stat.cores[1].user, 0.01);
    }

    /// Regression: `/proc/stat` lists only online CPUs, so turning SMT
    /// off or unplugging a vCPU leaves gaps in the core numbers, and
    /// rejecting gaps failed every live sample (the agent answered 503
    /// forever). Cores keep their numbers; the missing ones are listed
    /// as offline with zeroed times.
    #[test]
    fn proc_stat_keeps_core_numbers_across_offline_cores() {
        let stat = parse_proc_stat(
            "cpu  3 0 2 9 0 0 0 0 0\ncpu0 1 0 1 4 0 0 0 0 0\ncpu2 2 0 1 5 0 0 0 0 0\ncpu5 3 0 0 1 0 0 0 0 0\n",
        )
        .expect("a stat with offline cores parses");
        assert_eq!(stat.cores.len(), 6);
        assert_eq!(stat.offline, vec![1, 3, 4]);
        assert_eq!(stat.cores[0].user, 0.01);
        assert_eq!(stat.cores[2].user, 0.02);
        assert_eq!(stat.cores[5].user, 0.03);
        assert_eq!(stat.cores[1], CpuTimes::default());
        // Every core online: nothing listed.
        let all =
            parse_proc_stat("cpu0 1 0 1 4 0 0 0 0 0\ncpu1 1 0 1 4 0 0 0 0 0\n").expect("parses");
        assert!(all.offline.is_empty());
    }

    /// A core that was offline in either sample reports no busy share:
    /// counters since boot are not an interval.
    #[test]
    fn offline_cores_report_no_busy_share() {
        let online = CpuTimes {
            user: 5.0,
            idle: 5.0,
            ..CpuTimes::default()
        };
        let later = CpuTimes {
            user: 10.0,
            idle: 10.0,
            ..CpuTimes::default()
        };
        // Core 1 comes online between samples; core 2 goes offline.
        let previous = vec![online, CpuTimes::default(), online];
        let current = vec![later, later, CpuTimes::default()];
        let (busy, states) = core_rates(&current, &[2], &previous, &[1], 1.0);
        assert_eq!(busy.len(), 3);
        assert!(busy[0] > 0.0);
        assert_eq!(busy[1], 0.0);
        assert_eq!(busy[2], 0.0);
        assert_eq!(states[1], CpuTimes::default());
        assert_eq!(states[2], CpuTimes::default());
    }

    #[test]
    fn proc_stat_rejects_duplicates_and_bad_lines() {
        assert!(parse_proc_stat("cpu0 1 0 1 4 0 0 0 0 0\ncpu0 1 0 1 4 0 0 0 0 0\n").is_none());
        assert!(parse_proc_stat("cpu0 1 0 1\n").is_none());
        assert!(parse_proc_stat("cpuX 1 0 1 4 0 0 0 0 0\n").is_none());
        assert!(parse_proc_stat("intr 123\n").is_none());
        assert!(parse_proc_stat("").is_none());
    }

    /// Regression: mounts were keyed by the `/proc/mounts` source
    /// (`/dev/vda`) and looked up by the `/proc/diskstats` name (`vda`).
    /// Keys are now the kernel's device name; the first mount of a
    /// device wins (`/` over a later bind of the same device), and the
    /// octal escapes the kernel writes for spaces are decoded.
    #[test]
    fn mounts_key_by_the_name_diskstats_uses() {
        let mounts = parse_proc_mounts(
            "/dev/vda / ext4 rw 0 0\n\
             proc /proc proc rw 0 0\n\
             /dev/vda /var/lib/bind ext4 rw 0 0\n\
             /dev/sdb1 /mnt/with\\040space ext4 rw 0 0\n",
        );
        assert_eq!(mounts.get("vda").map(String::as_str), Some("/"));
        assert_eq!(
            mounts.get("sdb1").map(String::as_str),
            Some("/mnt/with space")
        );
        assert!(!mounts.contains_key("proc"));
        let disks = parse_proc_diskstats(
            "254 0 vda 1 0 8 0 2 0 16 0 0 0 0\n8 17 sdb1 1 0 8 0 2 0 16 0 0 0 0\n",
            &mounts,
        );
        assert_eq!(disks[0].mount, "/");
        assert_eq!(disks[1].mount, "/mnt/with space");
    }

    /// Every snap is a full, read-only image on a loop device.
    #[test]
    fn disk_images_are_not_mounts_that_fill_up() {
        let mounts = parse_proc_mounts(
            "/dev/loop0 /snap/core22/1 squashfs ro,nodev,relatime 0 0\n\
             /dev/sr0 /media/disc iso9660 ro 0 0\n\
             /dev/loop1 /mnt/backup ext4 rw 0 0\n\
             /dev/sda1 /mnt/archive ext4 ro 0 0\n",
        );
        assert!(!mounts.contains_key("loop0"));
        assert!(!mounts.contains_key("sr0"));
        assert_eq!(mounts.get("loop1").map(String::as_str), Some("/mnt/backup"));
        assert_eq!(mounts.get("sda1").map(String::as_str), Some("/mnt/archive"));
    }

    #[test]
    fn cmdline_joins_the_recorded_argv() {
        // The capture scrubs each argv to one fake word plus the NUL the
        // kernel keeps after it (decision 0007).
        assert_eq!(
            parse_pid_cmdline("proc-a-1\0"),
            Some("proc-a-1".to_string())
        );
        assert_eq!(
            parse_pid_cmdline("ztop\0--watch\0\0"),
            Some("ztop --watch".to_string())
        );
        // Kernel threads have an empty file: no command line, not an
        // empty one.
        assert_eq!(parse_pid_cmdline(""), None);
    }

    #[test]
    fn pid_io_parses_read_and_write_bytes_and_rejects_partial_files() {
        let text = "rchar: 1000\nwchar: 2000\nread_bytes: 4096\nwrite_bytes: 8192\ncancelled_write_bytes: 0\n";
        let io = parse_pid_io(text).expect("io parses");
        assert_eq!(io.read_bytes, 4096);
        assert_eq!(io.write_bytes, 8192);
        // A file missing either counter is unusable, not half-known.
        assert!(parse_pid_io("rchar: 1000\n").is_none());
        assert!(parse_pid_io("read_bytes: not-a-number\nwrite_bytes: 8\n").is_none());
        assert!(parse_pid_io("").is_none());
    }

    #[test]
    fn io_rates_needs_both_samples_and_a_positive_interval() {
        let now = PidIo {
            read_bytes: 3_000_000,
            write_bytes: 2_000,
        };
        let old = PidIo {
            read_bytes: 1_000_000,
            write_bytes: 6_000,
        };
        let (read, write) = io_rates(Some(now), Some(old), Some(2.0));
        assert_eq!(read, Some(1_000_000.0));
        assert_eq!(write, Some(0.0)); // counters never go backwards
        assert_eq!(io_rates(Some(now), None, Some(2.0)), (None, None));
        assert_eq!(io_rates(None, Some(old), Some(2.0)), (None, None));
        assert_eq!(io_rates(Some(now), Some(old), None), (None, None));
        assert_eq!(io_rates(Some(now), Some(old), Some(0.0)), (None, None));
    }

    #[test]
    fn meminfo_parses_kib_and_derives_available() {
        let text = "MemTotal:       16366640 kB \
                    \nMemFree:        12997176 kB \
                    \nMemAvailable:   14948708 kB \
                    \nBuffers:          137460 kB \
                    \nSwapTotal:       3145724 kB \
                    \nSwapFree:        3145724 kB \
                    \nHugePages_Total:       0\n";
        let mem = parse_proc_meminfo(text).expect("meminfo parses");
        assert_eq!(mem.total, 16366640 * 1024);
        assert_eq!(mem.available, 14948708 * 1024);
        assert_eq!(mem.free, Some(12997176 * 1024));
        assert_eq!(mem.swap_total, 3145724 * 1024);
        assert_eq!(mem.swap_free, 3145724 * 1024);
    }

    #[test]
    fn meminfo_falls_back_from_available_to_free() {
        let text = "MemTotal:       1000 kB\nMemFree:         250 kB\n";
        let mem = parse_proc_meminfo(text).expect("meminfo parses");
        assert_eq!(mem.available, 250 * 1024);
        let memory = memory_from(mem);
        assert_eq!(memory.used, Metric::available(750.0 * 1024.0, Unit::Bytes));
    }

    #[test]
    fn meminfo_needs_total() {
        assert!(parse_proc_meminfo("MemFree: 1 kB\n").is_none());
        assert!(parse_proc_meminfo("").is_none());
    }

    #[test]
    fn memory_metrics_map_from_meminfo() {
        let mem = ProcMem {
            total: 1000 * 1024,
            available: 800 * 1024,
            free: Some(700 * 1024),
            buffers: Some(30 * 1024),
            shared: Some(10 * 1024),
            cache: Some(200 * 1024),
            swap_total: 100 * 1024,
            swap_free: 60 * 1024,
        };
        let memory = memory_from(mem);
        assert_eq!(
            memory.total,
            Metric::available(1000.0 * 1024.0, Unit::Bytes)
        );
        assert_eq!(memory.used, Metric::available(200.0 * 1024.0, Unit::Bytes));
        assert_eq!(memory.free, Metric::available(700.0 * 1024.0, Unit::Bytes));
        assert_eq!(
            memory.swap_total,
            Metric::available(100.0 * 1024.0, Unit::Bytes)
        );
        assert_eq!(
            memory.swap_used,
            Metric::available(40.0 * 1024.0, Unit::Bytes)
        );
        assert_eq!(memory.compressed, Metric::unavailable(Unit::Bytes));
    }

    #[test]
    fn loadavg_needs_three_numbers() {
        assert_eq!(
            parse_proc_loadavg("1.93 0.57 0.20 1/269 3401\n"),
            Some([1.93, 0.57, 0.20])
        );
        assert!(parse_proc_loadavg("1.93 0.57\n").is_none());
        assert!(parse_proc_loadavg("a b c\n").is_none());
    }

    #[test]
    fn uptime_takes_the_first_field() {
        assert_eq!(parse_proc_uptime("61.77 110.52\n"), Some(61.77));
        assert_eq!(parse_proc_uptime("5\n"), Some(5.0));
        assert!(parse_proc_uptime("\n").is_none());
    }

    #[test]
    fn pressure_reads_some_and_full_averages() {
        let text = "some avg10=0.12 avg60=0.34 avg300=0.56 total=78901234\n\
                    full avg10=1.23 avg60=4.56 avg300=7.89 total=12345\n";
        let psi = parse_pressure(text).expect("parses");
        assert_eq!(psi.some.ten, 0.12);
        assert_eq!(psi.some.sixty, 0.34);
        assert_eq!(psi.some.three_hundred, 0.56);
        let full = psi.full.expect("full");
        assert_eq!(full.ten, 1.23);
        assert_eq!(full.three_hundred, 7.89);
    }

    #[test]
    fn pressure_cpu_has_no_full_line() {
        let psi =
            parse_pressure("some avg10=3.50 avg60=2.00 avg300=1.00 total=9\n").expect("parses");
        assert_eq!(psi.some.ten, 3.5);
        assert!(psi.full.is_none());
    }

    #[test]
    fn pressure_rejects_truncated_or_unknown_text() {
        // Missing `some` line: the struct has no honest value.
        assert!(parse_pressure("full avg10=1.0 avg60=0.0 avg300=0.0 total=1\n").is_none());
        // A field the parser does not know must not be silently skipped.
        assert!(parse_pressure("some avg10=1.0 avg60=0.0 avgX=0.0 total=1\n").is_none());
        // A value that does not parse.
        assert!(parse_pressure("some avg10=x avg60=0.0 avg300=0.0 total=1\n").is_none());
        // Unknown kind line.
        assert!(parse_pressure("odd avg10=1.0 avg60=0.0 avg300=0.0 total=1\n").is_none());
        // Empty.
        assert!(parse_pressure("").is_none());
    }

    /// The cgroup reader names the common runtimes and nothing else:
    /// each layout parses to the right runtime and id, and host-shaped
    /// paths (services, sessions, the root) stay `None`.
    #[test]
    fn detect_container_names_the_common_runtimes_and_nothing_else() {
        let full = "4a2b1c9d8e7f00112233445566778899aabbccddeeff0011";
        // v1 hierarchy line with the full id under docker/.
        let got = detect_container(&format!("12:pids:/docker/{full}\n")).expect("docker v1");
        assert_eq!(got.runtime, "docker");
        assert_eq!(got.id, "4a2b1c9d8e7f");
        // v2 line with the systemd scope shape.
        let got = detect_container(&format!("0::/system.slice/docker-{full}.scope\n"))
            .expect("docker scope");
        assert_eq!(got.runtime, "docker");
        assert_eq!(got.id, "4a2b1c9d8e7f");
        // Podman's libpod scope.
        let got = detect_container(&format!(
            "0::/user.slice/user-1000.slice/user@1000.service/libpod-{full}.scope\n"
        ))
        .expect("podman");
        assert_eq!(got.runtime, "podman");
        assert_eq!(got.id, "4a2b1c9d8e7f");
        // containerd and cri-o behind Kubernetes.
        let got = detect_container(&format!(
            "0::/kubepods.slice/kubepods-burstable.slice/cri-containerd-{full}.scope\n"
        ))
        .expect("containerd");
        assert_eq!(got.runtime, "containerd");
        let got =
            detect_container(&format!("0::/kubepods.slice/crio-{full}.scope\n")).expect("cri-o");
        assert_eq!(got.runtime, "cri-o");
        // LXC keeps a name, not a hex id.
        let got = detect_container("0::/lxc/web-frontend\n").expect("lxc");
        assert_eq!(got.runtime, "lxc");
        assert_eq!(got.id, "web-frontend");
        // systemd-nspawn machines.
        let got = detect_container("0::/machine.slice/machine-buildvm.scope\n").expect("nspawn");
        assert_eq!(got.runtime, "systemd-nspawn");
        assert_eq!(got.id, "buildvm");
        // Host-shaped paths name nothing.
        assert!(detect_container("12:pids:/system.slice/sshd.service\n").is_none());
        assert!(detect_container("0::/user.slice/user-1000.slice/session-2.scope\n").is_none());
        assert!(detect_container("0::/\n").is_none());
        // An unreadable file never reaches here, but an empty string is
        // the same as nothing.
        assert!(detect_container("").is_none());
    }

    #[test]
    fn diskstats_converts_sectors_to_bytes() {
        let text = "   8       0 sda 18342 630 1474182 10527 7429 6385 7098027 44835 0 12520 55372 \
                    \n   8       1 sda1 154 13 1332 12 2 0 2 8 0 18 20 \
                    \nnot a diskstats line \
                    \n";
        let disks = parse_proc_diskstats(text, &std::collections::HashMap::new());
        assert_eq!(disks.len(), 2);
        assert_eq!(disks[0].name, "sda");
        assert_eq!(disks[0].read_bytes, 1474182 * 512);
        assert_eq!(disks[0].write_bytes, 7098027 * 512);
        assert_eq!(disks[1].name, "sda1");
    }

    #[test]
    fn counter_rate_needs_previous_and_positive_interval() {
        assert_eq!(counter_rate(10, None, Some(1.0)), None);
        assert_eq!(counter_rate(10, Some(0), Some(0.0)), None);
        assert_eq!(counter_rate(10, Some(0), None), None);
        assert_eq!(counter_rate(10, Some(4), Some(2.0)), Some(3.0));
        // A counter that went backwards reports zero, not a negative rate.
        assert_eq!(counter_rate(4, Some(10), Some(2.0)), Some(0.0));
    }

    #[test]
    fn net_dev_parses_interfaces_and_skips_headers() {
        let text = "Inter-|   Receive                        \
                    \n face |bytes    packets errs drop fifo frame \
                    \n    lo: 34497 34071 0 0 0 0 0 0 34497 34071 0 0 0 0 0 0 \
                    \n  eth0: 265744198 29836 0 0 0 0 0 0 1193601 10693 0 0 0 0 0 0\n";
        let interfaces = parse_proc_net_dev(text);
        assert_eq!(interfaces.len(), 2);
        assert_eq!(interfaces[0].name, "lo");
        assert_eq!(interfaces[1].name, "eth0");
        assert_eq!(interfaces[1].rx_bytes, 265744198);
        assert_eq!(interfaces[1].rx_packets, 29836);
        assert_eq!(interfaces[1].tx_bytes, 1193601);
        assert_eq!(interfaces[1].tx_packets, 10693);
    }

    #[test]
    fn pid_status_reads_the_fields_collectors_use() {
        let text = "Name:\tproc-a-1 \
                    \nState:\tS (sleeping) \
                    \nPPid:\t0 \
                    \nUid:\t0\t0\t0\t0 \
                    \nVmSize:\t   25700 kB \
                    \nVmRSS:\t   17044 kB \
                    \nThreads:\t1\n";
        let status = parse_pid_status(text);
        assert_eq!(status.name, "proc-a-1");
        assert_eq!(status.state.as_deref(), Some("S"));
        assert_eq!(status.parent, Some(0));
        assert_eq!(status.uid, Some(0));
        assert_eq!(status.vm_size, 25700 * 1024);
        assert_eq!(status.vm_rss, 17044 * 1024);
        assert_eq!(status.threads, 1);
    }

    #[test]
    fn pid_status_tolerates_missing_fields() {
        let status = parse_pid_status("VmPeak:\t   100 kB\n");
        assert_eq!(status.name, "");
        assert_eq!(status.state, None);
        assert_eq!(status.parent, None);
        assert_eq!(status.uid, None);
        assert_eq!(status.threads, 0);
    }

    #[test]
    fn pid_stat_skips_the_parenthesised_command() {
        // Kernel stat fields after `)`: state(0) ppid(1) pgrp(2) session(3)
        // tty_nr(4) tpgid(5) flags(6) minflt(7) cminflt(8) majflt(9)
        // cmajflt(10) utime(11) stime(12) cutime(13) cstime(14) priority(15)
        // nice(16) num_threads(17) itrealvalue(18) starttime(19) ...
        // processor at index 36.
        let line = "1 (proc-a-1) S 0 1 1 0 -1 4194560 37747 373471 29 0 151 189 395 371 371 20 0 1 40 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n";
        let stat = parse_pid_stat(line).expect("stat parses");
        assert_eq!(stat.utime_jiffies, 151);
        assert_eq!(stat.stime_jiffies, 189);
        assert_eq!(stat.priority, 371);
        assert_eq!(stat.nice, 20);
        assert_eq!(stat.start_jiffies, 40);
        assert_eq!(stat.processor, 0);
    }

    #[test]
    fn pid_stat_handles_commands_with_parentheses() {
        let line = "7 ((sd-pam) ) S 1 1 1 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 44 70000 100 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n";
        let stat = parse_pid_stat(line).expect("stat parses");
        assert_eq!(stat.utime_jiffies, 0);
        assert_eq!(stat.stime_jiffies, 0);
        assert!(parse_pid_stat("no parens here\n").is_none());
    }

    /// Regression (audit M9): every file in every hwmon and power-supply
    /// directory was read on each sample, though the parsers use a few.
    #[test]
    fn only_the_attributes_the_parsers_use_are_read() {
        for name in ["name", "temp1_input", "temp12_label", "fan2_input"] {
            assert!(hwmon_file_is_read(name), "{name}");
        }
        for name in [
            "temp1_max",
            "temp1_crit_alarm",
            "fan1_min",
            "in0_input",
            "power1_average",
            "uevent",
            "temp_input",
            "tempx_input",
        ] {
            assert!(!hwmon_file_is_read(name), "{name}");
        }
        for name in [
            "capacity",
            "scope",
            "status",
            "power_now",
            "current_now",
            "voltage_now",
        ] {
            assert!(power_supply_file_is_read(name), "{name}");
        }
        for name in ["uevent", "serial_number", "model_name", "charge_full"] {
            assert!(!power_supply_file_is_read(name), "{name}");
        }
        // Everything the parsers read passes the filters.
        let files = [
            ("name", "coretemp"),
            ("temp1_input", "42000"),
            ("temp1_label", "Package id 0"),
            ("fan1_input", "1200"),
        ];
        assert!(files.iter().all(|(name, _)| hwmon_file_is_read(name)));
    }

    #[test]
    fn hwmon_groups_inputs_under_one_chip_label() {
        let files = vec![
            ("fan1_input".to_string(), "1200\n".to_string()),
            ("name".to_string(), "coretemp\n".to_string()),
            ("temp1_input".to_string(), "45000\n".to_string()),
            ("temp1_label".to_string(), "Package id 0\n".to_string()),
            ("temp2_input".to_string(), "41500\n".to_string()),
        ];
        let (temps, fans) = parse_hwmon("hwmon0", &files);
        assert_eq!(temps.len(), 2);
        assert_eq!(temps[0].label, "Package id 0");
        assert_eq!(temps[0].celsius, Metric::available(45.0, Unit::Celsius));
        assert_eq!(temps[1].label, "coretemp");
        assert_eq!(temps[1].celsius, Metric::available(41.5, Unit::Celsius));
        assert_eq!(fans.len(), 1);
        assert_eq!(fans[0].label, "coretemp");
        assert_eq!(
            fans[0].rpm,
            Metric::available(1200.0, Unit::RevolutionsPerMinute)
        );
    }

    /// Regression: labels were looked up by a sensor's place in a list
    /// sorted as text, so a gap in the numbers, or a tenth sensor, gave a
    /// reading the label of another.
    #[test]
    fn hwmon_labels_follow_the_sensor_number() {
        let label = |number: u32| {
            (
                format!("temp{number}_label"),
                format!("Core {}\n", number - 2),
            )
        };
        let input = |number: u32| (format!("temp{number}_input"), format!("{number}000\n"));
        let mut files = vec![("name".to_string(), "coretemp\n".to_string())];
        // No temp1 and no temp4, and past nine.
        for number in [2, 3, 5, 6, 7, 8, 9, 10, 11] {
            files.extend([input(number), label(number)]);
        }
        files.sort();
        let (temps, _) = parse_hwmon("hwmon0", &files);
        let read: Vec<(String, f64)> = temps
            .into_iter()
            .map(|sensor| (sensor.label, sensor.celsius.value))
            .collect();
        let expected: Vec<(String, f64)> = [2, 3, 5, 6, 7, 8, 9, 10, 11]
            .map(|number| (format!("Core {}", number - 2), f64::from(number)))
            .to_vec();
        assert_eq!(read, expected);
    }

    /// Regression: a wireless mouse's battery showed as the battery of a
    /// desktop that has none.
    #[test]
    fn a_peripherals_battery_is_not_the_hosts() {
        let supply = |scope: &str| {
            parse_power_supply(&[
                ("capacity".to_string(), "55\n".to_string()),
                ("scope".to_string(), format!("{scope}\n")),
            ])
        };
        assert!(supply("Device").is_none());
        assert!(supply("System").is_some());
    }

    #[test]
    fn hwmon_ignores_non_input_and_garbage_files() {
        let files = vec![
            ("temp1_max".to_string(), "90000\n".to_string()),
            ("temp2_input".to_string(), "not a number\n".to_string()),
            ("power1_input".to_string(), "1000\n".to_string()),
        ];
        let (temps, fans) = parse_hwmon("acpitz", &files);
        assert!(temps.is_empty());
        assert!(fans.is_empty());
    }

    #[test]
    fn power_supply_reads_capacity_and_power() {
        let files = vec![
            ("capacity".to_string(), "80\n".to_string()),
            ("power_now".to_string(), "12000000\n".to_string()),
            ("status".to_string(), "Discharging\n".to_string()),
        ];
        let battery = parse_power_supply(&files).expect("a battery");
        assert_eq!(battery.percent, Metric::available(80.0, Unit::Percent));
        assert_eq!(battery.power_watts, Metric::available(12.0, Unit::Watts));
        assert_eq!(battery.state, BatteryState::Discharging);
    }

    #[test]
    fn power_supply_tolerates_missing_files() {
        let files = vec![("capacity".to_string(), "55\n".to_string())];
        let battery = parse_power_supply(&files).expect("a battery");
        assert_eq!(battery.power_watts, Metric::unavailable(Unit::Watts));
        assert_eq!(battery.state, BatteryState::Unknown);

        // A mains adapter has no capacity and is not a battery.
        let files = vec![("online".to_string(), "1\n".to_string())];
        assert!(parse_power_supply(&files).is_none());
    }

    #[test]
    fn battery_state_maps_known_words() {
        assert_eq!(battery_state("Charging\n"), BatteryState::Charging);
        assert_eq!(battery_state("Discharging\n"), BatteryState::Discharging);
        assert_eq!(battery_state("Full\n"), BatteryState::Full);
        assert_eq!(battery_state("Unknown\n"), BatteryState::Unknown);
    }

    #[test]
    fn process_row_uses_status_and_comm() {
        let status = PidStatus {
            name: "proc-a-1".to_string(),
            state: Some("S".to_string()),
            parent: Some(0),
            uid: Some(0),
            vm_size: 25700 * 1024,
            vm_rss: 17044 * 1024,
            threads: 1,
        };
        let data = PidData {
            status: Some(status),
            stat: None,
            comm: Some("proc-a-1\n".to_string()),
            command: None,
            io: None,
            statm: None,
            ..Default::default()
        };
        let row = process_row(1, &data, 16366640 * 1024, 0.0, None);
        assert_eq!(row.pid, 1);
        assert_eq!(row.name, "proc-a-1");
        assert_eq!(row.state, "S");
        assert_eq!(row.user, "0");
        assert_eq!(row.parent, Some(0));
        assert_eq!(row.virtual_bytes, 25700 * 1024);
        assert_eq!(row.resident_bytes, 17044 * 1024);
        assert_eq!(row.threads, 1);
        // Pid 1 has parent 0 but is not a kernel thread (audit F-24).
        assert!(!row.kernel_thread);
        assert!(!row.is_thread);
    }

    /// A task entry is a thread row: it flags `is_thread`, points its
    /// parent at the thread group (a task's own `PPid` is the group's
    /// parent, so the group travels with the entry), and never flags
    /// `kernel_thread` — threads are filtered by the threads toggle.
    #[test]
    fn process_row_marks_thread_entries() {
        let status = PidStatus {
            name: "worker-a".to_string(),
            state: Some("R".to_string()),
            parent: Some(2), // the group's own parent, not the group
            uid: Some(1000),
            vm_size: 0,
            vm_rss: 4096,
            threads: 1,
        };
        let data = PidData {
            status: Some(status),
            comm: Some("worker-a\n".to_string()),
            is_thread: true,
            tgid: Some(300),
            ..Default::default()
        };
        let row = process_row(301, &data, 1000 * 1024, 0.0, None);
        assert!(row.is_thread);
        assert!(!row.kernel_thread);
        assert_eq!(row.parent, Some(300));
    }

    #[test]
    fn process_row_falls_back_to_comm() {
        let data = PidData {
            status: None,
            stat: None,
            comm: Some("worker-a\n".to_string()),
            command: None,
            io: None,
            statm: None,
            ..Default::default()
        };
        let row = process_row(9, &data, 1000 * 1024, 0.0, None);
        assert_eq!(row.name, "worker-a");
        assert_eq!(row.state, "?");
        assert_eq!(row.user, "?");
        assert_eq!(row.parent, None);
    }

    #[test]
    fn process_row_falls_back_when_names_are_missing() {
        let data = PidData::default();
        let row = process_row(42, &data, 0, 0.0, None);
        assert_eq!(row.name, "pid-42");
        assert_eq!(row.state, "?");
        assert_eq!(row.user, "?");
        assert_eq!(row.parent, None);
        assert_eq!(row.mem_percent, 0.0);
    }

    #[test]
    fn core_percents_reports_zero_without_history() {
        let core = CpuTimes {
            user: 10.0,
            system: 2.0,
            nice: 0.0,
            idle: 8.0,
            io_wait: 0.0,
            irq: 0.0,
            soft_irq: 0.0,
            steal: 0.0,
            guest: 0.0,
        };
        let cores = vec![core];
        // No previous sample: nothing to measure against.
        assert_eq!(core_percents(&cores, &[], 10.0), vec![0.0]);
        // A non-positive interval carries no signal either.
        assert_eq!(core_percents(&cores, &cores, 0.0), vec![0.0]);
    }

    #[test]
    fn core_percents_measures_each_core_independently() {
        let idle = || CpuTimes {
            user: 0.0,
            system: 0.0,
            nice: 0.0,
            idle: 10.0,
            io_wait: 0.0,
            irq: 0.0,
            soft_irq: 0.0,
            steal: 0.0,
            guest: 0.0,
        };
        let old = vec![idle(), idle()];
        let new = vec![
            CpuTimes {
                user: 5.0,
                idle: 15.0,
                ..idle()
            },
            CpuTimes {
                idle: 20.0,
                ..idle()
            },
        ];
        let percents = core_percents(&new, &old, 10.0);
        assert_eq!(percents.len(), 2);
        // First core: 5s busy of a 10s interval; second core stayed idle.
        assert!((percents[0] - 50.0).abs() < 1e-9, "got {}", percents[0]);
        assert!((percents[1] - 0.0).abs() < 1e-9, "got {}", percents[1]);
    }

    #[test]
    fn core_percents_clamps_counter_resets() {
        let heavy = CpuTimes {
            user: 10.0,
            system: 2.0,
            nice: 0.0,
            idle: 10.0,
            io_wait: 0.0,
            irq: 0.0,
            soft_irq: 0.0,
            steal: 0.0,
            guest: 0.0,
        };
        let reset = CpuTimes {
            user: 5.0,
            system: 2.0,
            idle: 8.0,
            ..heavy
        };
        // Counters went backwards (reboot or cgroup reset): clamp to 0.
        let percents = core_percents(&[reset], &[heavy], 10.0);
        assert_eq!(percents, vec![0.0]);
    }
}
