//! Process table: parent links, start times and real memory footprint.
//! macOS reads libproc through libc; Linux (and WSL) reads /proc.

use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    /// Memory in bytes. macOS: physical footprint, what Activity Monitor calls "Memory", compressed
    /// pages included. Linux: resident size, replaced for session trees by `with_precise`.
    pub footprint: u64,
    /// Process start in seconds since the epoch. With the pid it identifies one process, so a
    /// reused pid is never mistaken for the original.
    pub start: i64,
    /// Short command name, for telling the user what else would be stopped.
    pub name: String,
}

pub type Table = HashMap<i32, Proc>;

pub fn children_map(table: &Table) -> HashMap<i32, Vec<i32>> {
    let mut map: HashMap<i32, Vec<i32>> = HashMap::new();
    for p in table.values() {
        map.entry(p.ppid).or_default().push(p.pid);
    }
    map
}

/// All descendants of `root` (not including it), breadth first.
pub fn descendants(table: &Table, root: i32) -> Vec<i32> {
    let kids = children_map(table);
    let mut found = Vec::new();
    let mut queue: VecDeque<i32> = kids.get(&root).cloned().unwrap_or_default().into();
    while let Some(pid) = queue.pop_front() {
        found.push(pid);
        if let Some(more) = kids.get(&pid) {
            queue.extend(more.iter().copied());
        }
    }
    found
}

pub fn tree_footprint(table: &Table, root: i32) -> u64 {
    std::iter::once(root)
        .chain(descendants(table, root))
        .filter_map(|p| table.get(&p))
        .map(|p| p.footprint)
        .sum()
}

pub fn ancestors(table: &Table, mut pid: i32) -> HashSet<i32> {
    let mut seen = HashSet::new();
    while pid > 1 && seen.insert(pid) {
        match table.get(&pid) {
            Some(p) => pid = p.ppid,
            None => break,
        }
    }
    seen
}

/// Start time of a live process, or None if it is gone.
#[cfg(target_os = "macos")]
pub fn start_of(pid: i32) -> Option<i64> {
    bsd_info(pid).map(|b| b.pbi_start_tvsec as i64)
}

#[cfg(not(target_os = "macos"))]
pub fn start_of(pid: i32) -> Option<i64> {
    Some(epoch_start(read_stat(pid)?.start_ticks, boot_time()?, ticks_per_sec()))
}

/// True while `pid` is still the process that started at `start`.
pub fn same(pid: i32, start: i64) -> bool {
    start_of(pid) == Some(start)
}

#[cfg(target_os = "macos")]
fn bsd_info(pid: i32) -> Option<libc::proc_bsdinfo> {
    // SAFETY: proc_bsdinfo is plain data and the size passed matches the buffer.
    unsafe {
        let mut bsd: libc::proc_bsdinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let ok = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut bsd as *mut libc::proc_bsdinfo).cast(), size) == size;
        // A zombie still has an entry; it must not count as running.
        (ok && bsd.pbi_status != libc::SZOMB).then_some(bsd)
    }
}

#[cfg(target_os = "macos")]
fn c_name(raw: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = raw.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).to_string()
}

#[cfg(test)]
pub fn alive(pid: i32) -> bool {
    // SAFETY: kill with signal 0 only checks for existence/permission.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn signal(pid: i32, sig: i32) {
    // SAFETY: plain syscall; a vanished pid just returns ESRCH, which is fine.
    unsafe {
        libc::kill(pid, sig);
    }
}

#[cfg(target_os = "macos")]
pub fn snapshot() -> Table {
    use std::mem::{size_of, zeroed};
    let mut table = Table::new();
    // SAFETY: buffers are sized from the kernel's own count plus headroom; structs are POD.
    unsafe {
        let n = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if n <= 0 {
            return table;
        }
        let mut pids = vec![0i32; n as usize + 256];
        let bytes = (pids.len() * size_of::<i32>()) as i32;
        let got = libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes).max(0) as usize;
        for &pid in pids.iter().take(got.min(pids.len())) {
            if pid <= 0 {
                continue;
            }
            let Some(bsd) = bsd_info(pid) else { continue };
            let mut ru: libc::rusage_info_v2 = zeroed();
            let footprint = if libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, (&mut ru as *mut libc::rusage_info_v2).cast()) == 0 {
                ru.ri_phys_footprint
            } else {
                0
            };
            let name = Some(c_name(&bsd.pbi_name)).filter(|n| !n.is_empty()).unwrap_or_else(|| c_name(&bsd.pbi_comm));
            table.insert(pid, Proc { pid, ppid: bsd.pbi_ppid as i32, footprint, start: bsd.pbi_start_tvsec as i64, name });
        }
    }
    table
}

#[cfg(not(target_os = "macos"))]
pub fn snapshot() -> Table {
    let (Some(boot), Ok(dir)) = (boot_time(), std::fs::read_dir("/proc")) else { return Table::new() };
    let (hz, page) = (ticks_per_sec(), page_size());
    dir.flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter_map(|pid| {
            let stat = read_stat(pid)?;
            let footprint = stat.rss_pages.saturating_mul(page);
            Some((pid, Proc { pid, ppid: stat.ppid, footprint, start: epoch_start(stat.start_ticks, boot, hz), name: stat.name }))
        })
        .collect()
}

/// The table with the precise memory of every process in the trees under `roots` (the live
/// sessions) filled in. Nothing to do on macOS: the footprint `snapshot()` reads is already precise.
#[cfg(target_os = "macos")]
pub fn with_precise(table: Table, _roots: impl IntoIterator<Item = i32>) -> Table {
    table
}

/// Linux: the precise figure walks a process's page tables under its memory lock, so it is read
/// only for the few processes whose memory focal shows, never for the whole machine.
#[cfg(not(target_os = "macos"))]
pub fn with_precise(table: Table, roots: impl IntoIterator<Item = i32>) -> Table {
    let wanted: HashSet<i32> = roots.into_iter().flat_map(|root| std::iter::once(root).chain(descendants(&table, root))).collect();
    table.into_iter().map(|(pid, p)| if wanted.contains(&pid) { (pid, Proc { footprint: precise_of(&p), ..p }) } else { (pid, p) }).collect()
}

/// System free-memory % and swap used (MB), for the header.
#[cfg(target_os = "macos")]
pub fn system_memory() -> (Option<u8>, Option<u64>) {
    use std::mem::{size_of, zeroed};
    // SAFETY: sysctlbyname with correctly sized out-buffers.
    unsafe {
        let mut swap: libc::xsw_usage = zeroed();
        let mut len = size_of::<libc::xsw_usage>();
        let swap_mb = (libc::sysctlbyname(c"vm.swapusage".as_ptr(), (&mut swap as *mut libc::xsw_usage).cast(), &mut len, std::ptr::null_mut(), 0) == 0)
            .then_some(swap.xsu_used / (1024 * 1024));
        let mut level: u32 = 0;
        let mut len = size_of::<u32>();
        let free = (libc::sysctlbyname(c"kern.memorystatus_level".as_ptr(), (&mut level as *mut u32).cast(), &mut len, std::ptr::null_mut(), 0) == 0)
            .then_some(level.min(100) as u8);
        (free, swap_mb)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn system_memory() -> (Option<u8>, Option<u64>) {
    std::fs::read_to_string("/proc/meminfo").map_or((None, None), |text| parse_memory(&text))
}

// --- Linux: /proc ------------------------------------------------------------------------------

/// The fields focal needs from `/proc/<pid>/stat`.
#[cfg(not(target_os = "macos"))]
struct Stat {
    /// The kernel's command name, the same string as `/proc/<pid>/comm` (at most 15 bytes).
    name: String,
    state: char,
    ppid: i32,
    /// Start, in clock ticks since boot (field 22).
    start_ticks: u64,
    /// Resident pages (field 24).
    rss_pages: u64,
}

/// `pid (comm) state ppid ...`. The command name is free text and may itself contain spaces and
/// parentheses, so it is everything between the first `(` and the LAST `)`; the fields after it
/// are numeric and can hold neither.
#[cfg(not(target_os = "macos"))]
fn parse_stat(stat: &str) -> Option<Stat> {
    let (head, tail) = stat.rsplit_once(')')?;
    let name = head.split_once('(')?.1.to_string();
    let mut fields = tail.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse().ok()?; // field 4
    let start_ticks = fields.nth(17)?.parse().ok()?; // field 22
    let rss_pages = fields.nth(1)?.parse().ok()?; // field 24
    Some(Stat { name, state, ppid, start_ticks, rss_pages })
}

/// A live process's stat line. A zombie (Z) or dead (X) entry is already gone: it must not count
/// as running, exactly as on macOS.
#[cfg(not(target_os = "macos"))]
fn read_stat(pid: i32) -> Option<Stat> {
    // Lossy on purpose: a command name that is not valid UTF-8 must not hide the process (and with
    // it a whole subtree that park or close would then leave running).
    let raw = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    parse_stat(&String::from_utf8_lossy(&raw)).filter(|s| !matches!(s.state, 'Z' | 'X'))
}

/// Start in epoch seconds, the way `ps -o lstart` (and so Claude Code's `procStart`) computes it.
#[cfg(not(target_os = "macos"))]
fn epoch_start(start_ticks: u64, boot: i64, hz: u64) -> i64 {
    boot.saturating_add((start_ticks / hz) as i64)
}

/// When the machine booted, in epoch seconds (`btime` in /proc/stat). Read once per run: the
/// kernel recomputes it when the clock is stepped, and `snapshot()` and `start_of()` must give the
/// same process the same start for as long as focal runs, or identity checks would misfire.
#[cfg(not(target_os = "macos"))]
fn boot_time() -> Option<i64> {
    static BOOT: std::sync::OnceLock<Option<i64>> = std::sync::OnceLock::new();
    *BOOT.get_or_init(|| std::fs::read_to_string("/proc/stat").ok()?.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok()))
}

#[cfg(not(target_os = "macos"))]
fn sysconf_or(name: libc::c_int, fallback: u64) -> u64 {
    // SAFETY: sysconf only reads a system constant.
    u64::try_from(unsafe { libc::sysconf(name) }).ok().filter(|v| *v > 0).unwrap_or(fallback)
}

#[cfg(not(target_os = "macos"))]
fn ticks_per_sec() -> u64 {
    sysconf_or(libc::_SC_CLK_TCK, 100)
}

#[cfg(not(target_os = "macos"))]
fn page_size() -> u64 {
    sysconf_or(libc::_SC_PAGESIZE, 4096)
}

/// Precise memory of one process in bytes: proportional set size plus its swapped-out share
/// (`Pss` + `SwapPss` in smaps_rollup). Proportional size splits every shared page between the
/// processes sharing it, so adding up a session's tree counts the runtime they all map once, as
/// macOS's footprint does; the swapped-out share is what macOS counts as compressed pages, and
/// parking frees it too. The kernel only lets a user read it for their own processes (which is
/// every session focal can stop). Where it cannot be read, or the pid has since passed to
/// another process, the figure already in the table stands.
#[cfg(not(target_os = "macos"))]
fn precise_of(p: &Proc) -> u64 {
    if !same(p.pid, p.start) {
        return p.footprint;
    }
    std::fs::read_to_string(format!("/proc/{}/smaps_rollup", p.pid)).ok().and_then(|text| precise_kb(&text)).map_or(p.footprint, |kb| kb.saturating_mul(1024))
}

/// `Pss` + `SwapPss` in kB. `SwapPss` is missing before Linux 4.3 and then counts as none.
#[cfg(not(target_os = "macos"))]
fn precise_kb(rollup: &str) -> Option<u64> {
    Some(field_kb(rollup, "Pss:")?.saturating_add(field_kb(rollup, "SwapPss:").unwrap_or(0)))
}

/// The number on a `Key:   1234 kB` line (meminfo and smaps_rollup share the format).
#[cfg(not(target_os = "macos"))]
fn field_kb(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(key))?.split_whitespace().next()?.parse().ok()
}

/// Free-memory % (`MemAvailable`: what can be handed out without swapping) and swap used in MB.
#[cfg(not(target_os = "macos"))]
fn parse_memory(meminfo: &str) -> (Option<u8>, Option<u64>) {
    let kb = |key| field_kb(meminfo, key);
    let free = kb("MemTotal:").filter(|total| *total > 0).zip(kb("MemAvailable:")).map(|(total, avail)| (avail.saturating_mul(100) / total).min(100) as u8);
    let swap = kb("SwapTotal:").zip(kb("SwapFree:")).map(|(total, left)| total.saturating_sub(left) / 1024);
    (free, swap)
}

#[cfg(test)]
pub fn proc(pid: i32, ppid: i32, mb: u64) -> Proc {
    Proc { pid, ppid, footprint: mb * 1024 * 1024, start: 0, name: String::new() }
}

/// A table entry for a real, live process (its true start time), for tests that stop processes.
#[cfg(test)]
pub fn real(pid: i32, ppid: i32) -> Proc {
    Proc { pid, ppid, footprint: 0, start: start_of(pid).unwrap_or(-1), name: "test".into() }
}

#[cfg(test)]
#[path = "procs_tests.rs"]
mod tests;
