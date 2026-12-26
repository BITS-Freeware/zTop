// SPDX-License-Identifier: MIT OR Apache-2.0
//! macOS power, temperature and fan collector via IOReport and SMC.
//!
//! Sources (decision 0011):
//! - GPU watts: `GPU Energy` channel from IOReport "Energy Model" group.
//! - SMC temperatures: every Tp and Te key (CPU) and Tg key (GPU), as a
//!   hottest and an average (decision 0090).
//! - SMC fans: F0Ac (current RPM) and F0Mx (max RPM), and the same for
//!   each further fan that FNum counts (decision 0100).
//! - Thermal pressure: the level macOS publishes (decision 0100).
//! - System power: PSTR (whole-system draw).

use crate::model::*;
use crate::power::{self, TempGroup};
use std::collections::HashMap;
use std::time::{Duration, Instant};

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
        subscribed_out: *mut CFMutableDictionaryRef,
        reserved: u64,
        reserved2: *mut std::os::raw::c_void,
    ) -> CFTypeRef;
    // The last argument of the three calls below is undocumented. Every
    // known caller passes null, and so does zTop (decision 0089).
    fn IOReportCreateSamples(
        subscription: CFTypeRef,
        channels: CFMutableDictionaryRef,
        reserved: *mut std::os::raw::c_void,
    ) -> CFDictionaryRef;
    fn IOReportCreateSamplesDelta(
        previous: CFDictionaryRef,
        current: CFDictionaryRef,
        reserved: *mut std::os::raw::c_void,
    ) -> CFDictionaryRef;
    fn IOReportSimpleGetIntegerValue(
        channel: CFDictionaryRef,
        reserved: *mut std::os::raw::c_void,
    ) -> i64;
    fn IOReportChannelGetChannelName(channel: CFDictionaryRef) -> CFStringRef;
    fn CFDictionaryGetTypeID() -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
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

    // notify(3)
    fn notify_register_check(
        name: *const std::os::raw::c_char,
        out_token: *mut std::os::raw::c_int,
    ) -> u32;
    fn notify_get_state(token: std::os::raw::c_int, state: *mut u64) -> u32;
    fn notify_cancel(token: std::os::raw::c_int) -> u32;
}

const NOTIFY_STATUS_OK: u32 = 0;

const TASK_NULL: task_t = 0;
const KCFSTR_ENCODING_UTF8: u32 = 0x0800_0100;
const SMC_INDEX: u32 = 2;
const SMC_CMD_READ_BYTES: u8 = 5;
const SMC_CMD_READ_INDEX: u8 = 8;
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

// ── CoreFoundation ownership ─────────────────────────────────────────
/// A CoreFoundation object this process owns, from a `Create` or `Copy`
/// call. It is released once, on drop, and never null.
#[derive(Debug)]
struct Owned(CFTypeRef);

impl Owned {
    /// Takes over what a `Create` or `Copy` call returned; `None` when
    /// it returned null.
    ///
    /// # Safety
    ///
    /// `object` is null, or an object the caller owns and hands over.
    unsafe fn new(object: CFTypeRef) -> Option<Self> {
        // Not `then_some`: that builds the value first, and dropping it
        // would release null.
        if object.is_null() {
            None
        } else {
            Some(Self(object))
        }
    }

    fn string(text: &std::ffi::CStr) -> Option<Self> {
        // SAFETY: the call copies the text and returns a new string.
        unsafe {
            Self::new(CFStringCreateWithCString(
                std::ptr::null(),
                text.as_ptr(),
                KCFSTR_ENCODING_UTF8,
            ))
        }
    }

    /// The value under `key`, when this is a dictionary that has it. The
    /// value belongs to the dictionary.
    fn get(&self, key: &std::ffi::CStr) -> Option<CFTypeRef> {
        let key = Self::string(key)?;
        // SAFETY: both objects are alive, and this one is a dictionary.
        unsafe {
            if CFGetTypeID(self.0) != CFDictionaryGetTypeID() {
                return None;
            }
            let value = CFDictionaryGetValue(self.0, key.0);
            (!value.is_null()).then_some(value)
        }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the object is ours, and nothing else releases it.
        unsafe { CFRelease(self.0) };
    }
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

    /// The name of the key at `index` in the SMC's own list.
    fn key_at(&self, index: u32) -> Option<String> {
        let mut kd = SMCKeyData::new();
        kd.data8 = SMC_CMD_READ_INDEX as i8;
        kd.data32 = index;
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
        if kr != KERN_SUCCESS || kd.result != 0 {
            return None;
        }
        String::from_utf8(kd.key.to_be_bytes().to_vec()).ok()
    }

    /// Every key of this Mac that belongs to a temperature group. The
    /// names differ between chips, so they are asked for. On an Intel
    /// Mac the same prefixes name other parts.
    fn find_groups(&mut self) -> Vec<(TempGroup, String)> {
        if !cfg!(target_arch = "aarch64") {
            return Vec::new();
        }
        let count = self.read_key("#KEY").unwrap_or(0.0) as u32;
        (0..count)
            .filter_map(|index| {
                let key = self.key_at(index)?;
                Some((TempGroup::of(&key)?, key))
            })
            .collect()
    }
}

// ── SMC sensors ──────────────────────────────────────────────────────
/// How long the grouped temperatures stay fresh while somebody watches,
/// and while nobody does. An M5 Pro has 65 of these sensors, and each one
/// read is a call to the SMC (decision 0097).
const GROUPS_EVERY: Duration = Duration::from_secs(10);
const IDLE_GROUPS_EVERY: Duration = Duration::from_secs(30);

/// The temperatures, fans, and system power the SMC reports.
#[derive(Debug)]
struct SmcSensors {
    smc: SmcConn,
    /// The keys of the temperature groups, found once.
    groups: Vec<(TempGroup, String)>,
    group_temps: power::Every<Vec<TempSensor>>,
    /// Each fan's highest speed, which never changes.
    fan_max: Vec<Option<f64>>,
}

/// How many fans to read: what `FNum` says, up to the ten that a key's
/// one digit can name. A Mac that does not say is asked about one.
fn fan_count(told: Option<f64>) -> usize {
    told.map_or(1, |count| count.clamp(0.0, 10.0) as usize)
}

impl SmcSensors {
    fn new() -> Option<Self> {
        let mut smc = SmcConn::new()?;
        let fans = fan_count(smc.read_key("FNum"));
        Some(Self {
            groups: smc.find_groups(),
            fan_max: (0..fans)
                .map(|fan| smc.read_key(&format!("F{fan}Mx")))
                .collect(),
            smc,
            group_temps: power::Every::new(GROUPS_EVERY),
        })
    }

    fn read(&mut self, sensors: &mut Sensors) {
        let Self {
            smc,
            groups,
            group_temps,
            fan_max,
        } = self;
        // Temperatures of the CPU and the GPU (decision 0090).
        sensors.temps.extend(group_temps.get(Instant::now(), || {
            let readings: Vec<(TempGroup, f64)> = groups
                .iter()
                .filter_map(|(group, key)| Some((*group, smc.read_key(key)?)))
                .collect();
            power::group_temps(&readings)
        }));

        // Fans
        for (fan, max) in fan_max.iter().enumerate() {
            let current = smc.read_key(&format!("F{fan}Ac"));
            for (value, which) in [(current, "current"), (*max, "max")] {
                if let Some(value) = value {
                    sensors.fans.push(Fan {
                        label: format!("Fan {fan} {which}"),
                        rpm: Metric::available(value, Unit::RevolutionsPerMinute),
                    });
                }
            }
        }

        // System power (PSTR)
        if let Some(value) = smc.read_key("PSTR") {
            sensors.system_watts = Metric::available(value, Unit::Watts);
        }
    }
}

// ── GPU Energy from IOReport ─────────────────────────────────────────
/// How far apart two samples of the energy counters are: each one takes
/// about a millisecond (decision 0097). The watts are the average over
/// that time, and stand until the next pair.
const ENERGY_EVERY: Duration = Duration::from_secs(5);
/// The shortest first window: the counter moves in steps, so a shorter
/// one can read far above the real draw.
const FIRST_WINDOW: Duration = Duration::from_millis(500);

// A subscription to the "Energy Model" group is sampled once per refresh,
// and `IOReportCreateSamplesDelta` gives what each channel counted since
// the sample before (decision 0089). The delta carries its own channel
// list, which need not keep the order of the request, so `GPU Energy` is
// found by name each time. The group holds a handful of channels.
#[derive(Debug)]
struct GpuEnergy {
    previous: Owned,
    previous_at: Instant,
    /// The watts over the last window, `None` before the first one ends.
    watts: Option<f64>,
    subscription: Owned,
    /// The channels the subscription settled on, which samples take.
    subscribed: Owned,
}

impl GpuEnergy {
    fn new() -> Option<Self> {
        let group = Owned::string(c"Energy Model")?;
        // SAFETY: each call gets live objects, and what it returns or
        // stores in `subscribed` is a new reference.
        let (subscription, subscribed) = unsafe {
            let channels = Owned::new(
                IOReportCopyChannelsInGroup(group.0, std::ptr::null(), 0, 0, 0).cast_const(),
            )?;
            let mut subscribed: CFMutableDictionaryRef = std::ptr::null_mut();
            let subscription = Owned::new(IOReportCreateSubscription(
                TASK_NULL,
                channels.0.cast_mut(),
                &mut subscribed,
                0,
                std::ptr::null_mut(),
            ));
            let subscribed = Owned::new(subscribed.cast_const());
            (subscription?, subscribed?)
        };
        let previous = Self::read(&subscription, &subscribed)?;
        Some(GpuEnergy {
            previous,
            previous_at: Instant::now(),
            watts: None,
            subscription,
            subscribed,
        })
    }

    /// Every subscribed channel's counter as it stands now.
    fn read(subscription: &Owned, subscribed: &Owned) -> Option<Owned> {
        // SAFETY: both objects are alive, and the sample is a new one.
        unsafe {
            Owned::new(IOReportCreateSamples(
                subscription.0,
                subscribed.0.cast_mut(),
                std::ptr::null_mut(),
            ))
        }
    }

    /// The nanojoules `GPU Energy` counted in `delta`.
    fn gpu_energy(delta: &Owned) -> Option<i64> {
        let wanted = Owned::string(c"GPU Energy")?;
        let channels = delta.get(c"IOReportChannels")?;
        // SAFETY: the array and what it holds live as long as `delta`,
        // and every object is checked before it is used as its type.
        unsafe {
            if CFGetTypeID(channels) != CFArrayGetTypeID() {
                return None;
            }
            (0..CFArrayGetCount(channels))
                .map(|i| CFArrayGetValueAtIndex(channels, i))
                .filter(|channel| !channel.is_null())
                .find(|channel| {
                    let name = IOReportChannelGetChannelName(*channel);
                    !name.is_null()
                        && CFGetTypeID(name) == CFStringGetTypeID()
                        && CFStringCompare(name, wanted.0, 0) == 0
                })
                .map(|channel| IOReportSimpleGetIntegerValue(channel, std::ptr::null_mut()))
        }
    }

    /// The draw as of now: the average over the last window. A new window
    /// closes every [`ENERGY_EVERY`]; the first one is as short as the
    /// time between two samples, so a reading is there early.
    fn watts(&mut self) -> Option<f64> {
        let open_for = self.previous_at.elapsed();
        if open_for >= ENERGY_EVERY || (self.watts.is_none() && open_for >= FIRST_WINDOW) {
            self.watts = self.sample();
        }
        self.watts
    }

    /// Watts over the window since the previous sample, which this ends.
    fn sample(&mut self) -> Option<f64> {
        let current = Self::read(&self.subscription, &self.subscribed)?;
        let now = Instant::now();
        // SAFETY: both samples are alive, and the delta is a new object.
        let delta = unsafe {
            Owned::new(IOReportCreateSamplesDelta(
                self.previous.0,
                current.0,
                std::ptr::null_mut(),
            ))
        };
        let elapsed = now.duration_since(self.previous_at).as_secs_f64();
        self.previous = current;
        self.previous_at = now;
        // A channel that cannot be read answers with a negative number,
        // which the conversion refuses.
        power::watts_from_energy_delta(Self::gpu_energy(&delta?)?, elapsed)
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
        let key = Owned::string(c"PerformanceStatistics")?;
        // Only the one property is copied out: the entry's others are
        // large, and this runs every sample.
        // SAFETY: the service and the key are alive, and the property is
        // a copy that belongs to the caller.
        let statistics = unsafe {
            Owned::new(IORegistryEntryCreateCFProperty(
                self.service,
                key.0,
                std::ptr::null(),
                0,
            ))
        }?;
        let busy = statistics.get(c"Device Utilization %")?;
        let mut value: i64 = 0;
        // SAFETY: `busy` lives as long as `statistics` and is a number,
        // and kCFNumberSInt64Type = 4 fills an i64 from any number type.
        let read = unsafe {
            CFGetTypeID(busy) == CFNumberGetTypeID()
                && CFNumberGetValue(busy, 4, (&raw mut value).cast())
        };
        // Zero is a legitimate idle reading; reject only negative junk
        // and cap the top (a 2^63 sentinel would clamp to 100 otherwise).
        (read && value >= 0).then(|| value.min(100) as f64)
    }
}

// ── Thermal pressure ─────────────────────────────────────────────────
/// The level macOS publishes under `kOSThermalNotificationPressureLevelName`
/// (`libkern/OSThermalNotification.h`), as the levels of
/// [`AppleSilicon::thermal_pressure`]. Pure, because no test can heat a
/// Mac.
fn thermal_level(published: u64) -> Option<u8> {
    match published {
        // Nominal.
        0 => Some(0),
        // Moderate.
        1 => Some(2),
        // Heavy, then trapping and sleeping, which protect the machine.
        2..=4 => Some(3),
        // A level the header does not name is not guessed at.
        _ => None,
    }
}

/// A registration for the published level, which any process may read.
#[derive(Debug)]
struct ThermalPressure {
    token: std::os::raw::c_int,
}

impl ThermalPressure {
    fn new() -> Option<Self> {
        let mut token = 0;
        // SAFETY: the name ends in a zero, and the call stores one token.
        let status = unsafe {
            notify_register_check(
                c"com.apple.system.thermalpressurelevel".as_ptr(),
                &mut token,
            )
        };
        (status == NOTIFY_STATUS_OK).then_some(Self { token })
    }

    fn level(&self) -> Option<u8> {
        let mut state = 0;
        // SAFETY: the token is registered until drop, and the call
        // stores one 64-bit value.
        let status = unsafe { notify_get_state(self.token, &mut state) };
        if status != NOTIFY_STATUS_OK {
            return None;
        }
        thermal_level(state)
    }
}

impl Drop for ThermalPressure {
    fn drop(&mut self) {
        // SAFETY: the token is ours, and nothing uses it afterwards.
        unsafe { notify_cancel(self.token) };
    }
}

// ── Combined power collector ─────────────────────────────────────────
#[derive(Debug)]
pub struct MacOsPower {
    smc: Option<SmcSensors>,
    gpu: Option<GpuEnergy>,
    gpu_util: Option<GpuUtil>,
    history: PowerHistory,
    thermal: Option<ThermalPressure>,
}

impl Default for MacOsPower {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsPower {
    pub fn new() -> Self {
        Self {
            smc: SmcSensors::new(),
            gpu: GpuEnergy::new(),
            gpu_util: GpuUtil::new(),
            history: PowerHistory::new(),
            thermal: ThermalPressure::new(),
        }
    }

    /// Whether somebody reads the samples: the temperatures are read less
    /// often while nobody does.
    pub fn watched(&mut self, watched: bool) {
        if let Some(smc) = &mut self.smc {
            smc.group_temps.set_every(if watched {
                GROUPS_EVERY
            } else {
                IDLE_GROUPS_EVERY
            });
        }
    }

    /// Read all power-related sensors. Fills Sensors fields in-place,
    /// plus the Apple Silicon power metrics (current/average/peak and
    /// the history window). Never fails the whole sample — missing
    /// sources stay unavailable.
    pub fn sample(&mut self, sensors: &mut Sensors, silicon: &mut AppleSilicon, timestamp_ms: u64) {
        // SMC sensors (temps, fans, system power)
        if let Some(ref mut smc) = self.smc {
            smc.read(sensors);
        }

        // GPU energy (delta-based, first sample is unavailable)
        if let Some(ref mut gpu) = self.gpu
            && let Some(watts) = gpu.watts()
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

        // Thermal pressure, as macOS publishes it (decision 0100).
        if let Some(level) = self.thermal.as_ref().and_then(ThermalPressure::level) {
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

    /// The watts stand between two windows, so a sampler that asks every
    /// second pays for the counters every fifth time.
    #[test]
    fn gpu_watts_stand_until_the_next_window() {
        let Some(mut gpu) = GpuEnergy::new() else {
            return;
        };
        assert_eq!(gpu.watts(), None, "the first window is still open");
        std::thread::sleep(FIRST_WINDOW);
        let Some(first) = gpu.watts() else {
            return;
        };
        let closed = gpu.previous_at;
        assert_eq!(gpu.watts(), Some(first));
        assert_eq!(gpu.previous_at, closed);
        gpu.previous_at = closed - ENERGY_EVERY;
        gpu.watts();
        assert!(gpu.previous_at > closed);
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
        let Some(mut smc) = SmcSensors::new() else {
            return;
        };
        let mut first = Sensors::default();
        smc.read(&mut first);
        repeat(|| {
            let mut again = Sensors::default();
            smc.read(&mut again);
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
    fn published_thermal_levels_become_ours() {
        let ours: Vec<_> = (0..6).map(thermal_level).collect();
        let expected = [Some(0), Some(2), Some(3), Some(3), Some(3), None];
        assert_eq!(ours, expected);
        assert_eq!(thermal_level(u64::MAX), None);
    }

    #[test]
    fn thermal_pressure_survives_repeated_reads() {
        let thermal = ThermalPressure::new().expect("a registration");
        repeat(|| assert!(thermal.level().is_some_and(|level| level <= 3)));
    }

    /// Regression: a Mac with two fans showed only the first.
    #[test]
    fn every_fan_the_mac_counts_is_read() {
        assert_eq!(fan_count(Some(2.0)), 2);
        assert_eq!(fan_count(Some(0.0)), 0);
        assert_eq!(fan_count(None), 1);
        // One digit names a fan, so no count goes past ten.
        assert_eq!(fan_count(Some(200.0)), 10);
        assert_eq!(fan_count(Some(f64::NAN)), 0);
    }
}
