// SPDX-License-Identifier: MIT OR Apache-2.0
//! Samples as Prometheus reads them: the text exposition format, version
//! 0.0.4 (decision 0091).
//!
//! The agent and the hub both answer `GET /metrics` with this, so a
//! dashboard works on either: every series names its machine in a `host`
//! label. Readings are in base units (seconds, bytes, hertz, and ratios
//! from 0 to 1). One the host does not give is left out, never sent as a
//! zero. Process names, users, and command lines are not here.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;

use crate::model::{Metric, PsiAvg, Sample};

/// The content type a scraper expects of [`render`]'s text.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// One machine in an answer.
pub struct Host<'a> {
    /// What the `host` label says: an agent's own hostname, or the name
    /// the hub's config gives the machine.
    pub name: &'a str,
    /// Its latest sample, or `None` while it has none that is fresh. It
    /// then reports `ztop_host_up 0` and nothing else, so an old reading
    /// never passes for a current one.
    pub sample: Option<&'a Sample>,
}

/// The labels of one series besides `host`.
type Labels<'a> = &'a [(&'static str, &'a str)];

/// One metric: its header, and a line per series.
struct Family {
    kind: &'static str,
    help: &'static str,
    lines: String,
}

/// The answer as it is built. The format wants every line of a metric in
/// one block, while samples come machine by machine.
#[derive(Default)]
struct Exposition {
    families: BTreeMap<&'static str, Family>,
}

/// Writes one machine's series.
struct Writer<'a> {
    out: &'a mut Exposition,
    host: &'a str,
}

impl Writer<'_> {
    fn add(
        &mut self,
        name: &'static str,
        kind: &'static str,
        help: &'static str,
        labels: Labels,
        value: f64,
    ) {
        // An unreadable number is no reading.
        if !value.is_finite() {
            return;
        }
        let family = self.out.families.entry(name).or_insert_with(|| Family {
            kind,
            help,
            lines: String::new(),
        });
        let lines = &mut family.lines;
        let _ = write!(lines, "{name}{{host=\"{}\"", escaped(self.host));
        for (label, text) in labels {
            let _ = write!(lines, ",{label}=\"{}\"", escaped(text));
        }
        let _ = writeln!(lines, "}} {value}");
    }

    fn gauge(&mut self, name: &'static str, help: &'static str, labels: Labels, value: f64) {
        self.add(name, "gauge", help, labels, value);
    }

    fn counter(&mut self, name: &'static str, help: &'static str, labels: Labels, value: f64) {
        self.add(name, "counter", help, labels, value);
    }

    /// A gauge for a reading the host may not give, times `scale` to
    /// reach the base unit.
    fn metric(
        &mut self,
        name: &'static str,
        help: &'static str,
        labels: Labels,
        metric: Metric,
        scale: f64,
    ) {
        if metric.available {
            self.gauge(name, help, labels, metric.value * scale);
        }
    }

    fn sample(&mut self, sample: &Sample) {
        self.gauge(
            "ztop_host_info",
            "The machine's operating system, always 1.",
            &[("system", &sample.system)],
            1.0,
        );
        self.gauge(
            "ztop_sample_timestamp_seconds",
            "When the machine was sampled, by its own clock.",
            &[],
            sample.timestamp_ms as f64 / 1000.0,
        );
        self.metric(
            "ztop_uptime_seconds",
            "Time since the machine started.",
            &[],
            sample.uptime,
            1.0,
        );
        self.cpu(sample);
        self.memory(sample);
        self.tasks(sample);
        self.disks(sample);
        self.network(sample);
        self.sensors(sample);
        self.gpus(sample);
        self.apple_silicon(sample);
        self.pressure(sample);
    }

    fn cpu(&mut self, sample: &Sample) {
        // Only Linux counts these; elsewhere they are zeros nobody
        // measured.
        let linux = sample.system.starts_with("Linux");
        for (index, times) in sample.cpu.cores.iter().enumerate() {
            // An offline core's zeros are not readings either.
            if sample.cpu.offline.contains(&index) {
                continue;
            }
            let cpu = index.to_string();
            let mut modes = vec![
                ("user", times.user),
                ("system", times.system),
                ("idle", times.idle),
            ];
            if linux {
                modes.extend([
                    ("nice", times.nice),
                    ("iowait", times.io_wait),
                    ("irq", times.irq),
                    ("softirq", times.soft_irq),
                    ("steal", times.steal),
                ]);
            }
            for (mode, seconds) in modes {
                self.counter(
                    "ztop_cpu_seconds_total",
                    "Time each core spent in each mode. Linux counts guest time as user time.",
                    &[("cpu", &cpu), ("mode", mode)],
                    seconds,
                );
            }
        }
        for (index, frequency) in sample.cpu.frequency_mhz.iter().enumerate() {
            self.metric(
                "ztop_cpu_frequency_hertz",
                "Each core's current frequency.",
                &[("cpu", &index.to_string())],
                *frequency,
                1e6,
            );
        }
        let [one, five, fifteen] = sample.load_avg;
        for (window, load) in [("1m", one), ("5m", five), ("15m", fifteen)] {
            self.gauge(
                "ztop_load_average",
                "The load average.",
                &[("window", window)],
                load,
            );
        }
    }

    fn memory(&mut self, sample: &Sample) {
        let memory = &sample.memory;
        for (kind, metric) in [
            ("used", memory.used),
            ("free", memory.free),
            ("buffers", memory.buffers),
            ("cache", memory.cache),
            ("shared", memory.shared),
            ("compressed", memory.compressed),
        ] {
            self.metric(
                "ztop_memory_bytes",
                "Memory by kind. The kinds overlap, so they do not add up to the total.",
                &[("kind", kind)],
                metric,
                1.0,
            );
        }
        self.metric(
            "ztop_memory_total_bytes",
            "Installed memory.",
            &[],
            memory.total,
            1.0,
        );
        self.metric(
            "ztop_swap_used_bytes",
            "Swap in use.",
            &[],
            memory.swap_used,
            1.0,
        );
        self.metric(
            "ztop_swap_total_bytes",
            "Swap space.",
            &[],
            memory.swap_total,
            1.0,
        );
    }

    fn tasks(&mut self, sample: &Sample) {
        // A sample from a hub's archive has no process list, and a
        // running machine always has processes.
        let processes = sample
            .processes
            .iter()
            .filter(|process| !process.is_thread)
            .count();
        if processes > 0 {
            self.gauge("ztop_processes", "Processes.", &[], processes as f64);
        }
        self.metric("ztop_threads", "Threads.", &[], sample.threads, 1.0);
        self.metric(
            "ztop_kernel_threads",
            "Threads the kernel runs for itself.",
            &[],
            sample.kernel_threads,
            1.0,
        );
    }

    fn disks(&mut self, sample: &Sample) {
        let names = distinct(sample.disks.iter().map(|disk| disk.name.as_str()));
        for (disk, name) in sample.disks.iter().zip(&names) {
            let device = ("device", name.as_ref());
            self.counter(
                "ztop_disk_read_bytes_total",
                "Bytes read from each disk.",
                &[device],
                disk.read_bytes as f64,
            );
            self.counter(
                "ztop_disk_written_bytes_total",
                "Bytes written to each disk.",
                &[device],
                disk.write_bytes as f64,
            );
            // Zero means the disk is not mounted.
            if disk.total_bytes > 0 {
                let labels = [device, ("mountpoint", disk.mount.as_str())];
                self.gauge(
                    "ztop_filesystem_size_bytes",
                    "The size of each mounted filesystem.",
                    &labels,
                    disk.total_bytes as f64,
                );
                self.gauge(
                    "ztop_filesystem_used_bytes",
                    "The space in use on each mounted filesystem.",
                    &labels,
                    disk.used_bytes as f64,
                );
            }
        }
    }

    fn network(&mut self, sample: &Sample) {
        let names = distinct(sample.net.iter().map(|net| net.name.as_str()));
        for (net, name) in sample.net.iter().zip(&names) {
            let labels = [("interface", name.as_ref())];
            for (metric, help, count) in [
                (
                    "ztop_network_receive_bytes_total",
                    "Bytes received on each interface.",
                    net.rx_bytes,
                ),
                (
                    "ztop_network_transmit_bytes_total",
                    "Bytes sent on each interface.",
                    net.tx_bytes,
                ),
                (
                    "ztop_network_receive_packets_total",
                    "Packets received on each interface.",
                    net.rx_packets,
                ),
                (
                    "ztop_network_transmit_packets_total",
                    "Packets sent on each interface.",
                    net.tx_packets,
                ),
            ] {
                self.counter(metric, help, &labels, count as f64);
            }
        }
    }

    fn sensors(&mut self, sample: &Sample) {
        let sensors = &sample.sensors;
        let names = distinct(sensors.temps.iter().map(|temp| temp.label.as_str()));
        for (temp, name) in sensors.temps.iter().zip(&names) {
            self.metric(
                "ztop_temperature_celsius",
                "Each temperature sensor.",
                &[("sensor", name)],
                temp.celsius,
                1.0,
            );
        }
        let names = distinct(sensors.fans.iter().map(|fan| fan.label.as_str()));
        for (fan, name) in sensors.fans.iter().zip(&names) {
            self.metric(
                "ztop_fan_speed_rpm",
                "Each fan, in revolutions per minute.",
                &[("fan", name)],
                fan.rpm,
                1.0,
            );
        }
        if let Some(battery) = &sensors.battery {
            self.metric(
                "ztop_battery_charge_ratio",
                "The battery's charge, from 0 to 1.",
                &[],
                battery.percent,
                0.01,
            );
            self.metric(
                "ztop_battery_power_watts",
                "The power the battery gives or takes.",
                &[],
                battery.power_watts,
                1.0,
            );
        }
        for (source, watts) in [
            ("system", sensors.system_watts),
            ("gpu", sensors.gpu_watts),
            ("cpu", sample.apple_silicon.cpu_watts),
            ("ane", sample.apple_silicon.ane_watts),
            ("package", sample.apple_silicon.package_watts),
        ] {
            self.metric(
                "ztop_power_watts",
                "Power drawn by each part the machine measures. The system includes the others.",
                &[("source", source)],
                watts,
                1.0,
            );
        }
    }

    fn gpus(&mut self, sample: &Sample) {
        let names = distinct(sample.gpus.iter().map(|gpu| gpu.name.as_str()));
        for (gpu, name) in sample.gpus.iter().zip(&names) {
            for (metric, help, value, scale) in [
                (
                    "ztop_gpu_busy_ratio",
                    "How busy each graphics card is, from 0 to 1.",
                    gpu.utilization,
                    0.01,
                ),
                (
                    "ztop_gpu_memory_used_bytes",
                    "Memory in use on each graphics card.",
                    gpu.memory_used,
                    1.0,
                ),
                (
                    "ztop_gpu_memory_total_bytes",
                    "Memory on each graphics card.",
                    gpu.memory_total,
                    1.0,
                ),
                (
                    "ztop_gpu_power_watts",
                    "Power drawn by each graphics card.",
                    gpu.watts,
                    1.0,
                ),
                (
                    "ztop_gpu_temperature_celsius",
                    "Each graphics card's temperature.",
                    gpu.temperature,
                    1.0,
                ),
                (
                    "ztop_gpu_fan_ratio",
                    "Each graphics card's fan speed, from 0 to 1 of its maximum.",
                    gpu.fan_percent,
                    0.01,
                ),
            ] {
                self.metric(metric, help, &[("gpu", name)], value, scale);
            }
        }
    }

    fn apple_silicon(&mut self, sample: &Sample) {
        let silicon = &sample.apple_silicon;
        for (part, busy) in [
            ("e_cluster", silicon.e_cluster_busy_percent),
            ("p_cluster", silicon.p_cluster_busy_percent),
            ("gpu", silicon.gpu_busy_percent),
        ] {
            self.metric(
                "ztop_apple_silicon_busy_ratio",
                "How busy each part of an Apple chip is, from 0 to 1.",
                &[("part", part)],
                busy,
                0.01,
            );
        }
        self.metric(
            "ztop_thermal_pressure_level",
            "Thermal pressure on a Mac: 0 none, 1 light, 2 moderate, 3 severe.",
            &[],
            silicon.thermal_pressure,
            1.0,
        );
    }

    fn pressure(&mut self, sample: &Sample) {
        let Some(pressure) = &sample.pressure else {
            return;
        };
        for (resource, psi) in [
            ("cpu", pressure.cpu),
            ("memory", pressure.memory),
            ("io", pressure.io),
        ] {
            for (share, average) in [("some", Some(psi.some)), ("full", psi.full)] {
                let Some(PsiAvg {
                    ten,
                    sixty,
                    three_hundred,
                }) = average
                else {
                    continue;
                };
                for (window, percent) in [("10s", ten), ("1m", sixty), ("5m", three_hundred)] {
                    self.gauge(
                        "ztop_pressure_ratio",
                        "The share of time in which some or all tasks waited for a resource, from 0 to 1.",
                        &[("resource", resource), ("share", share), ("window", window)],
                        percent / 100.0,
                    );
                }
            }
        }
    }
}

/// The answer to one scrape: every series of every host.
pub fn render(hosts: &[Host]) -> String {
    let mut out = Exposition::default();
    for host in hosts {
        let mut writer = Writer {
            out: &mut out,
            host: host.name,
        };
        writer.gauge(
            "ztop_host_up",
            "Whether the machine has a fresh sample.",
            &[],
            f64::from(u8::from(host.sample.is_some())),
        );
        if let Some(sample) = host.sample {
            writer.sample(sample);
        }
    }
    let mut text = String::new();
    for (name, family) in &out.families {
        let _ = write!(
            text,
            "# HELP {name} {}\n# TYPE {name} {}\n{}",
            family.help, family.kind, family.lines
        );
    }
    text
}

/// A label value as the format writes it.
fn escaped(text: &str) -> Cow<'_, str> {
    if text.contains(['\\', '"', '\n']) {
        Cow::Owned(
            text.replace('\\', r"\\")
                .replace('"', "\\\"")
                .replace('\n', r"\n"),
        )
    } else {
        Cow::Borrowed(text)
    }
}

/// `names` with a number added to each repeat. Two sensors may share a
/// label, and a scraper refuses a whole answer that has one series twice.
fn distinct<'a>(names: impl Iterator<Item = &'a str>) -> Vec<Cow<'a, str>> {
    let names: Vec<&str> = names.collect();
    let mut taken: HashSet<Cow<str>> = names.iter().map(|name| Cow::Borrowed(*name)).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    names
        .iter()
        .map(|name| {
            if seen.insert(name) {
                return Cow::Borrowed(*name);
            }
            let mut number = 2;
            loop {
                let candidate: Cow<str> = Cow::Owned(format!("{name} {number}"));
                if taken.insert(candidate.clone()) {
                    return candidate;
                }
                number += 1;
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Battery, BatteryState, Fan, TempSensor, Unit};
    use std::path::Path;

    fn recorded(name: &str) -> Sample {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(name);
        crate::sample_from_fixture(&dir).expect("fixture")
    }

    fn one(name: &str, sample: &Sample) -> String {
        render(&[Host {
            name,
            sample: Some(sample),
        }])
    }

    /// Every series of an answer, after checking what the format demands:
    /// a header before each metric, one block per metric, and no series
    /// twice.
    fn series(text: &str) -> BTreeMap<String, f64> {
        let mut found = BTreeMap::new();
        let mut headed: HashSet<&str> = HashSet::new();
        let mut current = "";
        assert!(text.ends_with('\n'));
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("# TYPE ") {
                current = rest.split(' ').next().expect("name");
                assert!(headed.insert(current), "{current} has two blocks");
                assert_eq!(
                    rest.ends_with(" counter"),
                    current.ends_with("_total"),
                    "{current}"
                );
            } else if !line.starts_with("# HELP ") {
                let (key, value) = line.rsplit_once(' ').expect("a value");
                assert_eq!(key.split('{').next(), Some(current), "{line}");
                let value = value.parse().expect("a number");
                assert!(
                    found.insert(key.to_string(), value).is_none(),
                    "twice: {key}"
                );
            }
        }
        found
    }

    #[test]
    fn every_recorded_host_makes_a_well_formed_answer() {
        for fixture in ["linux-x86_64", "linux-aarch64", "macos-aarch64"] {
            let sample = recorded(fixture);
            let found = series(&one("host-a", &sample));
            assert_eq!(found["ztop_host_up{host=\"host-a\"}"], 1.0);
            assert_eq!(
                found["ztop_memory_total_bytes{host=\"host-a\"}"],
                sample.memory.total.value
            );
            assert_eq!(
                found["ztop_cpu_seconds_total{host=\"host-a\",cpu=\"0\",mode=\"idle\"}"],
                sample.cpu.cores[0].idle
            );
            assert_eq!(
                found["ztop_processes{host=\"host-a\"}"],
                sample.processes.iter().filter(|p| !p.is_thread).count() as f64
            );
        }
    }

    #[test]
    fn a_reading_the_host_does_not_give_is_left_out() {
        let mac = one("host-a", &recorded("macos-aarch64"));
        // Linux's own CPU modes, page cache, and pressure files.
        for absent in ["iowait", "steal", "kind=\"cache\"", "ztop_pressure_ratio"] {
            assert!(!mac.contains(absent), "{absent}");
        }
        let mut sample = recorded("linux-x86_64");
        assert!(one("host-a", &sample).contains("mode=\"iowait\""));
        sample.cpu.offline = vec![0];
        sample.uptime = Metric::available(f64::NAN, Unit::Seconds);
        sample.memory.used = Metric::unavailable(Unit::Bytes);
        sample.processes.clear();
        let text = one("host-a", &sample);
        assert!(!text.contains("ztop_cpu_seconds_total{host=\"host-a\",cpu=\"0\""));
        assert!(text.contains("ztop_cpu_seconds_total{host=\"host-a\",cpu=\"1\""));
        for absent in ["ztop_uptime_seconds", "kind=\"used\"", "ztop_processes"] {
            assert!(!text.contains(absent), "{absent}");
        }
    }

    #[test]
    fn readings_come_in_base_units() {
        let mut sample = recorded("linux-x86_64");
        sample.cpu.frequency_mhz = vec![Metric::available(2400.0, Unit::Hertz)];
        sample.sensors.battery = Some(Battery {
            percent: Metric::available(50.0, Unit::Percent),
            power_watts: Metric::unavailable(Unit::Watts),
            state: BatteryState::Discharging,
        });
        let found = series(&one("host-a", &sample));
        assert_eq!(
            found["ztop_cpu_frequency_hertz{host=\"host-a\",cpu=\"0\"}"],
            2.4e9
        );
        assert_eq!(found["ztop_battery_charge_ratio{host=\"host-a\"}"], 0.5);
    }

    #[test]
    fn sensors_that_share_a_label_stay_apart() {
        let mut sample = recorded("linux-x86_64");
        let temp = |label: &str, celsius| TempSensor {
            label: label.into(),
            celsius: Metric::available(celsius, Unit::Celsius),
        };
        sample.sensors.temps = vec![temp("nvme", 40.0), temp("nvme", 41.0), temp("nvme 2", 42.0)];
        sample.sensors.fans = vec![
            Fan {
                label: "fan".into(),
                rpm: Metric::available(900.0, Unit::RevolutionsPerMinute),
            };
            2
        ];
        let found = series(&one("host-a", &sample));
        let read = |label: &str| {
            found[&format!("ztop_temperature_celsius{{host=\"host-a\",sensor=\"{label}\"}}")]
        };
        assert_eq!(read("nvme"), 40.0);
        assert_eq!(read("nvme 3"), 41.0);
        assert_eq!(read("nvme 2"), 42.0);
        assert!(found.contains_key("ztop_fan_speed_rpm{host=\"host-a\",fan=\"fan 2\"}"));
    }

    #[test]
    fn a_name_cannot_break_out_of_its_label() {
        let mut sample = recorded("linux-x86_64");
        sample.disks[0].mount = "/mnt/a\"b\\c\nztop_host_up{host=\"x\"} 1".into();
        sample.disks[0].total_bytes = 10;
        let text = one("host \"a\"", &sample);
        assert!(text.contains(r#"mountpoint="/mnt/a\"b\\c\nztop_host_up{host=\"x\"} 1""#));
        assert!(
            !text
                .lines()
                .any(|line| line == "ztop_host_up{host=\"x\"} 1")
        );
        assert!(text.contains(r#"ztop_host_up{host="host \"a\""} 1"#));
    }

    #[test]
    fn many_hosts_share_each_block_and_one_without_a_sample_is_down() {
        let sample = recorded("linux-x86_64");
        let text = render(&[
            Host {
                name: "host-a",
                sample: Some(&sample),
            },
            Host {
                name: "host-b",
                sample: None,
            },
            Host {
                name: "host-c",
                sample: Some(&sample),
            },
        ]);
        let found = series(&text);
        assert_eq!(found["ztop_host_up{host=\"host-b\"}"], 0.0);
        assert_eq!(text.matches("host=\"host-b\"").count(), 1);
        assert_eq!(
            text.matches("host=\"host-a\"").count(),
            text.matches("host=\"host-c\"").count()
        );
    }

    #[test]
    fn what_a_process_is_called_stays_out() {
        let mut sample = recorded("linux-x86_64");
        sample.processes[0].name = "secret-name".into();
        sample.processes[0].user = "alice".into();
        sample.processes[0].command = Some("secret-name --token".into());
        let text = one("host-a", &sample);
        assert!(!text.contains("secret-name") && !text.contains("alice"));
    }
}
