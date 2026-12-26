// SPDX-License-Identifier: MIT OR Apache-2.0
//! The data model every part of zTop shares.
//!
//! Metrics carry their unit and their availability, because parity with
//! `htop` and `asitop` means several values exist only on one platform: an
//! absent source is modelled as an unavailable metric, not a missing field,
//! so layouts keep their place and the UI shows an explicit gap instead of
//! silently shifting rows.

use serde::{Deserialize, Serialize};

/// One measured value: the number, its unit, and whether the host provides it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Metric {
    pub value: f64,
    pub unit: Unit,
    pub available: bool,
}

impl Metric {
    /// A value the host actually reported.
    pub fn available(value: f64, unit: Unit) -> Self {
        Self {
            value,
            unit,
            available: true,
        }
    }

    /// A value this platform does not provide; renders as a dash, keeps its slot.
    pub fn unavailable(unit: Unit) -> Self {
        Self {
            value: 0.0,
            unit,
            available: false,
        }
    }
}

/// The default metric is the explicitly unavailable one.
///
/// Structs that derive `Default` and own metrics (such as [`Sensors`]) get
/// present-but-unavailable slots, so layouts keep their place on hosts that
/// do not provide a source (decision 0009).
impl Default for Metric {
    fn default() -> Self {
        Self::unavailable(Unit::Count)
    }
}

/// Physical unit of a [`Metric`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Percent,
    Bytes,
    BytesPerSecond,
    Hertz,
    Celsius,
    Watts,
    RevolutionsPerMinute,
    Seconds,
    Count,
}

/// CPU time per state, in seconds, for one core or the whole package.
///
/// Linux-only states stay zero on macOS; macOS-only states would need their
/// own fields and are added with the macOS collector (M2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuTimes {
    pub user: f64,
    pub system: f64,
    pub nice: f64,
    pub idle: f64,
    pub io_wait: f64,
    pub irq: f64,
    pub soft_irq: f64,
    pub steal: f64,
    pub guest: f64,
}

impl CpuTimes {
    /// Total busy time (everything but idle).
    ///
    /// `guest` is deliberately left out: the kernel already counts guest
    /// time inside `user`, so adding both would double-count it.
    pub fn busy(&self) -> f64 {
        self.user + self.system + self.nice + self.io_wait + self.irq + self.soft_irq + self.steal
    }

    /// Total observed time: [`CpuTimes::busy`] plus idle.
    pub fn total(&self) -> f64 {
        self.busy() + self.idle
    }
}

/// Per-core busy percentages between the previous and current core times.
///
/// Index `i` pairs `current[i]` with `previous[i]`; a core without a
/// previous reading reports 0.0, as does a non-positive interval. The
/// result is clamped to 0..=100 so counter resets cannot produce
/// negative values. Shared by the Linux and macOS collectors, whose
/// CPU counters are cumulative in the same way.
pub fn core_percents(current: &[CpuTimes], previous: &[CpuTimes], interval_secs: f64) -> Vec<f64> {
    if interval_secs <= 0.0 {
        return vec![0.0; current.len()];
    }
    current
        .iter()
        .enumerate()
        .map(|(index, now)| {
            let Some(old) = previous.get(index) else {
                return 0.0;
            };
            let busy = now.busy() - old.busy();
            let total = now.total() - old.total();
            if total <= 0.0 {
                0.0
            } else {
                (busy / total * 100.0).clamp(0.0, 100.0)
            }
        })
        .collect()
}

/// Per-core busy time split by state, in percent of the interval.
///
/// Index `i` pairs `current[i]` with `previous[i]`; a core without a
/// previous reading, a non-positive interval, or a total that did not
/// advance reports all-zero shares, matching [`core_percents`]. Each
/// state's share is its delta divided by the core's total delta, so the
/// shares plus idle sum to about 100. Shared by the Linux and macOS
/// collectors; a macOS delta only ever fills `user` and `system`.
pub fn core_state_percents(
    current: &[CpuTimes],
    previous: &[CpuTimes],
    interval_secs: f64,
) -> Vec<CpuTimes> {
    if interval_secs <= 0.0 {
        return vec![CpuTimes::default(); current.len()];
    }
    current
        .iter()
        .enumerate()
        .map(|(index, now)| {
            let Some(old) = previous.get(index) else {
                return CpuTimes::default();
            };
            let total = now.total() - old.total();
            if total <= 0.0 {
                return CpuTimes::default();
            }
            let share = |now_value: f64, old_value: f64| {
                ((now_value - old_value) / total * 100.0).clamp(0.0, 100.0)
            };
            CpuTimes {
                user: share(now.user, old.user),
                system: share(now.system, old.system),
                nice: share(now.nice, old.nice),
                idle: share(now.idle, old.idle),
                io_wait: share(now.io_wait, old.io_wait),
                irq: share(now.irq, old.irq),
                soft_irq: share(now.soft_irq, old.soft_irq),
                steal: share(now.steal, old.steal),
                guest: share(now.guest, old.guest),
            }
        })
        .collect()
}

/// Per-core CPU rates measured between two samples: the busy percentage
/// and the matching per-state shares, one entry per core. The macOS
/// collector hands this pair to [`sample_from_parts`] as one value so
/// neither is passed without the other.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpuRates {
    /// Busy percentage per core, 0..=100.
    pub busy_percent: Vec<f64>,
    /// Per-state shares per core, in percent of the interval.
    pub state_percent: Vec<CpuTimes>,
}

/// One sample of one host: a consistent snapshot at one instant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    pub hostname: String,
    /// The operating system name and kernel version, when the platform
    /// reports it, such as "Linux 6.8.0-45" or "Darwin 24.0.0". Empty
    /// for samples recorded before this field existed.
    #[serde(default)]
    pub system: String,
    /// Total threads on the host, when the platform reports them. Linux
    /// reads the scheduling-entity total from `/proc/loadavg`; macOS sums
    /// the per-process counts.
    #[serde(default)]
    pub threads: Metric,
    /// Kernel threads (Linux: the processes the kernel flags as its own).
    /// Unavailable on macOS.
    #[serde(default)]
    pub kernel_threads: Metric,
    pub cpu: Cpu,
    pub memory: Memory,
    /// 1, 5 and 15 minute load averages.
    pub load_avg: [f64; 3],
    pub uptime: Metric,
    pub processes: Vec<Process>,
    /// Lifetime IO counters per block device.
    pub disks: Vec<Disk>,
    /// Lifetime counters per network interface.
    pub net: Vec<NetIf>,
    /// Temperatures, fans and battery, when the host provides them.
    pub sensors: Sensors,
    /// Pressure stall information (Linux `/proc/pressure`): how much of
    /// the recent wall time tasks stalled waiting for cpu, memory and
    /// i/o. `None` when the kernel does not expose it or a file is
    /// unreadable.
    ///
    /// Defaults so samples recorded before this field existed still
    /// deserialize.
    #[serde(default)]
    pub pressure: Option<Pressure>,
    /// Apple Silicon–specific metrics (clusters, GPU, power, thermal
    /// pressure).  Unavailable on non-Apple Silicon and on Linux.
    ///
    /// Defaults so samples recorded before this field existed still
    /// deserialize.
    #[serde(default)]
    pub apple_silicon: AppleSilicon,
    /// Discrete GPUs (Linux: NVIDIA via NVML loaded at runtime and AMD
    /// via sysfs; macOS reports none today). Empty when the host has no
    /// discrete GPU or the driver is not loadable.
    ///
    /// Defaults so samples recorded before this field existed still
    /// deserialize.
    #[serde(default)]
    pub gpus: Vec<Gpu>,
}

impl Sample {
    /// A copy without the process list, which is most of a sample's
    /// size. Naming every field means a new one cannot be forgotten
    /// here, and the list is never copied only to be dropped.
    pub fn without_processes(&self) -> Self {
        let Self {
            timestamp_ms,
            hostname,
            system,
            threads,
            kernel_threads,
            cpu,
            memory,
            load_avg,
            uptime,
            processes: _,
            disks,
            net,
            sensors,
            pressure,
            apple_silicon,
            gpus,
        } = self;
        Self {
            timestamp_ms: *timestamp_ms,
            hostname: hostname.clone(),
            system: system.clone(),
            threads: *threads,
            kernel_threads: *kernel_threads,
            cpu: cpu.clone(),
            memory: memory.clone(),
            load_avg: *load_avg,
            uptime: *uptime,
            processes: Vec::new(),
            disks: disks.clone(),
            net: net.clone(),
            sensors: sensors.clone(),
            pressure: *pressure,
            apple_silicon: apple_silicon.clone(),
            gpus: gpus.clone(),
        }
    }
}

/// One resource's pressure stall percentages: the share of wall time in
/// which at least one task (`some`) or every non-idle task (`full`)
/// stalled, averaged over 10 seconds, 1 minute and 5 minutes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Psi {
    pub some: PsiAvg,
    /// The kernel reports no `full` line for cpu.
    pub full: Option<PsiAvg>,
}

/// The three averages of one pressure stall kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PsiAvg {
    pub ten: f64,
    pub sixty: f64,
    pub three_hundred: f64,
}

/// Pressure stall information for the three resources.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Pressure {
    pub cpu: Psi,
    pub memory: Psi,
    pub io: Psi,
}

/// Lifetime IO counters of one block device, in bytes.
///
/// `/proc/diskstats` counts sectors; collectors convert with the
/// traditional 512-byte sector the kernel counts in, regardless of the
/// device's real sector size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    /// Kernel device name, e.g. `sda` or `nvme0n1`.
    pub name: String,
    pub read_bytes: u64,
    pub write_bytes: u64,
    /// Mount point (e.g. `/`, `/home`). Empty when unavailable.
    pub mount: String,
    /// Total capacity in bytes (from `statvfs`; 0 when unavailable).
    pub total_bytes: u64,
    /// Used capacity in bytes.
    pub used_bytes: u64,
    /// Usage percentage (0–100).
    pub usage_pct: f64,
    /// Disk read rate in bytes per second between two live samples;
    /// `None` for fixtures and a collector's first sample, like the
    /// per-process rates.
    pub read_rate: Option<f64>,
    /// Disk write rate in bytes per second between two live samples.
    pub write_rate: Option<f64>,
}

/// Lifetime counters of one network interface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetIf {
    /// Interface name as the kernel reports it, e.g. `eth0`.
    pub name: String,
    pub rx_bytes: u64,
    pub rx_packets: u64,
    pub tx_bytes: u64,
    pub tx_packets: u64,
    /// Receive rate in bytes per second between two live samples;
    /// `None` for fixtures and a collector's first sample.
    pub rx_rate: Option<f64>,
    /// Transmit rate in bytes per second between two live samples.
    pub tx_rate: Option<f64>,
}

/// One discrete GPU as the platform reports it.
///
/// Every metric is a [`Metric`], so a card that does not expose a value
/// (fanless cards, power without the NVML permission) shows `-` rather
/// than a zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gpu {
    /// What the platform calls the card, e.g. the NVML product name or
    /// `AMD GPU (card1)`.
    pub name: String,
    /// Utilization of the GPU's compute engines, 0–100%.
    pub utilization: Metric,
    /// Memory in use.
    pub memory_used: Metric,
    /// Memory installed on the card.
    pub memory_total: Metric,
    /// Board power draw.
    pub watts: Metric,
    /// Core temperature.
    pub temperature: Metric,
    /// Cooling fan speed as a percent of maximum.
    pub fan_percent: Metric,
}

/// One temperature reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempSensor {
    /// Where the reading comes from, e.g. a chip or zone label.
    pub label: String,
    pub celsius: Metric,
}

/// One fan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fan {
    /// Where the reading comes from, e.g. a chip or sensor label.
    pub label: String,
    pub rpm: Metric,
}

/// Charge state of a battery, as the kernel reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryState {
    Charging,
    Discharging,
    Full,
    Unknown,
}

/// One battery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Battery {
    pub percent: Metric,
    /// Current power draw; often unavailable on desktops and servers.
    pub power_watts: Metric,
    pub state: BatteryState,
}

/// Temperatures, fans, battery and power.
///
/// An empty group means the host has none of them (or no driver exposes
/// them); lists are genuinely empty and an absent battery is `None`, not
/// unavailable placeholders. Power metrics are per-source: unavailable when
/// the platform has no unprivileged source for them (decision 0009),
/// never faked.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sensors {
    pub temps: Vec<TempSensor>,
    pub fans: Vec<Fan>,
    pub battery: Option<Battery>,
    /// GPU power draw over the sample interval, where a source exists.
    pub gpu_watts: Metric,
    /// Whole-system power draw, where a source exists (macOS `PSTR`).
    pub system_watts: Metric,
}

/// CPU state for one host: per-core times and, when reported, frequencies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cpu {
    /// Per-core times; index matches the core number on both platforms.
    pub cores: Vec<CpuTimes>,
    /// Per-core CPU utilization in percent over the sample interval.
    ///
    /// Like [`Process::cpu_percent`], rates are measured from the previous
    /// sample: the first sample of a collector, and every fixture replay of
    /// a single capture, reports 0.0 because a lone snapshot has no
    /// interval to average over.
    pub busy_percent: Vec<f64>,
    /// Per-core busy time split by state, in percent of the interval.
    ///
    /// Index matches `cores` and `busy_percent`; each [`CpuTimes`] holds
    /// percentages of the sample interval rather than seconds (so the
    /// states plus idle sum to about 100). A collector's first sample and
    /// every fixture replay of a single capture fill zeros. Captures
    /// recorded before this field existed deserialize as an empty vector.
    #[serde(default)]
    pub state_percent: Vec<CpuTimes>,
    /// Current frequency per core, when the platform reports it.
    pub frequency_mhz: Vec<Metric>,
    /// Core numbers that are offline in this sample (Linux lists only
    /// online CPUs in `/proc/stat`). Their entries in `cores`,
    /// `busy_percent` and `state_percent` are zeros that mean
    /// "unavailable", not idle. Empty, and absent from the JSON, when
    /// every core is online.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offline: Vec<usize>,
}

impl Cpu {
    /// Whether this core is switched off, so that its zeros are no
    /// readings.
    pub fn is_offline(&self, core: usize) -> bool {
        self.offline.contains(&core)
    }

    /// How many cores are running.
    pub fn online_count(&self) -> usize {
        (0..self.busy_percent.len())
            .filter(|core| !self.is_offline(*core))
            .count()
    }

    /// Mean busy percent over the running cores, as the kernel's own
    /// total counts it; `None` without any. A machine with half of its
    /// cores switched off is 100 percent busy when the others are.
    pub fn mean_busy_percent(&self) -> Option<f64> {
        let running = self.online_count();
        // The zeros of the others add nothing to the sum.
        (running > 0).then(|| self.busy_percent.iter().sum::<f64>() / running as f64)
    }
}

/// Memory and swap in bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    pub total: Metric,
    pub used: Metric,
    pub free: Metric,
    /// Kernel buffer cache (Linux `Buffers`); unavailable on macOS.
    pub buffers: Metric,
    /// Shared memory (Linux `Shmem`); unavailable on macOS.
    pub shared: Metric,
    /// Page cache (Linux `Cached`); unavailable on macOS.
    pub cache: Metric,
    pub swap_total: Metric,
    pub swap_used: Metric,
    /// macOS compressed memory; unavailable elsewhere.
    pub compressed: Metric,
}

/// One process as the process table shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    /// Parent pid, when the platform reports it.
    pub parent: Option<u32>,
    pub user: String,
    pub state: String,
    pub name: String,
    /// CPU percent over the sample interval.
    pub cpu_percent: f64,
    pub mem_percent: f64,
    pub virtual_bytes: u64,
    pub resident_bytes: u64,
    pub threads: u32,
    /// Scheduling priority, when the platform reports it (Linux `stat`,
    /// macOS task priority).
    #[serde(default)]
    pub priority: Option<i32>,
    /// Nice value, when the platform reports it (Linux `stat`, macOS
    /// `proc_bsdinfo`).
    #[serde(default)]
    pub nice: Option<i32>,
    /// Shared memory bytes, when the platform reports them (Linux
    /// `statm`).
    #[serde(default)]
    pub shared_bytes: Option<u64>,
    /// Total CPU time (user plus system) since process start, when the
    /// platform reports it.
    #[serde(default)]
    pub total_time_ns: Option<u64>,
    /// Wall-clock start time in Unix seconds, when the platform reports
    /// it.
    #[serde(default)]
    pub start_time_secs: Option<u64>,
    /// Index of the core the process last ran on, when the platform
    /// reports it (Linux `stat`).
    #[serde(default)]
    pub processor: Option<u32>,
    /// Full command line, when the platform reports it (Linux
    /// `/proc/<pid>/cmdline`, macOS `proc_pidpath`). Empty or unreadable
    /// means `None` and the name column shows the short name.
    #[serde(default)]
    pub command: Option<String>,
    /// This row is a thread of the process named by `parent` (the thread
    /// group), not a process of its own (Linux task entries, shown with
    /// the threads toggle).
    #[serde(default)]
    pub is_thread: bool,
    /// This process is a kernel thread: the same set the sample's
    /// `kernel_threads` metric counts (Linux, parent 0 or 2).
    #[serde(default)]
    pub kernel_thread: bool,
    /// Per-process disk I/O, when the platform reports it (Linux).
    pub io: ProcessIo,
    /// The container the process runs in, when its cgroup path names
    /// one (Linux). `None` covers every host process: zTop shows a
    /// container only when the path says so, never by guessing.
    #[serde(default)]
    pub container: Option<Container>,
}

/// One container as the process table and detail screen show it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Container {
    /// The runtime's identifier for the container: the first 12 hex
    /// characters of the full id for docker/podman/containerd/cri-o
    /// (the shape `docker ps` prints), the container or machine name
    /// for LXC and systemd-nspawn.
    pub id: String,
    /// The runtime the cgroup path names: `docker`, `podman`,
    /// `containerd`, `cri-o`, `lxc` or `systemd-nspawn`.
    pub runtime: String,
}

/// Per-process disk I/O counters and rates.
///
/// Totals are the disk bytes the OS reports for the process (on Linux
/// `/proc/<pid>/io`, which excludes cached traffic). Rates are bytes per
/// second between two live samples and stay `None` for fixtures and for
/// a collector's first sample, where there is no interval to measure.
/// Every field is `None` when the platform does not report it, such as
/// macOS today.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ProcessIo {
    /// Disk bytes read since process start, when readable.
    pub read_bytes: Option<u64>,
    /// Disk bytes written since process start, when readable.
    pub write_bytes: Option<u64>,
    /// Disk read rate in bytes per second, when computable.
    pub read_rate: Option<f64>,
    /// Disk write rate in bytes per second, when computable.
    pub write_rate: Option<f64>,
}

// ── Apple Silicon structs ────────────────────────────────────────────

/// One point in the power-history chart.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PowerSample {
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    /// Power in watts.
    pub watts: f64,
}

/// Apple Silicon–specific metrics (E/P clusters, GPU, ANE, power,
/// thermal pressure).  Where the host does not expose a source
/// unprivileged, the field stays unavailable so layouts keep their
/// place (decision 0009).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppleSilicon {
    /// Chip name, e.g. "Apple M3 Pro".  Unavailable on non-Apple Silicon.
    pub chip_name: Option<String>,
    /// Number of E-cores.  Unavailable on non-Apple Silicon.
    pub e_core_count: Metric,
    /// Number of P-cores.  Unavailable on non-Apple Silicon.
    pub p_core_count: Metric,
    /// Number of the cores that newer chips, such as the M5 Pro and the
    /// M6, call "Super", which are not among their P-cores.  Unavailable
    /// on a chip without them, and from an agent older than the field.
    #[serde(default)]
    pub s_core_count: Metric,
    /// E-cluster busy percent over the sample interval.
    pub e_cluster_busy_percent: Metric,
    /// E-cluster frequency in MHz.  Unavailable unprivileged.
    pub e_cluster_frequency_mhz: Metric,
    /// P-cluster busy percent over the sample interval.
    pub p_cluster_busy_percent: Metric,
    /// P-cluster frequency in MHz.  Unavailable unprivileged.
    pub p_cluster_frequency_mhz: Metric,
    /// GPU busy percent over the sample interval.
    pub gpu_busy_percent: Metric,
    /// GPU frequency in MHz.  Unavailable unprivileged.
    pub gpu_frequency_mhz: Metric,
    /// ANE (Neural Engine) power in watts.  Unavailable unprivileged.
    pub ane_watts: Metric,
    /// CPU power in watts (current).  Unavailable unprivileged.
    pub cpu_watts: Metric,
    /// Package power in watts (current).  Unavailable unprivileged.
    pub package_watts: Metric,
    /// Current power in watts (CPU + GPU + ANE + other).
    pub current_watts: Metric,
    /// Average power in watts over the history window.
    pub average_watts: Metric,
    /// Peak power in watts observed during the history window.
    pub peak_watts: Metric,
    /// Thermal pressure level (0 = none, 1 = light, 2 = moderate,
    /// 3 = severe). macOS publishes no level between none and moderate.
    pub thermal_pressure: Metric,
    /// Power-history samples for the chart (most recent last).
    pub power_history: Vec<PowerSample>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_state_percents_split_the_interval() {
        let previous = CpuTimes {
            user: 1.0,
            idle: 9.0,
            ..CpuTimes::default()
        };
        let current = CpuTimes {
            user: 3.0,
            system: 1.0,
            nice: 2.0,
            idle: 12.0,
            ..CpuTimes::default()
        };
        // Deltas: user 2, system 1, nice 2, idle 3 over an 8-second total.
        let shares = core_state_percents(&[current], &[previous], 1.0);
        assert!((shares[0].user - 25.0).abs() < 1e-9);
        assert!((shares[0].system - 12.5).abs() < 1e-9);
        assert!((shares[0].nice - 25.0).abs() < 1e-9);
        assert!((shares[0].idle - 37.5).abs() < 1e-9);
        assert_eq!(shares[0].io_wait, 0.0);
        // No previous reading, no interval, no advancing total: zeros.
        assert_eq!(
            core_state_percents(&[current], &[], 1.0)[0],
            CpuTimes::default()
        );
        assert_eq!(
            core_state_percents(&[current], &[previous], 0.0)[0],
            CpuTimes::default()
        );
        assert_eq!(
            core_state_percents(&[current], &[current], 1.0)[0],
            CpuTimes::default()
        );
    }

    #[test]
    fn metric_availability_is_explicit() {
        let have = Metric::available(42.0, Unit::Celsius);
        let missing = Metric::unavailable(Unit::Celsius);
        assert!(have.available);
        assert!(!missing.available);
        assert_eq!(have.unit, missing.unit);
    }

    #[test]
    fn sample_survives_a_roundtrip() {
        let sample = Sample {
            timestamp_ms: 1_700_000_000_000,
            hostname: "host-a".into(),
            system: "Linux 6.8.0-test".into(),
            threads: Metric::available(48.0, Unit::Count),
            kernel_threads: Metric::available(5.0, Unit::Count),
            cpu: Cpu {
                cores: vec![CpuTimes {
                    user: 1.5,
                    idle: 8.5,
                    ..CpuTimes::default()
                }],
                frequency_mhz: vec![Metric::unavailable(Unit::Hertz)],
                busy_percent: vec![0.0],
                state_percent: vec![CpuTimes::default()],
                offline: Vec::new(),
            },
            memory: Memory {
                total: Metric::available(16.0 * 1024.0 * 1024.0 * 1024.0, Unit::Bytes),
                used: Metric::available(8.0 * 1024.0 * 1024.0 * 1024.0, Unit::Bytes),
                free: Metric::available(8.0 * 1024.0 * 1024.0 * 1024.0, Unit::Bytes),
                buffers: Metric::available(340.0 * 1024.0 * 1024.0, Unit::Bytes),
                shared: Metric::available(89.0 * 1024.0 * 1024.0, Unit::Bytes),
                cache: Metric::available(2.0 * 1024.0 * 1024.0 * 1024.0, Unit::Bytes),
                swap_total: Metric::unavailable(Unit::Bytes),
                swap_used: Metric::unavailable(Unit::Bytes),
                compressed: Metric::unavailable(Unit::Bytes),
            },
            load_avg: [0.5, 0.4, 0.3],
            uptime: Metric::available(1234.0, Unit::Seconds),
            processes: vec![Process {
                pid: 42,
                parent: Some(1),
                user: "alice".into(),
                state: "running".into(),
                name: "kernel_task".into(),
                cpu_percent: 1.0,
                mem_percent: 0.5,
                virtual_bytes: 1 << 30,
                resident_bytes: 1 << 20,
                threads: 4,
                priority: Some(31),
                nice: Some(0),
                shared_bytes: Some(4096),
                total_time_ns: Some(1_000_000_000),
                start_time_secs: Some(1_700_000_000),
                processor: Some(0),
                command: None,
                is_thread: false,
                kernel_thread: false,
                container: None,
                io: ProcessIo {
                    read_bytes: Some(1024),
                    write_bytes: Some(2048),
                    read_rate: Some(10.5),
                    write_rate: Some(20.5),
                },
            }],
            disks: vec![Disk {
                name: "sda".into(),
                read_bytes: 1_474_182 * 512,
                write_bytes: 7_098_027 * 512,
                mount: "/".into(),
                total_bytes: 500_000_000_000,
                used_bytes: 150_000_000_000,
                usage_pct: 30.0,
                read_rate: Some(120_000.0),
                write_rate: Some(45_000.0),
            }],
            net: vec![NetIf {
                name: "eth0".into(),
                rx_bytes: 265_744_198,
                rx_packets: 29_836,
                tx_bytes: 1_193_601,
                tx_packets: 10_693,
                rx_rate: Some(240_000.0),
                tx_rate: Some(60_000.0),
            }],
            sensors: Sensors {
                temps: vec![TempSensor {
                    label: "coretemp".into(),
                    celsius: Metric::available(45.5, Unit::Celsius),
                }],
                fans: vec![],
                battery: Some(Battery {
                    percent: Metric::available(80.0, Unit::Percent),
                    power_watts: Metric::unavailable(Unit::Watts),
                    state: BatteryState::Charging,
                }),
                gpu_watts: Metric::available(8.7, Unit::Watts),
                system_watts: Metric::unavailable(Unit::Watts),
            },
            apple_silicon: AppleSilicon {
                chip_name: Some("Apple M3 Pro".into()),
                e_core_count: Metric::available(4.0, Unit::Count),
                p_core_count: Metric::available(2.0, Unit::Count),
                s_core_count: Metric::available(6.0, Unit::Count),
                e_cluster_busy_percent: Metric::available(25.0, Unit::Percent),
                e_cluster_frequency_mhz: Metric::unavailable(Unit::Hertz),
                p_cluster_busy_percent: Metric::available(60.0, Unit::Percent),
                p_cluster_frequency_mhz: Metric::unavailable(Unit::Hertz),
                gpu_busy_percent: Metric::available(15.0, Unit::Percent),
                gpu_frequency_mhz: Metric::unavailable(Unit::Hertz),
                ane_watts: Metric::unavailable(Unit::Watts),
                cpu_watts: Metric::unavailable(Unit::Watts),
                package_watts: Metric::unavailable(Unit::Watts),
                current_watts: Metric::unavailable(Unit::Watts),
                average_watts: Metric::unavailable(Unit::Watts),
                peak_watts: Metric::unavailable(Unit::Watts),
                thermal_pressure: Metric::available(0.0, Unit::Count),
                power_history: vec![PowerSample {
                    timestamp_ms: 1_700_000_000_000,
                    watts: 5.0,
                }],
            },
            gpus: Vec::new(),
            pressure: None,
        };
        let json = serde_json::to_string(&sample).expect("serialize");
        let back: Sample = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, sample);
    }

    #[test]
    fn an_agent_without_the_super_core_count_is_still_read() {
        let mut old = serde_json::to_value(AppleSilicon::default()).expect("serialize");
        let fields = old.as_object_mut().expect("an object");
        assert!(fields.remove("s_core_count").is_some());
        let read: AppleSilicon = serde_json::from_value(old).expect("deserialize");
        assert_eq!(read, AppleSilicon::default());
    }

    /// Regression: the mean counted a switched-off core as an idle one,
    /// so a machine with half of its cores off never read above 50.
    #[test]
    fn the_mean_leaves_out_cores_that_are_off() {
        let mut cpu = Cpu {
            cores: Vec::new(),
            busy_percent: vec![100.0, 0.0, 80.0, 0.0],
            state_percent: Vec::new(),
            frequency_mhz: Vec::new(),
            offline: Vec::new(),
        };
        assert_eq!(cpu.mean_busy_percent(), Some(45.0));
        cpu.offline = vec![1, 3];
        assert_eq!(cpu.mean_busy_percent(), Some(90.0));
        assert_eq!(cpu.online_count(), 2);
        assert!(cpu.is_offline(3) && !cpu.is_offline(2));
        cpu.offline = vec![0, 1, 2, 3];
        assert_eq!(cpu.mean_busy_percent(), None);
        cpu.busy_percent.clear();
        assert_eq!(cpu.mean_busy_percent(), None);
    }

    #[test]
    fn default_sensors_are_unavailable_metrics() {
        let sensors = Sensors::default();
        assert!(sensors.temps.is_empty());
        assert!(sensors.fans.is_empty());
        assert!(sensors.battery.is_none());
        assert!(!sensors.gpu_watts.available);
        assert!(!sensors.system_watts.available);
        assert_eq!(sensors.gpu_watts.unit, Unit::Count);
    }

    #[test]
    fn units_serialize_as_snake_case() {
        assert_eq!(
            serde_json::to_string(&Unit::BytesPerSecond).unwrap(),
            r#""bytes_per_second""#
        );
        assert_eq!(
            serde_json::to_string(&Unit::RevolutionsPerMinute).unwrap(),
            r#""revolutions_per_minute""#
        );
    }

    #[test]
    fn apple_silicon_defaults_are_unavailable() {
        let asil = AppleSilicon::default();
        assert!(asil.chip_name.is_none());
        assert!(!asil.e_core_count.available);
        assert!(!asil.p_core_count.available);
        assert!(!asil.s_core_count.available);
        assert!(!asil.e_cluster_busy_percent.available);
        assert!(!asil.e_cluster_frequency_mhz.available);
        assert!(!asil.p_cluster_busy_percent.available);
        assert!(!asil.p_cluster_frequency_mhz.available);
        assert!(!asil.gpu_busy_percent.available);
        assert!(!asil.gpu_frequency_mhz.available);
        assert!(!asil.ane_watts.available);
        assert!(!asil.cpu_watts.available);
        assert!(!asil.package_watts.available);
        assert!(!asil.current_watts.available);
        assert!(!asil.average_watts.available);
        assert!(!asil.peak_watts.available);
        assert!(!asil.thermal_pressure.available);
        assert!(asil.power_history.is_empty());
    }

    #[test]
    fn busy_time_does_not_double_count_guest() {
        // The kernel accounts guest time inside `user`; adding `guest`
        // again would inflate busy time.
        let times = CpuTimes {
            user: 10.0,
            system: 2.0,
            nice: 1.0,
            idle: 7.0,
            io_wait: 1.0,
            irq: 0.5,
            soft_irq: 0.5,
            steal: 1.0,
            guest: 3.0,
        };
        assert_eq!(times.busy(), 16.0);
        assert_eq!(times.total(), 23.0);
    }
}
