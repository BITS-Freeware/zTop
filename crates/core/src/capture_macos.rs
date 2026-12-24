// SPDX-License-Identifier: MIT OR Apache-2.0
//! macOS inputs for `ztop capture`: everything the macOS collector reads,
//! recorded as text before any interpretation (decision 0009).
//!
//! Every recorded field is an allowlisted, non-identifying value. Process
//! names and paths are captured and scrubbed out of committed fixtures by
//! `scripts/scrub-fixture.py` (decision 0007).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::fixture::CapturedInput;

/// Read every known macOS input of this host.
pub(crate) fn collect_inputs() -> Vec<CapturedInput> {
    let mut inputs = Vec::new();
    inputs.extend(sysctl_inputs());
    inputs.extend(mach_inputs());
    inputs.push(process_entry());
    inputs.sort_by(|a, b| a.name.cmp(&b.name));
    inputs.dedup_by(|a, b| a.name == b.name);
    inputs
}

/// The sysctls zTop reads, none of which identify the machine beyond its
/// hardware class (model identifiers are not serial numbers).
const SYSCTL_KEYS: &[(&str, Kind)] = &[
    ("kern.ostype", Kind::Text),
    ("kern.osrelease", Kind::Text),
    ("kern.osproductversion", Kind::Text),
    ("kern.version", Kind::Text),
    ("hw.machine", Kind::Text),
    ("hw.model", Kind::Text),
    ("hw.ncpu", Kind::Number),
    ("hw.memsize", Kind::Number),
    ("hw.byteorder", Kind::Number),
    ("hw.pagesize", Kind::Number),
    ("hw.cputype", Kind::Number),
    ("hw.cpusubtype", Kind::Number),
    ("hw.optional.arm64", Kind::Number),
];

/// How to interpret a sysctl value.
#[derive(Debug, Clone, Copy)]
enum Kind {
    /// NUL-terminated string.
    Text,
    /// Unsigned integer of 4 or 8 bytes (native little-endian).
    Number,
}

/// One entry per sysctl: `sysctl-hw_ncpu` -> `12`.
fn sysctl_inputs() -> Vec<CapturedInput> {
    let mut inputs = Vec::new();
    for (key, kind) in SYSCTL_KEYS {
        let name = format!("sysctl-{}", key.replace('.', "_"));
        let input = match kind {
            Kind::Text => sysctl_text(key).map(|t| CapturedInput::text(&name, t)),
            Kind::Number => sysctl_u64(key).map(|v| CapturedInput::text(&name, v.to_string())),
        };
        // A key the host does not have is simply not an input of this host.
        if let Some(input) = input {
            inputs.push(input);
        }
    }
    inputs
}

/// One `hostinfo` entry with the Mach values the collector parses: CPU tick
/// counters, load average, virtual-memory counters, swap and boot time.
fn mach_inputs() -> Vec<CapturedInput> {
    match hostinfo_text() {
        Some(text) => vec![CapturedInput::text("hostinfo", text)],
        None => Vec::new(),
    }
}

/// The `hostinfo` text the capture records and the live collector parses:
/// tick counters, load average, vm counters, swap and boot time (decision
/// 0010). `None` when the host offered none of the sources.
pub(crate) fn hostinfo_text() -> Option<String> {
    let mut text = String::new();
    // CPU tick counters (raw counts since boot; the collector derives busy
    // percentages between samples).
    if let Some(ticks) = processor_ticks() {
        for (i, t) in ticks.iter().enumerate() {
            text.push_str(&format!(
                "ticks {i} {} {} {} {}\n",
                t.user, t.system, t.idle, t.nice
            ));
        }
    }
    // Load average in kernel units (LOAD_SCALE = 1000), from the same
    // `vm.loadavg` sysctl the collector reads.
    if let Some(raw) = sysctl_raw("vm.loadavg")
        && raw.len() >= 12
    {
        let v = |i: usize| i32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap()) as i64;
        text.push_str(&format!("loadavg {} {} {}\n", v(0), v(1), v(2)));
    }
    // Virtual-memory counters (bytes).
    if let Some(vm) = vm_statistics() {
        text.push_str(&format!(
            "vm free {} active {} inactive {} wired {} compressed {}\n",
            vm.free, vm.active, vm.inactive, vm.wired, vm.compressed
        ));
    }
    // Swap from the `vm.swapusage` sysctl: an `xsw_usage` struct of three
    // u64 counters (total, avail, used) in bytes.
    if let Some(raw) = sysctl_raw("vm.swapusage")
        && raw.len() >= 24
    {
        let u = |i: usize| u64::from_le_bytes(raw[i * 8..i * 8 + 8].try_into().unwrap());
        text.push_str(&format!(
            "swap total {} avail {} used {}\n",
            u(0),
            u(1),
            u(2)
        ));
    }
    // Boot time from kern.boottime (a struct timeval recorded as raw bytes).
    if let Some((sec, usec)) = boottime() {
        text.push_str(&format!("boottime {sec} {usec}\n"));
    }
    if text.is_empty() { None } else { Some(text) }
}

/// Tick counters of one CPU, in Mach `cpu_usage_info` order.
#[derive(Debug, Clone, Copy)]
struct CpuTicks {
    user: u64,
    system: u64,
    idle: u64,
    nice: u64,
}

/// Read the per-CPU tick counters via `host_processor_info`.
fn processor_ticks() -> Option<Vec<CpuTicks>> {
    // `host_processor_info` flavor for `processor_cpu_load_info` (per-CPU
    // tick counters since boot, in CPU_USAGE_MAX = 4 counters per CPU).
    const PROCESSOR_CPU_LOAD_INFO: u32 = 2;
    unsafe {
        let mut count = 0u32;
        let mut cpu_count = 0u32;
        let mut ptr: *mut i32 = std::ptr::null_mut();
        if host_processor_info(
            mach_host_self(),
            PROCESSOR_CPU_LOAD_INFO,
            &mut cpu_count,
            &mut ptr,
            &mut count,
        ) != 0
        {
            return None;
        }
        let mut out = Vec::with_capacity(cpu_count as usize);
        // Four i32 counters per CPU: user, system, idle, nice.
        for cpu in 0..cpu_count as usize {
            let base = ptr.add(cpu * 4);
            out.push(CpuTicks {
                // The kernel's counters are `natural_t`, so the top bit
                // is part of the count, not a sign.
                user: u64::from((*base).cast_unsigned()),
                system: u64::from((*base.add(1)).cast_unsigned()),
                idle: u64::from((*base.add(2)).cast_unsigned()),
                nice: u64::from((*base.add(3)).cast_unsigned()),
            });
        }
        // The buffer is allocated by the caller of `host_processor_info`
        // with `vm_deallocate` semantics.
        mach_vm_deallocate(mach_task_self(), ptr as usize, (count as usize) * 4);
        Some(out)
    }
}

/// Selected virtual-memory counters in bytes.
struct VmStats {
    free: u64,
    active: u64,
    inactive: u64,
    wired: u64,
    compressed: u64,
}

/// Read the virtual-memory counters via `host_statistics64`.
fn vm_statistics() -> Option<VmStats> {
    // `host_statistics64` flavor for `vm_statistics64_data_t`.
    const HOST_VM_INFO64: u32 = 4;
    unsafe {
        let mut stats = VmStats64::zeroed();
        let mut count = HOST_VM_INFO64_COUNT;
        // SAFETY: `count` is the size of `stats` in 32-bit words, and the
        // kernel writes at most that many.
        if host_statistics64(
            mach_host_self(),
            HOST_VM_INFO64,
            &mut stats as *mut _ as *mut i32,
            &mut count,
        ) != 0
        {
            return None;
        }
        let page = sysctl_u64("hw.pagesize").unwrap_or(4096);
        Some(VmStats {
            free: u64::from(stats.free_count) * page,
            active: u64::from(stats.active_count) * page,
            inactive: u64::from(stats.inactive_count) * page,
            wired: u64::from(stats.wire_count) * page,
            compressed: u64::from(stats.compressor_page_count) * page,
        })
    }
}

/// Boot time from the `kern.boottime` sysctl (a `struct timeval`).
fn boottime() -> Option<(i64, i64)> {
    let raw = sysctl_raw("kern.boottime")?;
    if raw.len() < 16 {
        return None;
    }
    let sec = i64::from_le_bytes(raw[..8].try_into().ok()?);
    let usec = i64::from_le_bytes(raw[8..16].try_into().ok()?);
    Some((sec, usec))
}

/// One `processes` entry: the libproc snapshot the collector parses.
///
/// Lines are `pid ppid status uid utime stime rss threads name` with an
/// integer status byte and the name last in quotes. `utime` and `stime`
/// are cumulative CPU nanoseconds (mach absolute ticks converted with
/// `mach_timebase_info`), `rss` resident bytes and `threads` the thread
/// count, from `PROC_PIDTASKALLINFO`; the kernel denies that call for other
/// users' processes, and then those four fields are `-` (decision 0009:
/// unavailable, never faked). The committed fixture scrubs `name` and the
/// quoted path (decision 0007); the live collector reads the real values.
fn process_entry() -> CapturedInput {
    CapturedInput::text("processes", processes_text(&mut PathCache::default()))
}

/// The `processes` text the capture records and the live collector parses
/// (decision 0010). One line per process: pid, ppid, status, uid, user and
/// system CPU in nanoseconds, RSS in bytes, thread count, quoted name and
/// — when readable — the quoted executable path.
pub(crate) fn processes_text(paths: &mut PathCache) -> String {
    let pids = list_pids();
    let tb = task_timebase();
    let mut text = String::new();
    paths.start_scan(Instant::now());
    for pid in pids {
        // One call answers for the caller's own processes. The kernel
        // denies it for the others, which are asked for what it allows.
        let (bsd, task) = match all_info(pid) {
            Some((bsd, task)) => (bsd, Some(task)),
            None => match bsd_info(pid) {
                Some(bsd) => (bsd, None),
                None => continue,
            },
        };
        // Names can contain spaces; keep them in a quoted tail field.
        let name = bsd.comm.replace(['\\', '"'], " ");
        let (utime, stime, rss, threads) = match task {
            Some(task) => (
                ticks_to_ns(task.total_user, tb).to_string(),
                ticks_to_ns(task.total_system, tb).to_string(),
                task.resident_size.to_string(),
                task.threadnum.to_string(),
            ),
            None => (
                UNAVAILABLE.to_string(),
                UNAVAILABLE.to_string(),
                UNAVAILABLE.to_string(),
                UNAVAILABLE.to_string(),
            ),
        };
        // The executable path is the closest an unprivileged reader gets
        // to a full command line (argv itself needs entitlements). It
        // joins the line as a second quoted field; when unreadable the
        // field is left out and the command stays unavailable.
        match paths.path(pid, &bsd.comm) {
            Some(path) => {
                let path = path.replace(['\\', '"'], " ");
                text.push_str(&format!(
                    "{} {} {} {} {} {} {} {} \"{}\" \"{}\"\n",
                    pid, bsd.ppid, bsd.status, bsd.uid, utime, stime, rss, threads, name, path
                ));
            }
            None => text.push_str(&format!(
                "{} {} {} {} {} {} {} {} \"{}\"\n",
                pid, bsd.ppid, bsd.status, bsd.uid, utime, stime, rss, threads, name
            )),
        }
    }
    text
}

/// The executable path of each process, asked of the kernel once and
/// again every [`PATHS_EVERY`]: asking is the dearest part of a process
/// scan, and the answer hardly ever changes (decision 0097).
#[derive(Debug, Default)]
pub(crate) struct PathCache {
    asked: Option<Instant>,
    /// Per pid, the process's short name when it was asked and the
    /// answer. The name changes when a process runs another program, and
    /// almost always when another process gets the pid.
    paths: HashMap<u32, (String, Option<String>)>,
}

/// How long a path may be wrong when a new process has both the pid and
/// the name of one that ended.
const PATHS_EVERY: Duration = Duration::from_secs(30);

impl PathCache {
    /// Forget the answers when they are old, and with them the processes
    /// that have ended.
    fn start_scan(&mut self, now: Instant) {
        let fresh = |asked: Instant| now.saturating_duration_since(asked) < PATHS_EVERY;
        if !self.asked.is_some_and(fresh) {
            self.asked = Some(now);
            self.paths.clear();
        }
    }

    fn path(&mut self, pid: u32, comm: &str) -> Option<&str> {
        let known = self.paths.get(&pid).is_some_and(|(name, _)| name == comm);
        if !known {
            self.paths.insert(pid, (comm.to_string(), pid_path(pid)));
        }
        self.paths.get(&pid)?.1.as_deref()
    }
}

/// The executable path for one pid via libproc's `proc_pidpath`; the
/// closest an unprivileged reader gets to a full command line (argv
/// itself needs entitlements). `None` when unreadable or empty.
fn pid_path(pid: u32) -> Option<String> {
    const PROC_PIDPATHINFO_MAXSIZE: u32 = 4096;
    let mut buffer = [0u8; PROC_PIDPATHINFO_MAXSIZE as usize];
    let written = unsafe {
        proc_pidpath(
            pid as i32,
            buffer.as_mut_ptr().cast(),
            PROC_PIDPATHINFO_MAXSIZE,
        )
    };
    if written <= 0 {
        return None;
    }
    let path = core::str::from_utf8(&buffer[..written as usize]).ok()?;
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

/// Recorded in place of a value the OS would not give us (decision 0009).
const UNAVAILABLE: &str = "-";

/// All pids via `proc_listallpids`.
fn list_pids() -> Vec<u32> {
    unsafe {
        // A NULL buffer and zero size return the count of pids.
        let n = proc_listallpids(std::ptr::null_mut(), 0);
        if n <= 0 {
            return Vec::new();
        }
        // Room for the processes that start between the two calls.
        let slots = (n + 64) as usize;
        let mut pids = vec![0i32; slots];
        let n = proc_listallpids(
            pids.as_mut_ptr().cast(),
            (slots * std::mem::size_of::<i32>()) as i32,
        );
        pids.truncate(n.max(0) as usize);
        // The kernel returns pids in arbitrary (hash) order; sort so the
        // recorded text is deterministic and pid 1 sorts first.
        pids.sort_unstable();
        pids.into_iter().map(|p| p as u32).collect()
    }
}

/// The fields of `proc_bsdshortinfo` zTop records.
struct BsdInfo {
    ppid: u32,
    status: u32,
    uid: u32,
    comm: String,
}

/// `PROC_PIDT_SHORTBSDINFO`: pid, ppid, pgid, status, 16-byte comm, uids,
/// gids and flags.
const PROC_PIDT_SHORTBSDINFO: u32 = 13;

#[repr(C)]
struct ProcBsdShortInfo {
    pid: u32,
    ppid: u32,
    pgid: u32,
    status: u32,
    comm: [u8; 16],
    flags: u32,
    uid: u32,
    gid: u32,
    ruid: u32,
    rgid: u32,
    svuid: u32,
    svgid: u32,
    rfu: u32,
}

/// Read the BSD info of one process.
fn bsd_info(pid: u32) -> Option<BsdInfo> {
    unsafe {
        let mut info = std::mem::zeroed::<ProcBsdShortInfo>();
        let n = proc_pidinfo(
            pid as i32,
            PROC_PIDT_SHORTBSDINFO,
            0,
            &mut info as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<ProcBsdShortInfo>() as i32,
        );
        if n as usize != std::mem::size_of::<ProcBsdShortInfo>() {
            return None;
        }
        Some(BsdInfo {
            ppid: info.ppid,
            status: info.status,
            uid: info.uid,
            comm: comm_text(&info.comm),
        })
    }
}

/// `PROC_PIDTASKALLINFO`: `proc_bsdinfo` and `proc_taskinfo` in one answer.
const PROC_PIDTASKALLINFO: u32 = 2;

/// `struct proc_bsdinfo` (136 bytes), field for field.
#[repr(C)]
struct ProcBsdInfo {
    flags: u32,
    status: u32,
    xstatus: u32,
    pid: u32,
    ppid: u32,
    uid: u32,
    gid: u32,
    ruid: u32,
    rgid: u32,
    svuid: u32,
    svgid: u32,
    rfu: u32,
    comm: [u8; 16],
    name: [u8; 32],
    nfiles: u32,
    pgid: u32,
    pjobc: u32,
    tdev: u32,
    tpgid: u32,
    nice: i32,
    start_sec: u64,
    start_usec: u64,
}
const _: () = assert!(std::mem::size_of::<ProcBsdInfo>() == 136);

/// `struct proc_taskallinfo` (232 bytes).
#[repr(C)]
struct ProcTaskAllInfo {
    bsd: ProcBsdInfo,
    task: ProcTaskInfo,
}
const _: () = assert!(std::mem::size_of::<ProcTaskAllInfo>() == 232);

/// The BSD info and the task info of one process. Unprivileged callers are
/// denied this for other users' processes; the caller then marks the task
/// fields unavailable.
fn all_info(pid: u32) -> Option<(BsdInfo, ProcTaskInfo)> {
    let size = std::mem::size_of::<ProcTaskAllInfo>() as i32;
    // SAFETY: every bit pattern is a valid value of the struct's integer
    // fields, and the kernel writes at most the size it is given.
    let info = unsafe {
        let mut info = std::mem::zeroed::<ProcTaskAllInfo>();
        let buffer = (&raw mut info).cast();
        if proc_pidinfo(pid as i32, PROC_PIDTASKALLINFO, 0, buffer, size) != size {
            return None;
        }
        info
    };
    let bsd = BsdInfo {
        ppid: info.bsd.ppid,
        status: info.bsd.status,
        uid: info.bsd.uid,
        comm: comm_text(&info.bsd.comm),
    };
    Some((bsd, info.task))
}

/// A `comm` field up to its first zero.
fn comm_text(comm: &[u8; 16]) -> String {
    let end = comm.iter().position(|&b| b == 0).unwrap_or(comm.len());
    String::from_utf8_lossy(&comm[..end]).into_owned()
}

/// `struct proc_taskinfo` (96 bytes): byte and microsecond counts are u64,
/// the counters i32, ending at `priority`. Matches the SDK layout; the size
/// assert keeps it pinned to what the kernel actually returns.
#[repr(C)]
struct ProcTaskInfo {
    virtual_size: u64,
    resident_size: u64,
    total_user: u64,
    total_system: u64,
    threads_user: u64,
    threads_system: u64,
    policy: i32,
    faults: i32,
    pageins: i32,
    cow_faults: i32,
    messages_sent: i32,
    messages_received: i32,
    syscalls_mach: i32,
    syscalls_unix: i32,
    csw: i32,
    threadnum: i32,
    numrunning: i32,
    priority: i32,
}
const _: () = assert!(std::mem::size_of::<ProcTaskInfo>() == 96);

/// `struct mach_timebase_info`: nanoseconds per absolute-time tick is
/// `numer / denom` (this host: 125/3, i.e. 24 MHz ticks). Boot-stable.
#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

/// The mach timebase used to convert absolute ticks to nanoseconds.
fn task_timebase() -> (u32, u32) {
    unsafe {
        let mut tb = std::mem::zeroed::<MachTimebaseInfo>();
        if mach_timebase_info(&mut tb) == 0 && tb.denom != 0 {
            (tb.numer, tb.denom)
        } else {
            (1, 1)
        }
    }
}

/// Convert mach absolute ticks to nanoseconds. Wide math keeps a large
/// cumulative counter from overflowing before the division.
fn ticks_to_ns(ticks: u64, tb: (u32, u32)) -> u64 {
    (u128::from(ticks) * u128::from(tb.0) / u128::from(tb.1)) as u64
}

unsafe extern "C" {
    fn sysctlbyname(
        name: *const libc::c_char,
        oldp: *mut libc::c_void,
        oldlenp: *mut usize,
        newp: *mut libc::c_void,
        newlen: usize,
    ) -> i32;
    fn host_processor_info(
        host: u32,
        flavor: u32,
        out_processor_count: *mut u32,
        out_info: *mut *mut i32,
        out_info_count: *mut u32,
    ) -> i32;
    fn mach_host_self() -> u32;
    fn mach_task_self() -> u32;
    fn mach_vm_deallocate(target: u32, address: usize, size: usize) -> i32;
    fn host_statistics64(host: u32, flavor: u32, stats: *mut i32, count: *mut u32) -> i32;
    fn proc_listallpids(buffer: *mut libc::c_void, buffersize: i32) -> i32;
    fn proc_pidinfo(
        pid: i32,
        flavor: u32,
        arg: u64,
        buffer: *mut core::ffi::c_void,
        buffersize: i32,
    ) -> i32;
    fn proc_pidpath(pid: i32, buffer: *mut libc::c_void, buffersize: u32) -> i32;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
}

/// `struct vm_statistics64` from `mach/vm_statistics.h`, field for field
/// up to its second revision, in pages.
///
/// The kernel fills as many 32-bit words as the caller's count says it
/// has room for. Newer systems append fields and copy more of them, so a
/// count larger than this struct lets the kernel write past it; the count
/// is therefore derived from the struct and never written by hand.
#[repr(C)]
struct VmStats64 {
    free_count: u32,
    active_count: u32,
    inactive_count: u32,
    wire_count: u32,
    zero_fill_count: u64,
    reactivations: u64,
    pageins: u64,
    pageouts: u64,
    faults: u64,
    cow_faults: u64,
    lookups: u64,
    hits: u64,
    purges: u64,
    purgeable_count: u32,
    speculative_count: u32,
    decompressions: u64,
    compressions: u64,
    swapins: u64,
    swapouts: u64,
    compressor_page_count: u32,
    throttled_count: u32,
    external_page_count: u32,
    internal_page_count: u32,
    total_uncompressed_pages_in_compressor: u64,
    swapped_count: u64,
}

/// How many 32-bit words [`VmStats64`] has room for: the count
/// `host_statistics64` is given.
const HOST_VM_INFO64_COUNT: u32 = (std::mem::size_of::<VmStats64>() / 4) as u32;

// The offsets the SDK header gives. A field out of place reads another
// counter's value without any error.
const _: () = {
    assert!(std::mem::size_of::<VmStats64>() == 160);
    assert!(std::mem::offset_of!(VmStats64, purgeable_count) == 88);
    assert!(std::mem::offset_of!(VmStats64, decompressions) == 96);
    assert!(std::mem::offset_of!(VmStats64, compressor_page_count) == 128);
    assert!(std::mem::offset_of!(VmStats64, external_page_count) == 136);
    assert!(std::mem::offset_of!(VmStats64, swapped_count) == 152);
};

impl VmStats64 {
    fn zeroed() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// Read a sysctl as raw bytes.
fn sysctl_raw(name: &str) -> Option<Vec<u8>> {
    let cname = std::ffi::CString::new(name).ok()?;
    // SAFETY: `sysctlbyname` only reads the NUL-terminated name and writes
    // into buffers we own. The size probe and the read are two calls; the
    // values here are stable kernel constants, so a size change between
    // calls is not a concern in practice, and we re-truncate to the
    // returned length afterwards.
    unsafe {
        let mut len: usize = 0;
        if sysctlbyname(
            cname.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
            || len == 0
        {
            return None;
        }
        let mut buf = vec![0u8; len];
        if sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        buf.truncate(len);
        Some(buf)
    }
}

/// Read a sysctl as text up to the first NUL.
pub(crate) fn sysctl_text(name: &str) -> Option<String> {
    let raw = sysctl_raw(name)?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    Some(String::from_utf8_lossy(&raw[..end]).into_owned())
}

/// Parse a sysctl integer of 4 or 8 bytes (macOS uses native-endian
/// little-endian integers of whatever width the key defines; `hw.ncpu`
/// is 4 bytes, `hw.memsize` 8).
pub(crate) fn sysctl_u64(name: &str) -> Option<u64> {
    let raw = sysctl_raw(name)?;
    match raw.len() {
        4 => Some(u32::from_le_bytes(raw[..4].try_into().ok()?) as u64),
        8 => Some(u64::from_le_bytes(raw[..8].try_into().ok()?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::FixtureData;

    /// The live hostinfo entry records load, vm, swap and boottime.
    #[test]
    fn hostinfo_records_swap_loadavg_vm_and_boottime() {
        let inputs = collect_inputs();
        let host = inputs
            .iter()
            .find(|i| i.name == "hostinfo")
            .expect("hostinfo entry");
        let FixtureData::Text(text) = &host.data else {
            panic!("hostinfo is text");
        };
        assert!(text.contains("loadavg "), "loadavg line: {text}");
        assert!(text.contains("vm free "), "vm line: {text}");
        assert!(text.contains("swap total "), "swap line: {text}");
        // A boot time in the past is universal; a host may legitimately have
        // no swap (CI runners report a zero total), so zero is accepted.
        let _swap: u64 = text
            .lines()
            .find(|l| l.starts_with("swap total "))
            .and_then(|l| l.split_whitespace().nth(2))
            .and_then(|v| v.parse().ok())
            .expect("swap total");
        assert!(text.contains("boottime "), "boottime line: {text}");
    }

    /// The live processes entry is ascending and lists pid 0 (kernel_task).
    #[test]
    fn processes_lists_pid_zero_first() {
        let inputs = collect_inputs();
        let procs = inputs
            .iter()
            .find(|i| i.name == "processes")
            .expect("processes entry");
        let FixtureData::Text(text) = &procs.data else {
            panic!("processes is text");
        };
        let first = text.lines().next().expect("at least one process");
        let pid: u32 = first
            .split_whitespace()
            .next()
            .expect("pid field")
            .parse()
            .expect("pid is a number");
        // Pids are ascending after the sort; pid 0 (kernel_task) comes first.
        assert_eq!(pid, 0, "first listed process is pid 0");
        assert!(text.lines().count() > 10, "many processes: {text}");
        // launchd (pid 1) is always present.
        assert!(
            text.lines().any(|l| l.starts_with("1 ")),
            "pid 1 present: {text}"
        );
        // Name tail field is quoted.
        assert!(first.contains(" \""), "quoted name tail: {first}");
    }

    /// The processes entry has eight numeric-or-`-` fields before the
    /// quoted name; pid 0 (kernel_task) runs as root, so its task fields
    /// are `-`, and at least one same-user process has real values.
    #[test]
    fn processes_record_taskinfo_fields() {
        let inputs = collect_inputs();
        let procs = inputs
            .iter()
            .find(|i| i.name == "processes")
            .expect("processes entry");
        let FixtureData::Text(text) = &procs.data else {
            panic!("processes is text");
        };
        let first = text.lines().next().expect("at least one process");
        let fields: Vec<&str> = first.split(' ').collect();
        assert_eq!(
            fields.len(),
            9,
            "pid ppid status uid utime stime rss threads name: {first}"
        );
        assert_eq!(fields[0], "0", "first line is pid 0");
        for f in &fields[4..8] {
            assert_eq!(*f, "-", "root-owned kernel_task has no taskinfo: {first}");
        }
        // A same-user process (this test binary among them) has values.
        assert!(
            text.lines().any(|l| l
                .split(' ')
                .skip(4)
                .take(4)
                .all(|f| f.bytes().all(|b| b.is_ascii_digit()))),
            "some process carries taskinfo values: {text}"
        );
    }

    /// Both ways to read a process say the same about this one, and the
    /// task half is really this process's.
    #[test]
    fn one_call_answers_for_our_own_process() {
        let pid = std::process::id();
        let (all, task) = all_info(pid).expect("our own process");
        let short = bsd_info(pid).expect("our own process");
        assert_eq!(all.comm, short.comm);
        assert_eq!((all.ppid, all.uid), (short.ppid, short.uid));
        assert_eq!(all.ppid, std::os::unix::process::parent_id());
        assert!(task.threadnum > 0 && task.resident_size > 1024 * 1024);
    }

    #[test]
    fn a_path_is_kept_until_the_name_changes_or_it_is_old() {
        let pid = std::process::id();
        let ours = pid_path(pid).expect("our own path");
        let start = Instant::now();
        let mut paths = PathCache::default();
        paths.start_scan(start);
        assert_eq!(paths.path(pid, "a"), Some(ours.as_str()));

        // Mark the kept answer, to tell it from a new one.
        let mark = |paths: &mut PathCache| {
            paths.paths.get_mut(&pid).expect("kept").1 = Some("kept".into());
        };
        mark(&mut paths);
        paths.start_scan(start + PATHS_EVERY / 2);
        assert_eq!(paths.path(pid, "a"), Some("kept"));
        assert_eq!(paths.path(pid, "b"), Some(ours.as_str()));
        mark(&mut paths);
        paths.start_scan(start + PATHS_EVERY);
        assert_eq!(paths.path(pid, "b"), Some(ours.as_str()));
    }

    /// Regression: the count given to `host_statistics64` was larger than
    /// the struct behind it. macOS 27 fills every word it is offered, so
    /// the first sample overflowed the stack and ended the process. The
    /// words after the struct must come back untouched.
    #[test]
    fn vm_statistics_stay_inside_their_struct() {
        const CANARY: u32 = 0xA5A5_A5A5;
        #[repr(C)]
        struct Guarded {
            stats: VmStats64,
            after: [u32; 64],
        }
        let mut guarded = Guarded {
            stats: VmStats64::zeroed(),
            after: [CANARY; 64],
        };
        let mut count = HOST_VM_INFO64_COUNT;
        assert_eq!(count as usize * 4, std::mem::size_of::<VmStats64>());
        let answer = unsafe {
            host_statistics64(
                mach_host_self(),
                4,
                &mut guarded as *mut Guarded as *mut i32,
                &mut count,
            )
        };
        assert_eq!(answer, 0);
        assert!(count <= HOST_VM_INFO64_COUNT);
        assert!(guarded.after.iter().all(|word| *word == CANARY));
        assert!(guarded.stats.active_count > 0);
    }

    /// Regression: a field out of order in the struct made "compressed"
    /// report the file-backed pages. `vm_stat` prints the kernel's own
    /// name for each counter, so the two must agree, give or take what
    /// changes between the two reads.
    #[test]
    fn compressed_memory_matches_vm_stat() {
        let output = std::process::Command::new("vm_stat")
            .output()
            .expect("vm_stat runs");
        let text = String::from_utf8_lossy(&output.stdout);
        let pages: u64 = text
            .lines()
            .find_map(|line| line.strip_prefix("Pages occupied by compressor:"))
            .and_then(|value| value.trim().trim_end_matches('.').parse().ok())
            .unwrap_or_else(|| panic!("a compressor line: {text}"));
        let expected = pages * sysctl_u64("hw.pagesize").expect("page size");
        let ours = vm_statistics().expect("vm counters").compressed;
        let slack = expected / 4 + 128 * 1024 * 1024;
        assert!(
            ours.abs_diff(expected) <= slack,
            "compressed {ours}, vm_stat {expected}"
        );
    }

    /// Absolute ticks convert to nanoseconds with the host timebase.
    #[test]
    fn ticks_to_ns_uses_timebase() {
        assert_eq!(super::ticks_to_ns(12_000_000, (125, 3)), 500_000_000);
        assert_eq!(super::ticks_to_ns(3, (1, 1)), 3);
        assert_eq!(super::ticks_to_ns(0, (125, 3)), 0);
    }
}
