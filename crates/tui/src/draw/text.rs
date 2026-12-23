// SPDX-License-Identifier: MIT OR Apache-2.0
//! Numbers as text.

use ztop_core::model::{Metric, Sample, Unit};

pub(crate) const KIB: f64 = 1024.0;

pub(crate) const MIB: f64 = KIB * 1024.0;

pub(crate) const GIB: f64 = MIB * 1024.0;

/// Readable per-second rate for the I/O meter line: `1.2 MiB/s`-style,
/// the same units as the memory labels but per second.
pub(crate) fn per_second_text(rate: f64) -> String {
    if rate >= GIB {
        format!("{:.1} GiB/s", rate / GIB)
    } else if rate >= MIB {
        format!("{:.1} MiB/s", rate / MIB)
    } else if rate >= KIB {
        format!("{:.0} KiB/s", rate / KIB)
    } else {
        format!("{rate:.0} B/s")
    }
}

/// The mean CPU frequency for the title (` f 3.1 GHz`), shown when the
/// sample carries at least one core frequency.
pub(crate) fn frequency_text(sample: &Sample) -> String {
    let values: Vec<f64> = sample
        .cpu
        .frequency_mhz
        .iter()
        .filter(|metric| metric.available)
        .map(|metric| metric.value)
        .collect();
    if values.is_empty() {
        return String::new();
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    if mean >= 1000.0 {
        format!(" f {:.1} GHz", mean / 1000.0)
    } else {
        format!(" f {:.0} MHz", mean)
    }
}

/// Battery percentage text: `NN%` or `-` when the machine reports none.
pub(crate) fn battery_percent_text(percent: &Metric) -> String {
    if percent.available {
        format!("{:.0}%", percent.value)
    } else {
        "-".to_string()
    }
}

/// The battery state as a word.
pub(crate) fn battery_state_text(state: ztop_core::model::BatteryState) -> &'static str {
    match state {
        ztop_core::model::BatteryState::Charging => "charging",
        ztop_core::model::BatteryState::Discharging => "discharging",
        ztop_core::model::BatteryState::Full => "full",
        ztop_core::model::BatteryState::Unknown => "unknown",
    }
}

/// Bytes of a metric, when the metric is present and measured in bytes.
pub(crate) fn metric_bytes(metric: &Metric) -> Option<f64> {
    if metric.available && metric.unit == Unit::Bytes {
        Some(metric.value)
    } else {
        None
    }
}

/// Human-readable bytes in binary units.
pub(crate) fn bytes_text(bytes: f64) -> String {
    if bytes >= GIB {
        format!("{:.1} GiB", bytes / GIB)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes / MIB)
    } else if bytes >= KIB {
        format!("{:.0} KiB", bytes / KIB)
    } else {
        format!("{bytes:.0} B")
    }
}

/// Compact per-second rate for the I/O columns: `3.5Mi`-style, at most
/// five characters, so the table stays usable at 80 columns. `None`
/// (no rate, e.g. the first sample) renders as blank.
pub(crate) fn rate_text(rate: Option<f64>) -> String {
    const TIB: f64 = 1024.0 * GIB;
    let Some(rate) = rate else {
        return String::new();
    };
    let (value, suffix) = if rate >= TIB {
        (rate / TIB, "Ti")
    } else if rate >= GIB {
        (rate / GIB, "Gi")
    } else if rate >= MIB {
        (rate / MIB, "Mi")
    } else if rate >= KIB {
        (rate / KIB, "Ki")
    } else {
        (rate, "B")
    };
    if value >= 10.0 {
        format!("{value:.0}{suffix}")
    } else {
        format!("{value:.1}{suffix}")
    }
}

/// Total CPU time for the TIME+ column, htop-style: `M:SS.s` under an
/// hour, `H:MM:SS` above. Unavailable renders blank (column width 7).
pub(crate) fn time_text(total_time_ns: Option<u64>) -> String {
    let Some(ns) = total_time_ns else {
        return String::new();
    };
    let total_secs = ns / 1_000_000_000;
    let tenths = (ns / 100_000_000) % 10;
    if total_secs < 3600 {
        format!("{}:{:02}.{}", total_secs / 60, total_secs % 60, tenths)
    } else {
        format!(
            "{}:{:02}:{:02}",
            total_secs / 3_600,
            (total_secs % 3_600) / 60,
            total_secs % 60
        )
    }
}

/// Uptime as `3d 04:05:06` or `04:05:06`.
pub(crate) fn uptime_text(metric: &Metric) -> String {
    if !metric.available || metric.unit != Unit::Seconds {
        return "n/a".to_string();
    }
    let secs = metric.value as u64;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let (hours, rest) = (rest / 3_600, rest % 3_600);
    let (minutes, seconds) = (rest / 60, rest % 60);
    if days > 0 {
        format!("{days}d {hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    }
}
