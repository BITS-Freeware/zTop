// SPDX-License-Identifier: MIT OR Apache-2.0
//! macOS power, temperature and fan collector via IOReport and SMC.
//!
//! Sources (decision 0011):
//! - GPU watts: `GPU Energy` channel from IOReport "Energy Model" group.
//! - SMC temperatures: TCMb (CPU composite), Te07..Te0i (CPU die),
//!   Tg01 (GPU), Ta0P (ambient).
//! - SMC fans: F0Ac (current RPM), F0Mx (max RPM).
//! - System power: PSTR (whole-system draw).

use crate::model::*;
use crate::power;
use std::collections::HashMap;
use std::time::Instant;

// ── CoreFoundation opaque types ──────────────────────────────────────
type CFAllocatorRef = *const std::os::raw::c_void;
type CFStringRef = *const std::os::raw::c_void;
type CFIndex = isize;
type CFTypeID = u64;
type CFTypeRef = *const std::os::raw::c_void;
type CFDictionaryRef = *const std::os::raw::c_void;
type CFMutableDictionaryRef = *mut std::os::raw::c_void;
type CFArrayRef = *const std::os::raw::c_void;

// ── IOKit types ──────────────────────────────────────────────────────
// Mach/IOKit names are kept verbatim from the C headers.
#[allow(non_camel_case_types)]
type io_service_t = u32;
#[allow(non_camel_case_types)]
type io_connect_t = u32;
#[allow(non_camel_case_types)]
type mach_port_t = u32;
#[allow(non_camel_case_types)]
type kern_return_t = i32;
#[allow(non_camel_case_types)]
type task_t = mach_port_t;

// ── FFI declarations ─────────────────────────────────────────────────
unsafe extern "C" {
    // CoreFoundation
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        cstr: *const std::os::raw::c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFArrayGetCount(arr: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(arr: CFArrayRef, idx: CFIndex) -> CFTypeRef;
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(obj: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFStringCompare(a: CFStringRef, b: CFStringRef, options: u32) -> std::os::raw::c_int;
    fn CFRelease(obj: CFTypeRef);

    // IOKit
    fn IOServiceGetMatchingService(
        main_port: mach_port_t,
        matching: CFDictionaryRef,
    ) -> io_service_t;
    fn IOServiceMatching(name: *const std::os::raw::c_char) -> CFMutableDictionaryRef;
    fn IOServiceOpen(
        service: io_service_t,
        task: task_t,
        type_: u32,
        conn: *mut io_connect_t,
    ) -> kern_return_t;
    fn IOServiceClose(conn: io_connect_t) -> kern_return_t;
    fn IOConnectCallStructMethod(
        conn: io_connect_t,
        method_index: u32,
        input: *const std::os::raw::c_void,
        input_size: usize,
        output: *mut std::os::raw::c_void,
        output_size_ptr: *mut usize,
    ) -> kern_return_t;

    // IOReport
    fn IOReportCopyChannelsInGroup(
        group: CFStringRef,
        subgroup: CFStringRef,
        options: u64,
        reserved1: u64,
        reserved2: u64,
    ) -> CFMutableDictionaryRef;
    fn IOReportCreateSubscription(
        task: task_t,
        channels: CFMutableDictionaryRef,
        subscription_out: *mut CFMutableDictionaryRef,
        reserved: u64,
        reserved2: *mut std::os::raw::c_void,
    ) -> CFDictionaryRef;
    fn IOReportCreateSamples(
        subscription: CFDictionaryRef,
        channels: CFMutableDictionaryRef,
        previous_sample: *mut std::os::raw::c_void,
    ) -> CFDictionaryRef;
    fn IOReportSimpleGetIntegerValue(channel: CFDictionaryRef, error: *mut i32) -> u64;
    fn CFArrayGetTypeID() -> CFTypeID;

    // IORegistry (GPU busy, decision 0033)
    fn IORegistryEntryCreateCFProperty(
        entry: io_service_t,
        key: CFStringRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> CFTypeRef;
    fn CFNumberGetValue(
        number: CFTypeRef,
        the_type: i32,
        value_ptr: *mut std::os::raw::c_void,
    ) -> bool;

    // mach_task_self() is the macro form of this global (mach/mach.h).
    static mach_task_self_: mach_port_t;
    fn IOObjectRelease(object: io_service_t) -> kern_return_t;
}

const TASK_NULL: task_t = 0;
const KCFSTR_ENCODING_UTF8: u32 = 0x0800_0100;
const SMC_INDEX: u32 = 2;
const SMC_CMD_READ_BYTES: u8 = 5;
const SMC_CMD_READ_KEYINFO: u8 = 9;
/// The SMC's answer for a key the machine does not have.
const SMC_KEY_NOT_FOUND: u8 = 0x84;
const KERN_SUCCESS: kern_return_t = 0;

// ── SMCKeyData layout (canonical smc-command, probe18-verified) ──────
// C layout with natural alignment: key@0, vers(6)@4, pLimitData(18)@10,
// keyInfo(12)@28, result@40, status@41, data8@42, data32@44, bytes(32)@48
// = 80 bytes total. keyInfo.dataSize and keyInfo.dataType are host-order
// u32s; the big-endian byte expansion of dataType spells the four-
// character type code ("sp78", "fpe2", ...).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct SMCKeyData {
    key: u32,
    vers: [u8; 6],
    p_limit_data: [u8; 18],
    key_info: [u8; 12],
    result: i8,
    status: i8,
    data8: i8,
    data32: u32,
    bytes: [u8; 32],
}

impl SMCKeyData {
    fn new() -> Self {
        Self {
            key: 0,
            vers: [0; 6],
            p_limit_data: [0; 18],
            key_info: [0; 12],
            result: 0,
            status: 0,
            data8: 0,
            data32: 0,
            bytes: [0; 32],
        }
    }
}

/// Whether an SMC key's reported data size fits the answer's 32 bytes.
fn smc_size_fits(size: u32) -> bool {
    usize::try_from(size).is_ok_and(|size| size <= std::mem::size_of::<[u8; 32]>())
}

// ── SMC connection ───────────────────────────────────────────────────
#[derive(Debug)]
struct SmcConn {
    conn: io_connect_t,
    /// Size and type of each key asked for, `None` for a key this Mac
    /// does not have. They never change while the machine runs, and
    /// asking again doubles the calls a reading takes.
    keys: HashMap<u32, Option<(u32, u32)>>,
}

impl Drop for SmcConn {
    fn drop(&mut self) {
        unsafe {
            IOServiceClose(self.conn);
        }
    }
}

impl SmcConn {
    fn new() -> Option<Self> {
        // Try AppleSMC first, fall back to AppleSMCKeysEndpoint (probe18)
        let names: [&[u8]; 2] = [b"AppleSMC\0", b"AppleSMCKeysEndpoint\0"];
        let mut svc: io_service_t = 0;
        for name in &names {
            unsafe {
                let dict = IOServiceMatching(name.as_ptr() as *const _);
                if !dict.is_null() {
                    // IOServiceGetMatchingService consumes the matching
                    // dictionary, so there is nothing to release here.
                    svc = IOServiceGetMatchingService(0, dict);
                    if svc != 0 {
                        break;
                    }
                }
            }
        }
        if svc == 0 {
            return None;
        }
        let mut conn: io_connect_t = 0;
        let kr = unsafe { IOServiceOpen(svc, mach_task_self_, 0, &mut conn) };
        // The service object goes either way: once open, the connection
        // is ours; when the open failed, nothing holds it.
        unsafe {
            IOObjectRelease(svc);
        }
        if kr != KERN_SUCCESS || conn == 0 {
            return None;
        }
        Some(SmcConn {
            conn,
            keys: HashMap::new(),
        })
    }

    fn keycode(key: &str) -> u32 {
        let b = key.as_bytes();
        ((b[0] as u32) << 24) | ((b[1] as u32) << 16) | ((b[2] as u32) << 8) | (b[3] as u32)
    }

    /// The size and type of a key, asked of the SMC once.
    fn key_info(&mut self, key_code: u32) -> Option<(u32, u32)> {
        if let Some(known) = self.keys.get(&key_code) {
            return *known;
        }
        // The keyinfo response overwrites the request struct in place and
        // does not echo the key back, so the read that follows sets the
        // key code again (smc-command uses two structs for the same
        // reason).
        let mut kd = SMCKeyData::new();
        kd.key = key_code;
        kd.data8 = SMC_CMD_READ_KEYINFO as i8;
        let mut out_size = std::mem::size_of::<SMCKeyData>();
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.conn,
                SMC_INDEX,
                &kd as *const _ as *const _,
                std::mem::size_of::<SMCKeyData>(),
                &mut kd as *mut _ as *mut _,
                &mut out_size,
            )
        };
        if kr != KERN_SUCCESS {
            return None;
        }
        if kd.result != 0 {
            // Only a missing key stays missing; any other refusal may
            // pass, so it is asked again.
            if kd.result.cast_unsigned() == SMC_KEY_NOT_FOUND {
                self.keys.insert(key_code, None);
            }
            return None;
        }
        // keyInfo fields are host-order u32s: dataSize is little-endian,
        // and dataType's big-endian byte expansion spells the type code.
        let size = u32::from_le_bytes(kd.key_info[0..4].try_into().ok()?);
        let dt = u32::from_le_bytes(kd.key_info[4..8].try_into().ok()?);
        // The answer has room for 32 bytes; a key that claims more would
        // index past it and panic the sampler (audit F-16).
        let info = smc_size_fits(size).then_some((size, dt));
        self.keys.insert(key_code, info);
        info
    }

    /// Read key bytes + dataType. Returns None if key doesn't exist.
    fn read_bytes(&mut self, key: &str) -> Option<(u32, Vec<u8>)> {
        let key_code = Self::keycode(key);
        let (size, dt) = self.key_info(key_code)?;

        // Now read the actual bytes; the request carries the expected
        // size in keyInfo.dataSize (probe18).
        let mut out_size2 = std::mem::size_of::<SMCKeyData>();
        let mut kd2 = SMCKeyData::new();
        kd2.key = key_code;
        kd2.data8 = SMC_CMD_READ_BYTES as i8;
        kd2.key_info[0..4].copy_from_slice(&size.to_le_bytes());
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.conn,
                SMC_INDEX,
                &kd2 as *const _ as *const _,
                std::mem::size_of::<SMCKeyData>(),
                &mut kd2 as *mut _ as *mut _,
                &mut out_size2,
            )
        };
        if kr != KERN_SUCCESS || kd2.result != 0 {
            return None;
        }
        Some((dt, kd2.bytes[..size as usize].to_vec()))
    }

    /// Decode bytes by dataType (canonical smc-command logic).
    fn decode_value(dt: u32, bytes: &[u8]) -> Option<f64> {
        let type_str = dt.to_be_bytes();
        if type_str == *b"flt " && bytes.len() == 4 {
            // Canonical smc-command reads floats with a plain memcpy, i.e.
            // little-endian in memory (smc-ref.c printFLT).
            return Some(power::f32_le4(bytes)? as f64);
        }
        if type_str == *b"fpe2" && bytes.len() == 2 {
            // Fixed-point: value = raw / 4
            let raw = u16::from_be_bytes(bytes.try_into().ok()?);
            return Some(raw as f64 / 4.0);
        }
        if type_str == *b"ui8 " && bytes.len() == 1 {
            return Some(bytes[0] as f64);
        }
        if type_str == *b"ui16" && bytes.len() == 2 {
            return Some(u16::from_be_bytes(bytes.try_into().ok()?) as f64);
        }
        if type_str == *b"ui32" && bytes.len() == 4 {
            return Some(u32::from_be_bytes(bytes.try_into().ok()?) as f64);
        }
        if type_str == *b"si8 " && bytes.len() == 1 {
            return Some(bytes[0] as i8 as f64);
        }
        if type_str == *b"sp78" && bytes.len() == 2 {
            // Signed 7.8 fixed point: big-endian, 1/256 per LSB
            // (smc-ref.c printSP78, probe18 decode).
            return Some(i16::from_be_bytes(bytes.try_into().ok()?) as f64 / 256.0);
        }
        if type_str == *b"{pwm" && bytes.len() == 2 {
            // Fan percentage: raw / 65536 * 100
            let raw = u16::from_be_bytes(bytes.try_into().ok()?);
            return Some(raw as f64 / 655.36);
        }
        None
    }

    /// Read a single SMC key, decode to f64. Returns None if key missing/unreadable.
    fn read_key(&mut self, key: &str) -> Option<f64> {
        let (dt, bytes) = self.read_bytes(key)?;
        Self::decode_value(dt, &bytes)
    }

    /// Read all configured SMC sensors.
    fn read_sensors(&mut self, sensors: &mut Sensors) {
        // Temperatures
        let temp_keys = [
            ("TCMb", "CPU composite"),
            ("Te07", "CPU die 7"),
            ("Te08", "CPU die 8"),
            ("Te09", "CPU die 9"),
            ("Te0i", "CPU die i"),
            ("Tg01", "GPU"),
            ("Ta0P", "Ambient"),
        ];
        for (key, label) in &temp_keys {
            if let Some(value) = self.read_key(key) {
                sensors.temps.push(TempSensor {
                    label: label.to_string(),
                    celsius: Metric::available(value, Unit::Celsius),
                });
            }
        }

        // Fans
        let fan_keys = [("F0Ac", "Fan 0 current"), ("F0Mx", "Fan 0 max")];
        for (key, label) in &fan_keys {
            if let Some(value) = self.read_key(key) {
                sensors.fans.push(Fan {
                    label: label.to_string(),
                    rpm: Metric::available(value, Unit::RevolutionsPerMinute),
                });
            }
        }

        // System power (PSTR)
        if let Some(value) = self.read_key("PSTR") {
            sensors.system_watts = Metric::available(value, Unit::Watts);
        }
    }
}

// ── GPU Energy from IOReport ─────────────────────────────────────────
// Call shapes verified by probes 17 and 20: IOReportCreateSubscription
// takes TASK_NULL and returns the root dictionary plus the subscription
// out-parameter; IOReportCreateSamples(root, subscription, previous)
// yields a cooked sample whose IOReportSimpleGetIntegerValue reads the
// cumulative counter, so the window energy is the difference of two
// cooked readings. Channel names live in LegendChannel[2]; the channel
// dicts in a sample carry no IOReportChannelName key. The channel,
// root and subscription dictionaries live as long as the collector and
// are released when it drops; each refresh releases the sample it
// replaces, so one sample is alive at a time.
#[derive(Debug)]
struct GpuEnergy {
    channels: CFMutableDictionaryRef,
    root: CFDictionaryRef,
    subscription: CFMutableDictionaryRef,
    prev_sample: CFDictionaryRef,
    prev_value: Option<i64>,
    prev_at: Instant,
    index: Option<CFIndex>,
    primed: bool,
}

impl GpuEnergy {
    fn new() -> Option<Self> {
        unsafe {
            let name = CFStringCreateWithCString(
                std::ptr::null(),
                c"Energy Model".as_ptr() as *const _,
                KCFSTR_ENCODING_UTF8,
            );
            let channels = IOReportCopyChannelsInGroup(name, std::ptr::null(), 0, 0, 0);
            CFRelease(name as CFTypeRef);
            if channels.is_null() {
                return None;
            }
            let mut sub: CFMutableDictionaryRef = std::ptr::null_mut();
            let root =
                IOReportCreateSubscription(TASK_NULL, channels, &mut sub, 0, std::ptr::null_mut());
            // Every early return releases what was created so far: a
            // collector that cannot start must not leak its setup.
            let give_up = |samples: &[CFDictionaryRef]| {
                for &sample in samples {
                    CFRelease(sample as CFTypeRef);
                }
                if !sub.is_null() {
                    CFRelease(sub as CFTypeRef);
                }
                if !root.is_null() {
                    CFRelease(root as CFTypeRef);
                }
                CFRelease(channels as CFTypeRef);
                None
            };
            if root.is_null() || sub.is_null() {
                return give_up(&[]);
            }
            // Baseline sample, then a cooked sample over a zero window:
            // cooked dicts carry LegendChannel names and readable values.
            let s1 = IOReportCreateSamples(root, sub, std::ptr::null_mut());
            if s1.is_null() {
                return give_up(&[]);
            }
            let s2 = IOReportCreateSamples(root, sub, s1 as *mut _);
            CFRelease(s1 as CFTypeRef);
            if s2.is_null() {
                return give_up(&[]);
            }
            let index = Self::gpu_index(s2);
            let value = match index {
                Some(i) => Self::read_index(s2, i),
                None => None,
            };
            if index.is_some() && value.is_none() {
                return give_up(&[s2]);
            }
            Some(GpuEnergy {
                channels,
                root,
                subscription: sub,
                prev_sample: s2,
                prev_value: value,
                prev_at: Instant::now(),
                index,
                primed: false,
            })
        }
    }

    /// Index of the `GPU Energy` channel in a sample's channel array.
    fn gpu_index(sample: CFDictionaryRef) -> Option<CFIndex> {
        unsafe {
            let channels_key = CFStringCreateWithCString(
                std::ptr::null(),
                c"IOReportChannels".as_ptr() as *const _,
                KCFSTR_ENCODING_UTF8,
            );
            let arr = CFDictionaryGetValue(sample, channels_key);
            CFRelease(channels_key as CFTypeRef);
            if arr.is_null() {
                return None;
            }
            let legend_key = CFStringCreateWithCString(
                std::ptr::null(),
                c"LegendChannel".as_ptr() as *const _,
                KCFSTR_ENCODING_UTF8,
            );
            let target = CFStringCreateWithCString(
                std::ptr::null(),
                c"GPU Energy".as_ptr() as *const _,
                KCFSTR_ENCODING_UTF8,
            );
            let mut found: Option<CFIndex> = None;
            let count = CFArrayGetCount(arr);
            for i in 0..count {
                let chan = CFArrayGetValueAtIndex(arr, i);
                if chan.is_null() {
                    continue;
                }
                // The display name is the third element of the legend array.
                let legend = CFDictionaryGetValue(chan, legend_key);
                if legend.is_null() || CFGetTypeID(legend) != CFArrayGetTypeID() {
                    continue;
                }
                let name = CFArrayGetValueAtIndex(legend, 2);
                if name.is_null() || CFGetTypeID(name) != CFStringGetTypeID() {
                    continue;
                }
                if CFStringCompare(name, target, 0) == 0 {
                    found = Some(i);
                    break;
                }
            }
            CFRelease(legend_key as CFTypeRef);
            CFRelease(target as CFTypeRef);
            found
        }
    }

    /// Cumulative GPU Energy reading at `index`, None when unreadable.
    fn read_index(sample: CFDictionaryRef, index: CFIndex) -> Option<i64> {
        unsafe {
            let channels_key = CFStringCreateWithCString(
                std::ptr::null(),
                c"IOReportChannels".as_ptr() as *const _,
                KCFSTR_ENCODING_UTF8,
            );
            let arr = CFDictionaryGetValue(sample, channels_key);
            CFRelease(channels_key as CFTypeRef);
            if arr.is_null() || index < 0 || index >= CFArrayGetCount(arr) {
                return None;
            }
            let chan = CFArrayGetValueAtIndex(arr, index);
            if chan.is_null() {
                return None;
            }
            let mut err: i32 = 0;
            let value = IOReportSimpleGetIntegerValue(chan, &mut err);
            if err != 0 {
                return None;
            }
            Some(value as i64)
        }
    }

    /// Watts over the window since the previous readable sample. The
    /// first call only primes the baseline (no rate yet), mirroring the
    /// CPU-rate contract of the live collector.
    fn sample(&mut self) -> Option<f64> {
        let now = Instant::now();
        let cooked = unsafe {
            IOReportCreateSamples(self.root, self.subscription, self.prev_sample as *mut _)
        };
        if cooked.is_null() {
            return None;
        }
        // The previous sample is replaced, so it is released: one
        // sample lives at a time, not one per refresh.
        let previous = std::mem::replace(&mut self.prev_sample, cooked);
        unsafe { CFRelease(previous as CFTypeRef) };
        let index = self.index?;
        let value = Self::read_index(cooked, index)?;
        let elapsed = now.duration_since(self.prev_at).as_secs_f64();
        let watts = if self.primed {
            let delta = value.checked_sub(self.prev_value?)?;
            power::watts_from_energy_delta(delta, elapsed)
        } else {
            None
        };
        self.prev_value = Some(value);
        self.prev_at = now;
        self.primed = true;
        watts
    }
}

// ── GPU utilization from the IORegistry ──────────────────────────────
// The IOGPU device's PerformanceStatistics dictionary carries
// "Device Utilization %", the same unprivileged estimate the system's
// own GPU-history graph reads. The IOReport "GPU Stats" histograms are
// no alternative unprivileged: their channels answer the simple integer
// reader with a 2^63 sentinel and the residency lives in a private
// RawElements blob, so the registry number is the honest source
// (decision 0033, verified live under a Metal load).
#[derive(Debug)]
struct GpuUtil {
    service: io_service_t,
}

impl Drop for GpuUtil {
    fn drop(&mut self) {
        unsafe {
            IOObjectRelease(self.service);
        }
    }
}

impl GpuUtil {
    /// Find the GPU service. IOGPU is the graphics accelerator's class
    /// on every supported macOS; AGXAccelerator is the older name kept
    /// as a fallback, like the SMC connection's two service names.
    fn new() -> Option<Self> {
        let names: [&[u8]; 2] = [b"IOGPU\0", b"AGXAccelerator\0"];
        let mut svc: io_service_t = 0;
        for name in &names {
            unsafe {
                let dict = IOServiceMatching(name.as_ptr() as *const _);
                if !dict.is_null() {
                    // IOServiceGetMatchingService consumes the matching
                    // dictionary, so there is nothing to release here.
                    svc = IOServiceGetMatchingService(0, dict);
                    if svc != 0 {
                        break;
                    }
                }
            }
        }
        if svc == 0 {
            return None;
        }
        // The service handle stays alive for the collector's lifetime:
        // every sample reads its registry properties through it.
        Some(GpuUtil { service: svc })
    }

    /// The "Device Utilization %" reading, or None when the registry
    /// does not carry it. Instantaneous, so it is available from the
    /// first sample — no delta priming.
    fn busy_percent(&self) -> Option<f64> {
        unsafe {
            // Only the one property is copied out: the entry's others are
            // large, and this runs every sample.
            let perf_key = CFStringCreateWithCString(
                std::ptr::null(),
                c"PerformanceStatistics".as_ptr() as *const _,
                KCFSTR_ENCODING_UTF8,
            );
            let perf = IORegistryEntryCreateCFProperty(self.service, perf_key, std::ptr::null(), 0);
            CFRelease(perf_key as CFTypeRef);
            let read = if perf.is_null() {
                None
            } else {
                let stat_key = CFStringCreateWithCString(
                    std::ptr::null(),
                    c"Device Utilization %".as_ptr() as *const _,
                    KCFSTR_ENCODING_UTF8,
                );
                let stat = CFDictionaryGetValue(perf as CFDictionaryRef, stat_key);
                CFRelease(stat_key as CFTypeRef);
                if stat.is_null() {
                    None
                } else {
                    let mut value: i64 = 0;
                    // kCFNumberSInt64Type = 4; CF converts any number type.
                    // Zero is a legitimate idle reading; reject only
                    // negative junk and cap the top (a 2^63 sentinel
                    // would clamp to 100 otherwise).
                    if CFNumberGetValue(stat, 4, &mut value as *mut _ as *mut _) && value >= 0 {
                        Some(value.min(100) as f64)
                    } else {
                        None
                    }
                }
            };
            // The dictionary is ours; the values referenced from it are
            // not, so only it is released.
            if !perf.is_null() {
                CFRelease(perf);
            }
            read
        }
    }
}

impl Drop for GpuEnergy {
    /// The collector owns its setup and its one live sample.
    fn drop(&mut self) {
        unsafe {
            CFRelease(self.prev_sample as CFTypeRef);
            CFRelease(self.subscription as CFTypeRef);
            CFRelease(self.root as CFTypeRef);
            CFRelease(self.channels as CFTypeRef);
        }
    }
}

// ── Thermal pressure via pmset ───────────────────────────────────────
/// Map `pmset -g therm` output to a pressure level (0 = none).
///
/// Only the no-warning shape is verifiable on the development machine;
/// any other output stays unavailable rather than guessed (decision
/// 0033). Pure so the tests cover it without a live host.
fn thermal_level(text: &str) -> Option<u8> {
    if text.contains("No thermal warning level has been recorded") {
        return Some(0);
    }
    None
}

/// Run `pmset -g therm`, killed after two seconds, and map it to a
/// pressure level.
fn thermal_pressure_level() -> Option<u8> {
    let mut pmset = std::process::Command::new("pmset");
    pmset.arg("-g").arg("therm");
    let out = power::output_within(pmset, std::time::Duration::from_secs(2))?;
    thermal_level(&String::from_utf8_lossy(&out))
}

// ── Combined power collector ─────────────────────────────────────────
#[derive(Debug)]
pub struct MacOsPower {
    smc: Option<SmcConn>,
    gpu: Option<GpuEnergy>,
    gpu_util: Option<GpuUtil>,
    history: PowerHistory,
    /// Thermal pressure, read at most every [`power::THERMAL_EVERY`].
    thermal: power::Every<Option<u8>>,
}

impl Default for MacOsPower {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsPower {
    pub fn new() -> Self {
        Self {
            smc: SmcConn::new(),
            gpu: GpuEnergy::new(),
            gpu_util: GpuUtil::new(),
            history: PowerHistory::new(),
            thermal: power::Every::new(power::THERMAL_EVERY),
        }
    }

    /// Read all power-related sensors. Fills Sensors fields in-place,
    /// plus the Apple Silicon power metrics (current/average/peak and
    /// the history window). Never fails the whole sample — missing
    /// sources stay unavailable.
    pub fn sample(&mut self, sensors: &mut Sensors, silicon: &mut AppleSilicon, timestamp_ms: u64) {
        // SMC sensors (temps, fans, system power)
        if let Some(ref mut smc) = self.smc {
            smc.read_sensors(sensors);
        }

        // GPU energy (delta-based, first sample is unavailable)
        if let Some(ref mut gpu) = self.gpu
            && let Some(watts) = gpu.sample()
        {
            sensors.gpu_watts = Metric::available(watts, Unit::Watts);
        }

        // GPU busy percent from the IORegistry (decision 0033): an
        // instantaneous estimate, available from the first sample.
        if let Some(ref gpu_util) = self.gpu_util
            && let Some(percent) = gpu_util.busy_percent()
        {
            silicon.gpu_busy_percent = Metric::available(percent, Unit::Percent);
        }

        // Thermal pressure via `pmset -g therm` (decision 0033), at most
        // every 30 seconds.
        if let Some(level) = self.thermal.get(Instant::now(), thermal_pressure_level) {
            silicon.thermal_pressure = Metric::available(f64::from(level), Unit::Count);
        }

        // PSTR is the whole-system draw (CPU + GPU + ANE + other), so it
        // is the honest "current power" for the Apple Silicon screen.
        // Package-only power needs IOReport CPU energy, which stays
        // unavailable unprivileged (decision 0013).
        silicon.current_watts = sensors.system_watts;
        if sensors.system_watts.available {
            self.history.push(timestamp_ms, sensors.system_watts.value);
        }
        silicon.average_watts = self.history.average_watts();
        silicon.peak_watts = self.history.peak_watts();
        silicon.power_history = self.history.samples().to_vec();
    }
}

// ── Whole-system power history ───────────────────────────────────────

/// How many power samples the Apple Silicon screen keeps. At the usual
/// 2 s refresh that is a 4-minute window.
pub(crate) const POWER_HISTORY_CAP: usize = 120;

/// Ring of recent whole-system power readings, for the average/peak
/// lines and the history chart. Pure data — unit-tested without any
/// FFI connection.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PowerHistory {
    cap: usize,
    ring: Vec<PowerSample>,
}

impl PowerHistory {
    pub(crate) fn new() -> Self {
        Self::with_cap(POWER_HISTORY_CAP)
    }

    fn with_cap(cap: usize) -> Self {
        Self {
            cap,
            ring: Vec::new(),
        }
    }

    /// Append one reading, dropping the oldest past the cap.
    fn push(&mut self, timestamp_ms: u64, watts: f64) {
        self.ring.push(PowerSample {
            timestamp_ms,
            watts,
        });
        if self.ring.len() > self.cap {
            self.ring.remove(0);
        }
    }

    /// Mean over the window; unavailable until the first reading lands.
    fn average_watts(&self) -> Metric {
        if self.ring.is_empty() {
            return Metric::unavailable(Unit::Watts);
        }
        let sum: f64 = self.ring.iter().map(|sample| sample.watts).sum();
        Metric::available(sum / self.ring.len() as f64, Unit::Watts)
    }

    /// Highest reading in the window; unavailable until the first
    /// reading lands.
    fn peak_watts(&self) -> Metric {
        self.ring
            .iter()
            .map(|sample| sample.watts)
            .reduce(f64::max)
            .map(|watts| Metric::available(watts, Unit::Watts))
            .unwrap_or_else(|| Metric::unavailable(Unit::Watts))
    }

    fn samples(&self) -> &[PowerSample] {
        &self.ring
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression (audit F-16): a key whose reported size passed 32
    /// bytes was sliced out of the 32-byte answer and panicked.
    #[test]
    fn an_smc_key_larger_than_the_answer_is_refused() {
        assert!(smc_size_fits(0));
        assert!(smc_size_fits(32));
        assert!(!smc_size_fits(33));
        assert!(!smc_size_fits(u32::MAX));
    }

    /// How often each live source is read below. 0.2.1 ended within
    /// seconds of starting on an M5 Pro, while tests that read each
    /// source once or twice passed.
    const READS: usize = 40;

    /// Runs `read` as a collector would, only faster.
    fn repeat(mut read: impl FnMut()) {
        for _ in 0..READS {
            read();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    // Each source is read alone, so a source that breaks the process
    // names itself. A machine without the source has nothing to read.

    #[test]
    fn gpu_energy_survives_repeated_samples() {
        let Some(mut gpu) = GpuEnergy::new() else {
            return;
        };
        repeat(|| {
            if let Some(watts) = gpu.sample() {
                // The counter moves in steps, so a short window can read
                // far above the real draw; only its sign is certain.
                assert!(watts.is_finite() && watts >= 0.0, "{watts} W");
            }
        });
    }

    #[test]
    fn gpu_busy_survives_repeated_reads() {
        let Some(gpu) = GpuUtil::new() else {
            return;
        };
        repeat(|| {
            if let Some(percent) = gpu.busy_percent() {
                assert!((0.0..=100.0).contains(&percent), "{percent} %");
            }
        });
    }

    #[test]
    fn smc_sensors_survive_repeated_reads() {
        let Some(mut smc) = SmcConn::new() else {
            return;
        };
        let mut first = Sensors::default();
        smc.read_sensors(&mut first);
        repeat(|| {
            let mut again = Sensors::default();
            smc.read_sensors(&mut again);
            assert_eq!(again.temps.len(), first.temps.len());
            assert_eq!(again.fans.len(), first.fans.len());
        });
    }

    #[test]
    fn power_history_starts_unavailable() {
        let history = PowerHistory::new();
        assert!(!history.average_watts().available);
        assert!(!history.peak_watts().available);
        assert!(history.samples().is_empty());
    }

    #[test]
    fn power_history_averages_and_peaks() {
        let mut history = PowerHistory::with_cap(4);
        history.push(1, 5.0);
        history.push(2, 9.0);
        history.push(3, 7.0);
        assert!(history.average_watts().available);
        assert_eq!(history.average_watts().value, 7.0);
        assert!(history.peak_watts().available);
        assert_eq!(history.peak_watts().value, 9.0);
        let samples = history.samples();
        assert_eq!(samples.len(), 3);
        assert_eq!(samples[0].watts, 5.0);
        assert_eq!(samples[2].timestamp_ms, 3);
    }

    #[test]
    fn power_history_caps_at_the_window() {
        let mut history = PowerHistory::with_cap(3);
        for i in 0..5 {
            history.push(i, i as f64);
        }
        assert_eq!(history.samples().len(), 3);
        // The two oldest samples (0 and 1) were dropped.
        assert_eq!(history.samples()[0].watts, 2.0);
        assert_eq!(history.samples()[2].watts, 4.0);
        // Peak only covers what remains in the window.
        assert_eq!(history.peak_watts().value, 4.0);
    }

    #[test]
    fn thermal_level_reads_the_no_warning_shape() {
        assert_eq!(
            thermal_level("Note: No thermal warning level has been recorded\n"),
            Some(0)
        );
    }

    #[test]
    fn thermal_level_stays_unavailable_on_unknown_shapes() {
        // The nonzero shapes were never observed on the development
        // machine, so anything else is honest absence, not a guess.
        assert_eq!(thermal_level("CPU_Speed_Limit = 50\n"), None);
        assert_eq!(thermal_level(""), None);
    }
}
