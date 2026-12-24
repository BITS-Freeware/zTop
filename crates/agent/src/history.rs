// SPDX-License-Identifier: MIT OR Apache-2.0
//! The agent's history: an hour of host-wide samples in a few megabytes
//! (decision 0085).
//!
//! A sample is mostly names, units and structure that repeat every
//! second; what changes is a few hundred numbers, most of them by a
//! little. The ring therefore keeps one *template* (the sample with its
//! numbers zeroed) per run of like-shaped samples, and per sample only
//! the difference of each number to the one before it. [`visit`] is the
//! single walk both directions use, so they cannot disagree about which
//! number is which.
//!
//! Byte and packet counts are kept exactly. Percentages and temperatures
//! are kept to a hundredth and the other readings to a thousandth, finer
//! than any chart draws them. A number the walk does not know stays in
//! the template: it costs memory, and is never lost.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use hyper::body::Bytes;
use tokio::sync::OwnedSemaphorePermit;
use ztop_core::client::{MAX_HISTORY_BYTES, PROTOCOL_VERSION};
use ztop_core::model::{CpuTimes, Metric, PsiAvg, Sample, Unit};

/// How many samples share one block. The first sample of a block is
/// stored whole and the ring forgets whole blocks, so this trades a
/// little size against how far past its bound the ring may run.
const BLOCK_SAMPLES: usize = 60;

/// The size a frame of a history answer grows to before it is handed to
/// the connection.
const FRAME_BYTES: usize = 64 * 1024;

/// How far apart the samples of a history answer are, in milliseconds,
/// or `None` when all `count` samples of the window can be sent. A client
/// may ask for at most `points` samples, and the answer has to stay
/// within [`MAX_HISTORY_BYTES`] when a sample takes `sample_bytes`. The
/// agent and the hub both send the last sample of each such stretch of
/// time, counted from the epoch and not from the window's start, so two
/// requests a moment apart get the same samples for the time they share.
pub fn spacing_ms(
    seconds: u64,
    count: usize,
    points: Option<usize>,
    sample_bytes: usize,
) -> Option<u64> {
    let that_fit = MAX_HISTORY_BYTES / sample_bytes.max(1);
    // A window touches one stretch more than fits in it, so the least
    // that can be kept to is two samples.
    let limit = points.unwrap_or(usize::MAX).min(that_fit).max(2);
    (count > limit).then(|| {
        (seconds.saturating_mul(1000))
            .div_ceil(limit as u64 - 1)
            .max(1)
    })
}

/// One number of a sample.
enum Slot<'a> {
    /// A count, kept exactly.
    Whole(&'a mut u64),
    /// A reading, kept to one part in this many.
    Real(&'a mut f64, f64),
}

impl Slot<'_> {
    /// Take the number out, leaving zero. A reading that does not fit
    /// (not finite, or too large to scale) stays where it is, in the
    /// template.
    fn take(self) -> i64 {
        match self {
            Slot::Whole(value) => std::mem::take(value).cast_signed(),
            Slot::Real(value, scale) => {
                const EXACT: f64 = (1u64 << 53) as f64;
                let scaled = (*value * scale).round();
                if scaled.is_finite() && scaled.abs() < EXACT {
                    *value = 0.0;
                    scaled as i64
                } else {
                    0
                }
            }
        }
    }

    /// Put a number [`Slot::take`] took back.
    fn put(self, number: i64) {
        match self {
            Slot::Whole(value) => *value = number.cast_unsigned(),
            Slot::Real(value, scale) => {
                if *value == 0.0 {
                    *value = number as f64 / scale;
                }
            }
        }
    }
}

const HUNDREDTHS: f64 = 100.0;
const THOUSANDTHS: f64 = 1000.0;
const UNITS: f64 = 1.0;

/// Hand every number of `sample` to `each`, always in the same order.
fn visit(sample: &mut Sample, each: &mut impl FnMut(Slot<'_>)) {
    fn metric(metric: &mut Metric, each: &mut impl FnMut(Slot<'_>)) {
        let scale = match metric.unit {
            Unit::Bytes | Unit::BytesPerSecond | Unit::RevolutionsPerMinute => UNITS,
            Unit::Percent | Unit::Celsius => HUNDREDTHS,
            Unit::Hertz | Unit::Watts | Unit::Seconds | Unit::Count => THOUSANDTHS,
        };
        each(Slot::Real(&mut metric.value, scale));
    }
    fn times(times: &mut CpuTimes, each: &mut impl FnMut(Slot<'_>)) {
        for value in [
            &mut times.user,
            &mut times.system,
            &mut times.nice,
            &mut times.idle,
            &mut times.io_wait,
            &mut times.irq,
            &mut times.soft_irq,
            &mut times.steal,
            &mut times.guest,
        ] {
            each(Slot::Real(value, HUNDREDTHS));
        }
    }
    fn averages(psi: &mut PsiAvg, each: &mut impl FnMut(Slot<'_>)) {
        for value in [&mut psi.ten, &mut psi.sixty, &mut psi.three_hundred] {
            each(Slot::Real(value, HUNDREDTHS));
        }
    }

    // First, where [`Reader::upcoming_ms`] looks for it.
    each(Slot::Whole(&mut sample.timestamp_ms));
    metric(&mut sample.threads, each);
    metric(&mut sample.kernel_threads, each);
    metric(&mut sample.uptime, each);
    for value in &mut sample.load_avg {
        each(Slot::Real(value, THOUSANDTHS));
    }

    let cpu = &mut sample.cpu;
    for core in cpu.cores.iter_mut().chain(&mut cpu.state_percent) {
        times(core, each);
    }
    for value in &mut cpu.busy_percent {
        each(Slot::Real(value, HUNDREDTHS));
    }
    for value in &mut cpu.frequency_mhz {
        metric(value, each);
    }

    let memory = &mut sample.memory;
    for value in [
        &mut memory.total,
        &mut memory.used,
        &mut memory.free,
        &mut memory.buffers,
        &mut memory.shared,
        &mut memory.cache,
        &mut memory.swap_total,
        &mut memory.swap_used,
        &mut memory.compressed,
    ] {
        metric(value, each);
    }

    for disk in &mut sample.disks {
        for value in [
            &mut disk.read_bytes,
            &mut disk.write_bytes,
            &mut disk.total_bytes,
            &mut disk.used_bytes,
        ] {
            each(Slot::Whole(value));
        }
        each(Slot::Real(&mut disk.usage_pct, HUNDREDTHS));
        for rate in [&mut disk.read_rate, &mut disk.write_rate] {
            rate.iter_mut()
                .for_each(|rate| each(Slot::Real(rate, UNITS)));
        }
    }
    for interface in &mut sample.net {
        for value in [
            &mut interface.rx_bytes,
            &mut interface.rx_packets,
            &mut interface.tx_bytes,
            &mut interface.tx_packets,
        ] {
            each(Slot::Whole(value));
        }
        for rate in [&mut interface.rx_rate, &mut interface.tx_rate] {
            rate.iter_mut()
                .for_each(|rate| each(Slot::Real(rate, UNITS)));
        }
    }

    let sensors = &mut sample.sensors;
    for sensor in &mut sensors.temps {
        metric(&mut sensor.celsius, each);
    }
    for fan in &mut sensors.fans {
        metric(&mut fan.rpm, each);
    }
    if let Some(battery) = &mut sensors.battery {
        metric(&mut battery.percent, each);
        metric(&mut battery.power_watts, each);
    }
    metric(&mut sensors.gpu_watts, each);
    metric(&mut sensors.system_watts, each);

    if let Some(pressure) = &mut sample.pressure {
        for resource in [&mut pressure.cpu, &mut pressure.memory, &mut pressure.io] {
            averages(&mut resource.some, each);
            if let Some(full) = &mut resource.full {
                averages(full, each);
            }
        }
    }

    let silicon = &mut sample.apple_silicon;
    for value in [
        &mut silicon.e_core_count,
        &mut silicon.p_core_count,
        &mut silicon.s_core_count,
        &mut silicon.e_cluster_busy_percent,
        &mut silicon.e_cluster_frequency_mhz,
        &mut silicon.p_cluster_busy_percent,
        &mut silicon.p_cluster_frequency_mhz,
        &mut silicon.gpu_busy_percent,
        &mut silicon.gpu_frequency_mhz,
        &mut silicon.ane_watts,
        &mut silicon.cpu_watts,
        &mut silicon.package_watts,
        &mut silicon.current_watts,
        &mut silicon.average_watts,
        &mut silicon.peak_watts,
        &mut silicon.thermal_pressure,
    ] {
        metric(value, each);
    }
    for gpu in &mut sample.gpus {
        for value in [
            &mut gpu.utilization,
            &mut gpu.memory_used,
            &mut gpu.memory_total,
            &mut gpu.watts,
            &mut gpu.temperature,
            &mut gpu.fan_percent,
        ] {
            metric(value, each);
        }
    }
}

/// Append `value` in seven-bit groups, low group first; small values of
/// either sign take one byte.
fn write_number(out: &mut Vec<u8>, value: i64) {
    let mut rest = ((value << 1) ^ (value >> 63)).cast_unsigned();
    while rest >= 0x80 {
        out.push(rest as u8 | 0x80);
        rest >>= 7;
    }
    out.push(rest as u8);
}

/// Read what [`write_number`] wrote at `at`, moving it past the value.
fn read_number(data: &[u8], at: &mut usize) -> i64 {
    let mut rest = 0u64;
    let mut shift = 0;
    while let Some(byte) = data.get(*at) {
        *at += 1;
        rest |= u64::from(byte & 0x7f) << shift;
        shift += 7;
        if byte & 0x80 == 0 || shift > 63 {
            break;
        }
    }
    (rest >> 1).cast_signed() ^ -(rest & 1).cast_signed()
}

/// Append the difference of `numbers` to `previous`. A run of unchanged
/// numbers is written as a zero and its length.
fn write_differences(out: &mut Vec<u8>, numbers: &[i64], previous: &[i64]) {
    let mut unchanged = 0;
    for (number, before) in numbers.iter().zip(previous) {
        let difference = number.wrapping_sub(*before);
        if difference == 0 {
            unchanged += 1;
            continue;
        }
        if unchanged > 0 {
            write_number(out, 0);
            write_number(out, unchanged);
            unchanged = 0;
        }
        write_number(out, difference);
    }
    if unchanged > 0 {
        write_number(out, 0);
        write_number(out, unchanged);
    }
}

/// Apply the differences at `at` to `numbers`.
fn read_differences(data: &[u8], at: &mut usize, numbers: &mut [i64]) {
    let mut index = 0;
    while index < numbers.len() {
        match read_number(data, at) {
            0 => index += read_number(data, at).max(1) as usize,
            difference => {
                numbers[index] = numbers[index].wrapping_add(difference);
                index += 1;
            }
        }
    }
}

/// Consecutive samples of one shape.
#[derive(Debug, Clone)]
struct Block {
    /// The samples with every number zeroed.
    template: Arc<Sample>,
    /// How many numbers a sample has.
    numbers: usize,
    count: usize,
    newest_ms: u64,
    data: Vec<u8>,
}

/// Reads a block's samples back, oldest first.
struct Reader {
    block: Arc<Block>,
    numbers: Vec<i64>,
    at: usize,
    left: usize,
}

impl Reader {
    fn new(block: Arc<Block>) -> Self {
        Self {
            numbers: vec![0; block.numbers],
            at: 0,
            left: block.count,
            block,
        }
    }

    /// When the next sample was taken, without moving to it. The
    /// timestamp is the first number, and the first difference is either
    /// its own or a zero that begins a run of unchanged numbers.
    fn upcoming_ms(&self) -> Option<u64> {
        let newest = *self.numbers.first()?;
        let difference = read_number(&self.block.data, &mut { self.at });
        (self.left > 0).then(|| newest.wrapping_add(difference).cast_unsigned())
    }

    /// Move to the next sample; false when the block is read.
    fn step(&mut self) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        read_differences(&self.block.data, &mut self.at, &mut self.numbers);
        true
    }

    /// The sample [`Self::step`] moved to.
    fn sample(&self) -> Sample {
        let mut sample = Sample::clone(&self.block.template);
        let mut numbers = self.numbers.iter();
        visit(&mut sample, &mut |slot| {
            if let Some(number) = numbers.next() {
                slot.put(*number);
            }
        });
        sample
    }
}

/// The ring itself.
#[derive(Debug)]
pub(crate) struct History {
    /// Full blocks, oldest first, then the one being filled.
    blocks: VecDeque<Arc<Block>>,
    /// The numbers of the newest sample, which the next one is
    /// written against.
    last: Vec<i64>,
    /// Samples held, over all blocks.
    len: usize,
    capacity: usize,
}

impl History {
    /// A ring that keeps at least the newest `capacity` samples and
    /// fewer than [`BLOCK_SAMPLES`] more.
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            blocks: VecDeque::new(),
            last: Vec::new(),
            len: 0,
            capacity,
        }
    }

    /// File one sample. Its process list and its power history are left
    /// out: the first is far larger than the rest, and the second
    /// repeats the `system_watts` of the samples before it.
    pub(crate) fn push(&mut self, sample: &Sample) {
        let timestamp_ms = sample.timestamp_ms;
        let mut template = sample.without_processes();
        template.apple_silicon.power_history = Vec::new();
        let mut numbers = Vec::with_capacity(self.last.len());
        visit(&mut template, &mut |slot| numbers.push(slot.take()));

        let same_shape = self
            .blocks
            .back()
            .is_some_and(|block| *block.template == template);
        let open = same_shape
            && self
                .blocks
                .back()
                .is_some_and(|block| block.count < BLOCK_SAMPLES);
        if !open {
            let template = match self.blocks.back_mut() {
                Some(full) => {
                    Arc::make_mut(full).data.shrink_to_fit();
                    if same_shape {
                        full.template.clone()
                    } else {
                        Arc::new(template)
                    }
                }
                None => Arc::new(template),
            };
            self.blocks.push_back(Arc::new(Block {
                template,
                numbers: numbers.len(),
                count: 0,
                newest_ms: timestamp_ms,
                data: Vec::new(),
            }));
            self.last.clear();
            self.last.resize(numbers.len(), 0);
        }
        // A reader may hold the open block; it then keeps its own copy
        // and this one is written on.
        let block = Arc::make_mut(self.blocks.back_mut().expect("a block was just ensured"));
        write_differences(&mut block.data, &numbers, &self.last);
        block.count += 1;
        block.newest_ms = block.newest_ms.max(timestamp_ms);
        self.last = numbers;
        self.len += 1;
        while let Some(oldest) = self.blocks.front()
            && self.len - oldest.count >= self.capacity
        {
            self.len -= oldest.count;
            self.blocks.pop_front();
        }
    }

    /// The samples taken at or after `from_ms`, oldest first. Taking the
    /// window copies nothing but the block being filled, so the ring's
    /// lock is held briefly; the samples are rebuilt as they are read.
    pub(crate) fn since(&self, from_ms: u64) -> Window {
        Window {
            blocks: self
                .blocks
                .iter()
                .filter(|block| block.newest_ms >= from_ms)
                .cloned()
                .collect(),
            reader: None,
            from_ms,
            spacing_ms: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Roughly what the ring holds, in bytes: the encoded samples and
    /// one JSON-sized template per shape.
    #[cfg(test)]
    fn bytes(&self) -> usize {
        let mut shapes: Vec<*const Sample> = Vec::new();
        self.blocks
            .iter()
            .map(|block| {
                let shape = Arc::as_ptr(&block.template);
                let template = if shapes.contains(&shape) {
                    0
                } else {
                    shapes.push(shape);
                    serde_json::to_vec(&*block.template).map_or(0, |json| json.len())
                };
                std::mem::size_of::<Block>() + block.data.capacity() + template
            })
            .sum()
    }
}

/// The samples of one history request, rebuilt one at a time.
pub(crate) struct Window {
    blocks: VecDeque<Arc<Block>>,
    reader: Option<Reader>,
    from_ms: u64,
    /// Give only the last sample of each stretch this long.
    spacing_ms: Option<u64>,
}

impl Window {
    /// Leave out samples until the answer for `seconds` has at most
    /// `points` of them and fits its size; see [`spacing_ms`].
    pub(crate) fn thinned(mut self, seconds: u64, points: Option<usize>) -> Self {
        let count = self.blocks.iter().map(|block| block.count).sum();
        self.spacing_ms = spacing_ms(seconds, count, points, self.sample_bytes());
        self
    }

    /// The size of the newest sample as JSON and a quarter more, for the
    /// digits another sample may have.
    fn sample_bytes(&self) -> usize {
        let Some(block) = self.blocks.back() else {
            return 0;
        };
        let mut reader = Reader::new(block.clone());
        while reader.step() {}
        serde_json::to_vec(&reader.sample()).map_or(0, |json| json.len() / 4 * 5)
    }

    /// When the sample after the current one was taken.
    fn upcoming_ms(&self) -> Option<u64> {
        self.reader
            .as_ref()
            .and_then(Reader::upcoming_ms)
            .or_else(|| Reader::new(self.blocks.front()?.clone()).upcoming_ms())
    }
}

impl Iterator for Window {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        loop {
            let Some(reader) = self.reader.as_mut().filter(|reader| reader.left > 0) else {
                self.reader = Some(Reader::new(self.blocks.pop_front()?));
                continue;
            };
            let taken_ms = reader.upcoming_ms()?;
            reader.step();
            if taken_ms < self.from_ms {
                continue;
            }
            // Rebuilding a sample is most of the work, so one that is
            // left out is only stepped over.
            if let Some(spacing) = self.spacing_ms
                && let Some(upcoming_ms) = self.upcoming_ms()
                && upcoming_ms / spacing == taken_ms / spacing
            {
                continue;
            }
            return self.reader.as_ref().map(Reader::sample);
        }
    }
}

/// The JSON answer to one history request, written as the client takes
/// it: an hour of a large host can be tens of megabytes of JSON, none of
/// which needs to exist before the connection has room for it.
///
/// It keeps `permit` until its last frame is taken, so the limit on
/// history answers also covers the ones a slow client has not finished
/// reading (decision 0079).
pub(crate) struct Answer {
    window: Window,
    /// Written before the next sample: the opening of the answer, then
    /// the comma between samples.
    before: String,
    permit: Option<OwnedSemaphorePermit>,
}

impl Answer {
    pub(crate) fn new(seconds: u64, window: Window, permit: OwnedSemaphorePermit) -> Self {
        Self {
            window,
            before: format!(
                "{{\"protocol\":{PROTOCOL_VERSION},\"seconds\":{seconds},\"samples\":["
            ),
            permit: Some(permit),
        }
    }
}

impl hyper::body::Body for Answer {
    type Data = Bytes;
    type Error = serde_json::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        if this.permit.is_none() {
            return Poll::Ready(None);
        }
        let mut frame = Vec::with_capacity(FRAME_BYTES);
        while frame.len() < FRAME_BYTES {
            let Some(sample) = this.window.next() else {
                frame.extend_from_slice(this.before.trim_end_matches(',').as_bytes());
                frame.extend_from_slice(b"]}");
                this.permit = None;
                break;
            };
            frame.extend_from_slice(this.before.as_bytes());
            this.before.clear();
            this.before.push(',');
            if let Err(error) = serde_json::to_writer(&mut frame, &sample) {
                this.permit = None;
                return Poll::Ready(Some(Err(error)));
            }
        }
        Poll::Ready(Some(Ok(hyper::body::Frame::data(Bytes::from(frame)))))
    }

    fn is_end_stream(&self) -> bool {
        self.permit.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ztop_core::model::{
        AppleSilicon, Battery, BatteryState, Cpu, Disk, Fan, Gpu, Memory, NetIf, PowerSample,
        Pressure, Psi, Sensors, TempSensor,
    };

    /// Repeatable noise: a small linear congruential generator.
    struct Noise(u64);

    impl Noise {
        fn below(&mut self, bound: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) % bound
        }

        fn percent(&mut self) -> f64 {
            self.below(1_000_000) as f64 / 10_000.0
        }
    }

    /// Second `at` of a large, busy Mac: 18 cores, 24 interfaces, 6
    /// disks and `temps` temperature sensors, every reading noisy.
    fn a_busy_mac(at: u64, temps: usize, noise: &mut Noise) -> Sample {
        let metric = |value: f64, unit| Metric::available(value, unit);
        let ticks = |core: u64, share: u64| ((at * share + core * 977) as f64) / 100.0;
        let cores = (0..18)
            .map(|core| CpuTimes {
                user: ticks(core, 41 + core),
                system: ticks(core, 13),
                idle: ticks(core, 100 - 54 - core),
                ..CpuTimes::default()
            })
            .collect();
        let gib = 1024.0 * 1024.0 * 1024.0;
        let mut silicon = AppleSilicon {
            chip_name: Some("Apple M5 Pro".to_string()),
            gpu_busy_percent: metric(noise.below(100) as f64, Unit::Percent),
            current_watts: metric(noise.percent(), Unit::Watts),
            average_watts: metric(noise.percent(), Unit::Watts),
            ..AppleSilicon::default()
        };
        silicon.power_history = (0..120)
            .map(|i| PowerSample {
                timestamp_ms: at * 1000 + i,
                watts: 20.0,
            })
            .collect();
        Sample {
            timestamp_ms: 1_800_000_000_000 + at * 1003,
            hostname: "host-a".to_string(),
            system: "Darwin 27.2.0".to_string(),
            threads: metric(4000.0 + noise.below(50) as f64, Unit::Count),
            kernel_threads: Metric::unavailable(Unit::Count),
            cpu: Cpu {
                cores,
                busy_percent: (0..18).map(|_| noise.percent()).collect(),
                state_percent: (0..18)
                    .map(|_| CpuTimes {
                        user: noise.percent(),
                        system: noise.percent(),
                        idle: noise.percent(),
                        ..CpuTimes::default()
                    })
                    .collect(),
                frequency_mhz: Vec::new(),
                offline: Vec::new(),
            },
            memory: Memory {
                total: metric(64.0 * gib, Unit::Bytes),
                used: metric(40.0 * gib + noise.below(1 << 30) as f64, Unit::Bytes),
                free: metric(noise.below(1 << 30) as f64, Unit::Bytes),
                buffers: Metric::unavailable(Unit::Bytes),
                shared: Metric::unavailable(Unit::Bytes),
                cache: Metric::unavailable(Unit::Bytes),
                swap_total: metric(gib, Unit::Bytes),
                swap_used: metric(gib / 2.0, Unit::Bytes),
                compressed: metric(noise.below(1 << 30) as f64, Unit::Bytes),
            },
            load_avg: [9.3, noise.percent(), 7.125],
            uptime: metric(at as f64 + 0.125, Unit::Seconds),
            processes: Vec::new(),
            disks: (0..6)
                .map(|i| Disk {
                    name: format!("disk{i}"),
                    read_bytes: u64::MAX / 2 + at * 1_000_003,
                    write_bytes: at * 7_001,
                    mount: format!("/Volumes/volume-{i}"),
                    total_bytes: 1 << 40,
                    used_bytes: (1 << 39) + at,
                    usage_pct: 50.0,
                    read_rate: Some(noise.below(1 << 28) as f64),
                    write_rate: Some(noise.below(1 << 28) as f64),
                })
                .collect(),
            net: (0..24)
                .map(|i| NetIf {
                    name: format!("en{i}"),
                    rx_bytes: at * noise.below(1500),
                    rx_packets: at * 3,
                    tx_bytes: at * 1200,
                    tx_packets: at * 2,
                    rx_rate: Some(noise.below(1 << 20) as f64),
                    tx_rate: Some(noise.below(1 << 20) as f64),
                })
                .collect(),
            sensors: Sensors {
                temps: (0..temps)
                    .map(|i| TempSensor {
                        label: format!("Sensor {i}"),
                        celsius: metric(45.0 + noise.below(300) as f64 / 100.0, Unit::Celsius),
                    })
                    .collect(),
                fans: vec![Fan {
                    label: "Fan 0 current".to_string(),
                    rpm: metric(1400.0 + noise.below(20) as f64, Unit::RevolutionsPerMinute),
                }],
                battery: Some(Battery {
                    percent: metric(80.0, Unit::Percent),
                    power_watts: Metric::unavailable(Unit::Watts),
                    state: BatteryState::Charging,
                }),
                gpu_watts: metric(1.234, Unit::Watts),
                system_watts: metric(noise.percent(), Unit::Watts),
            },
            pressure: Some(Pressure {
                memory: Psi {
                    some: PsiAvg {
                        ten: 0.25,
                        sixty: 0.5,
                        three_hundred: 0.75,
                    },
                    full: Some(PsiAvg::default()),
                },
                ..Pressure::default()
            }),
            apple_silicon: silicon,
            gpus: vec![Gpu {
                name: "GPU".to_string(),
                utilization: metric(12.5, Unit::Percent),
                memory_used: metric(gib, Unit::Bytes),
                memory_total: metric(8.0 * gib, Unit::Bytes),
                watts: metric(33.125, Unit::Watts),
                temperature: metric(61.5, Unit::Celsius),
                fan_percent: Metric::unavailable(Unit::Percent),
            }],
        }
    }

    /// What the ring is expected to give back for `sample`.
    fn kept(sample: &Sample) -> Sample {
        let mut kept = sample.without_processes();
        kept.apple_silicon.power_history = Vec::new();
        visit(&mut kept, &mut |slot| {
            if let Slot::Real(value, scale) = slot {
                *value = (*value * scale).round() / scale;
            }
        });
        kept
    }

    /// The largest difference between two numbers of like-shaped samples,
    /// in parts of their scale, and whether everything else is equal.
    fn assert_close(mut left: Sample, mut right: Sample) {
        let mut numbers = Vec::new();
        visit(&mut left, &mut |slot| {
            numbers.push(match slot {
                Slot::Whole(value) => (std::mem::take(value) as f64, 0.0),
                Slot::Real(value, scale) => (std::mem::take(value), 0.5001 / scale),
            });
        });
        let mut before = numbers.into_iter();
        visit(&mut right, &mut |slot| {
            let (expected, slack) = before.next().expect("the same shape");
            let got = match slot {
                Slot::Whole(value) => std::mem::take(value) as f64,
                Slot::Real(value, _) => std::mem::take(value),
            };
            assert!((expected - got).abs() <= slack, "{expected} became {got}");
        });
        assert_eq!(left, right);
    }

    #[test]
    fn samples_come_back_as_they_went_in() {
        let mut noise = Noise(7);
        let samples: Vec<Sample> = (0..150).map(|at| a_busy_mac(at, 9, &mut noise)).collect();
        let mut history = History::new(3600);
        for sample in &samples {
            history.push(sample);
        }
        let back: Vec<Sample> = history.since(0).collect();
        assert_eq!(back.len(), samples.len());
        for (sample, back) in samples.iter().zip(back) {
            assert_eq!(kept(sample), back);
            assert_close(kept(sample), back);
        }
    }

    /// Regression: an hour of a large Mac cost the ring over 40 MB, more
    /// than the agent's whole budget of 30 MB (DESIGN.md).
    #[test]
    fn an_hour_of_a_large_mac_fits_the_budget() {
        let mut noise = Noise(11);
        let mut history = History::new(3600);
        for at in 0..3600 {
            history.push(&a_busy_mac(at, 40, &mut noise));
        }
        let bytes = history.bytes();
        assert!(bytes < 8 * 1024 * 1024, "{bytes} bytes for an hour");
    }

    /// A change of shape (a disk mounted, a sensor gone, a reading lost)
    /// starts a new block and loses nothing.
    #[test]
    fn a_changed_shape_starts_a_new_block() {
        let mut noise = Noise(3);
        let mut history = History::new(3600);
        let mut samples = Vec::new();
        for at in 0..12 {
            let mut sample = a_busy_mac(at, 3, &mut noise);
            match at {
                4..6 => sample.disks.truncate(2),
                6..8 => sample.sensors.gpu_watts = Metric::unavailable(Unit::Watts),
                8 => sample.cpu.offline = vec![3],
                _ => {}
            }
            history.push(&sample);
            samples.push(kept(&sample));
        }
        assert_eq!(history.blocks.len(), 5);
        assert_eq!(history.since(0).collect::<Vec<_>>(), samples);
    }

    /// A reading that cannot be scaled is kept as it is, not turned into
    /// a wrong number.
    #[test]
    fn a_reading_that_does_not_scale_is_kept_whole() {
        let mut history = History::new(3600);
        let mut sample = a_busy_mac(1, 0, &mut Noise(1));
        sample.load_avg = [f64::INFINITY, 1e300, 1.5];
        history.push(&sample);
        let back = history.since(0).next().expect("a sample");
        assert_eq!(back.load_avg, [f64::INFINITY, 1e300, 1.5]);
    }

    #[test]
    fn numbers_survive_their_encoding() {
        let numbers = [0, 1, -1, 63, 64, -65, 8191, i64::MAX, i64::MIN, 0, 0, 0];
        for value in numbers {
            let mut data = Vec::new();
            write_number(&mut data, value);
            let mut at = 0;
            assert_eq!(read_number(&data, &mut at), value);
            assert_eq!(at, data.len());
        }
        let previous = [5, 1, 9, 63, 0, 0, i64::MIN, 0, i64::MAX, 0, 0, 7];
        let mut data = Vec::new();
        write_differences(&mut data, &numbers, &previous);
        let mut back = previous;
        read_differences(&data, &mut 0, &mut back);
        assert_eq!(back, numbers);
    }

    /// The ring keeps its capacity and less than a block more, and a
    /// window starts where it was asked to.
    #[test]
    fn the_ring_is_bounded_and_windows_start_on_time() {
        let mut history = History::new(200);
        let mut noise = Noise(5);
        for at in 0..1000 {
            history.push(&a_busy_mac(at, 0, &mut noise));
            assert!(history.len() < 200 + BLOCK_SAMPLES);
        }
        assert!(history.len() >= 200);
        let from = 1_800_000_000_000 + 930 * 1003;
        let window: Vec<u64> = history.since(from).map(|s| s.timestamp_ms).collect();
        assert_eq!(window.len(), 70);
        assert_eq!(window[0], from);
        assert!(window.is_sorted());
    }

    /// Regression: an hour of a host with many cores was larger than any
    /// client reads, so its charts stayed empty (decision 0088).
    #[tokio::test]
    async fn an_answer_fits_what_a_client_reads() {
        let mut noise = Noise(13);
        let mut history = History::new(3600);
        let mut sample = a_busy_mac(0, 40, &mut noise);
        sample.cpu.cores = sample.cpu.cores.repeat(28);
        sample.cpu.state_percent = sample.cpu.state_percent.repeat(28);
        sample.cpu.busy_percent = sample.cpu.busy_percent.repeat(28);
        for at in 0..900 {
            sample.timestamp_ms = 1_800_000_000_000 + at * 1003;
            history.push(&sample);
        }
        let whole = serde_json::to_vec(&history.since(0).next()).expect("json");
        assert!(whole.len() * 900 > ztop_core::client::MAX_RESPONSE_BYTES);

        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = permits.try_acquire_owned().expect("free");
        let window = history.since(0).thinned(903, None);
        let body = axum::body::Body::new(Answer::new(903, window, permit));
        let bytes = axum::body::to_bytes(body, usize::MAX).await.expect("read");
        assert!(bytes.len() <= MAX_HISTORY_BYTES, "{}", bytes.len());
        assert!(bytes.len() > MAX_HISTORY_BYTES / 2, "{}", bytes.len());
    }

    /// A thinned window is even, ends with the newest sample, and keeps
    /// the same samples when it is asked for again a little later.
    #[test]
    fn a_thinned_window_is_even_and_stays_put() {
        let mut history = History::new(3600);
        let mut noise = Noise(17);
        let start = 1_800_000_000_000;
        for at in 0..600 {
            history.push(&a_busy_mac(at, 2, &mut noise));
        }
        let times = |history: &History, from| -> Vec<u64> {
            let window = history.since(from).thinned(600, Some(100));
            window.map(|sample| sample.timestamp_ms).collect()
        };
        let first = times(&history, start);
        assert!((90..=100).contains(&first.len()), "{}", first.len());
        assert_eq!(first.last(), Some(&(start + 599 * 1003)));
        for pair in first[..first.len() - 1].windows(2) {
            assert!((5_000..=8_100).contains(&(pair[1] - pair[0])), "{pair:?}");
        }
        for at in 600..603 {
            history.push(&a_busy_mac(at, 2, &mut noise));
        }
        let later = times(&history, start + 3 * 1003);
        let shared = &first[1..first.len() - 1];
        assert!(shared.iter().all(|time| later.contains(time)));

        // The samples that are kept are the ones that were taken.
        let all: Vec<Sample> = history.since(0).collect();
        for sample in history.since(0).thinned(603, Some(100)) {
            assert!(all.contains(&sample));
        }
        // Nothing is left out of a window that is already small enough.
        assert_eq!(history.since(0).thinned(603, Some(603)).count(), 603);
        assert_eq!(history.since(0).thinned(603, None).count(), 603);
        assert_eq!(History::new(9).since(0).thinned(60, Some(1)).count(), 0);
        // The fewest samples a window is thinned to.
        for points in [0, 1, 2] {
            let kept = history.since(0).thinned(603, Some(points)).count();
            assert!((1..=2).contains(&kept), "{kept}");
        }
    }

    /// The streamed answer is one JSON document, in order, with and
    /// without samples, and gives its permit back when it is read.
    #[tokio::test]
    async fn the_answer_is_one_json_document() {
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        for count in [0u64, 1, 130] {
            let mut history = History::new(3600);
            let mut noise = Noise(2);
            for at in 0..count {
                history.push(&a_busy_mac(at, 5, &mut noise));
            }
            let permit = permits.clone().try_acquire_owned().expect("free");
            let body = axum::body::Body::new(Answer::new(90, history.since(0), permit));
            assert_eq!(permits.available_permits(), 0, "held while unread");
            let bytes = axum::body::to_bytes(body, usize::MAX).await.expect("read");
            assert_eq!(permits.available_permits(), 1, "returned once read");
            let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
            assert_eq!(value["protocol"], PROTOCOL_VERSION);
            assert_eq!(value["seconds"], 90);
            let samples: Vec<Sample> =
                serde_json::from_value(value["samples"].clone()).expect("samples");
            assert_eq!(samples, history.since(0).collect::<Vec<_>>());
        }
    }
}
