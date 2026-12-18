//! Tests for the process table. Everything outside `mod linux` runs against the real backend of
//! the platform the tests run on, using only this test process and children it starts itself.

use super::*;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn table() -> Table {
    [proc(1, 0, 0), proc(50, 1, 5), proc(100, 50, 150), proc(101, 100, 45), proc(102, 101, 70), proc(103, 100, 20), proc(200, 1, 300)]
        .into_iter()
        .map(|p| (p.pid, p))
        .collect()
}

fn me() -> i32 {
    std::process::id() as i32
}

/// A child that is killed and reaped when it goes out of scope, so a failing assertion never
/// leaves a `sleep` behind.
struct Kid(Child);

impl std::ops::Deref for Kid {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for Kid {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Kid {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn sleeper() -> Kid {
    Kid(Command::new("sleep").arg("600").stdout(Stdio::null()).spawn().expect("spawn sleep"))
}

fn reap(child: Kid) {
    drop(child);
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn epoch_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

#[test]
fn tree_walks() {
    let t = table();
    let mut d = descendants(&t, 100);
    d.sort();
    assert_eq!(d, vec![101, 102, 103]);
    assert_eq!(tree_footprint(&t, 100), 285 * 1024 * 1024);
    assert_eq!(ancestors(&t, 102), HashSet::from([102, 101, 100, 50]));
    assert!(descendants(&t, 999).is_empty());
}

#[test]
fn alive_checks_self() {
    assert!(alive(me()));
}

#[test]
fn identity_is_pid_plus_start() {
    let start = start_of(me()).expect("own start time");
    assert!(same(me(), start));
    assert!(!same(me(), start + 12345), "same pid, different start = a different process");
    assert_eq!(start_of(9_999_999), None);
}

#[test]
fn snapshot_lists_this_process() {
    let t = snapshot();
    let p = t.get(&me()).expect("the test process is in the snapshot");
    assert_eq!(p.pid, me());
    // SAFETY: getppid cannot fail.
    assert_eq!(p.ppid, unsafe { libc::getppid() });
    assert!(p.name.starts_with("focal"), "name is the command name, got {:?}", p.name);
    assert!(p.footprint > 1024 * 1024, "a running test binary uses more than 1 MB, got {}", p.footprint);
    assert_eq!(Some(p.start), start_of(me()), "snapshot and start_of agree exactly");
    assert!(t.len() > 1 && t.values().all(|p| p.pid > 0));
}

#[test]
fn start_is_epoch_seconds_and_matches_ps() {
    let child = sleeper();
    let pid = child.id() as i32;
    let start = start_of(pid).expect("child start time");
    let now = epoch_now();
    assert!((now - 60..=now + 2).contains(&start), "a process started just now: start {start}, now {now}");
    // The same source and format Claude Code records as `procStart`.
    let ps = Command::new("ps").args(["-o", "lstart=", "-p", &pid.to_string()]).env("TZ", "UTC").env("LC_ALL", "C").output().expect("run ps");
    let lstart = String::from_utf8_lossy(&ps.stdout).trim().to_string();
    let recorded = crate::discover::parse_proc_start(&lstart).unwrap_or_else(|| panic!("ps printed {lstart:?}"));
    reap(child);
    assert!((start - recorded).abs() <= 2, "start_of {start} vs ps {recorded} ({lstart})");
}

#[test]
fn child_appears_then_zombie_and_reaped_are_gone() {
    let mut child = sleeper();
    let pid = child.id() as i32;
    let t = snapshot();
    let p = t.get(&pid).expect("a spawned child is in the snapshot");
    assert_eq!((p.ppid, p.name.as_str()), (me(), "sleep"));
    assert!(p.footprint > 0, "a live child has a footprint");
    assert_eq!(Some(p.start), start_of(pid));
    assert!(same(pid, p.start));
    assert!(descendants(&t, me()).contains(&pid));

    // Killed but not yet waited for: a zombie. It still has a pid, and must not count as running.
    child.kill().unwrap();
    until("the killed child is no longer running", || start_of(pid).is_none());
    #[cfg(target_os = "linux")]
    assert!(std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap().contains(") Z "), "it is a zombie at this point");
    assert!(!same(pid, p.start));
    assert!(!snapshot().contains_key(&pid), "a zombie is not listed");

    child.wait().unwrap();
    assert!(!same(pid, p.start) && start_of(pid).is_none());
    assert!(!snapshot().contains_key(&pid), "a reaped child is not listed");
}

#[test]
fn system_memory_is_in_range() {
    let (free, swap) = system_memory();
    let free = free.expect("free-memory percentage");
    assert!((1..=100).contains(&free), "free {free}%");
    assert!(swap.expect("swap used") < 4 * 1024 * 1024, "swap in MB, not bytes or kB");
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    const STAT_TAIL: &str = "S 4321 77 77 34816 77 4194304 100 0 0 0 1 2 0 0 20 0 3 0 987654 12345678 2500 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0";

    #[test]
    fn stat_parses_plain_and_awkward_names() {
        let s = parse_stat(&format!("77 (sleep) {STAT_TAIL}")).unwrap();
        assert_eq!((s.name.as_str(), s.state, s.ppid, s.start_ticks, s.rss_pages), ("sleep", 'S', 4321, 987654, 2500));
        for name in ["tmux: server", "a b) (c", "(sd-pam)", ") Z 1 (", "x) R 9 9 9"] {
            let s = parse_stat(&format!("77 ({name}) {STAT_TAIL}")).unwrap_or_else(|| panic!("{name:?} must parse"));
            assert_eq!((s.name.as_str(), s.state, s.ppid, s.start_ticks, s.rss_pages), (name, 'S', 4321, 987654, 2500), "{name:?}");
        }
        assert_eq!(parse_stat(&format!("77 (defunct) {}", STAT_TAIL.replacen('S', "Z", 1))).unwrap().state, 'Z');
    }

    #[test]
    fn stat_rejects_garbage() {
        for bad in ["", "77", "77 sleep S 1", "77 (sleep)", "77 (sleep) S 1 2 3", "77 (sleep) S x 77 77 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 5 0 1"] {
            assert!(parse_stat(bad).is_none(), "{bad:?} must not parse");
        }
    }

    #[test]
    fn a_real_command_name_with_spaces_and_parentheses() {
        let dir = std::env::temp_dir().join(format!("focal-procs-{}", me()));
        std::fs::create_dir_all(&dir).unwrap();
        let odd = dir.join("a b) (c");
        // A script, not a copy of `sleep`: where `sleep` is one multi-call binary it exits at once
        // under another name. The kernel names a script's process after the script's file.
        std::fs::write(&odd, "#!/bin/sh\nread _\n").unwrap();
        std::fs::set_permissions(&odd, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let child = Kid(Command::new(&odd).stdin(std::process::Stdio::piped()).spawn().expect("spawn the oddly named script"));
        let pid = child.id() as i32;
        let found = snapshot().get(&pid).cloned();
        let start = start_of(pid);
        reap(child);
        let _ = std::fs::remove_dir_all(&dir);
        let p = found.expect("listed despite its name");
        assert_eq!((p.name.as_str(), p.ppid), ("a b) (c", me()));
        assert_eq!(Some(p.start), start);
    }

    #[test]
    fn memory_fields() {
        let meminfo = "MemTotal:       16000000 kB\nMemFree:          100000 kB\nMemAvailable:    4000000 kB\nSwapCached:            0 kB\nSwapTotal:       2097152 kB\nSwapFree:        1048576 kB\n";
        assert_eq!(parse_memory(meminfo), (Some(25), Some(1024)));
        assert_eq!(parse_memory("MemTotal: 0 kB\nMemAvailable: 0 kB\n"), (None, None), "no division by zero, no invented swap");
        assert_eq!(parse_memory("MemTotal: 100 kB\nMemAvailable: 250 kB\nSwapTotal: 5 kB\nSwapFree: 9 kB\n"), (Some(100), Some(0)), "clamped, never underflows");
        assert_eq!(parse_memory("nonsense"), (None, None));
        let rollup = "55d0-7ffd ---p 00000000 00:00 0    [rollup]\nRss:               10240 kB\nPss:                4321 kB\nPss_Anon:            100 kB\n";
        assert_eq!(field_kb(rollup, "Pss:"), Some(4321));
        assert_eq!(field_kb(rollup, "Swap:"), None);
        assert_eq!(field_kb("Pss: lots kB\n", "Pss:"), None);
    }

    /// Resident bytes straight from the stat line: what a cheap snapshot must report.
    fn resident(pid: i32) -> u64 {
        read_stat(pid).map_or(0, |s| s.rss_pages * page_size())
    }

    /// The precise figure straight from the kernel, in bytes.
    fn rollup(pid: i32) -> u64 {
        std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok().and_then(|text| precise_kb(&text)).expect("own child's smaps_rollup") * 1024
    }

    /// A started `sleep` that has finished loading, so its memory no longer moves on its own.
    fn settled_sleeper() -> Kid {
        let child = sleeper();
        let pid = child.id() as i32;
        until("the child is running sleep", || read_stat(pid).is_some_and(|s| s.name == "sleep" && s.state == 'S'));
        child
    }

    /// Proportional memory shifts whenever another test starts or stops a process sharing the
    /// same libraries, so a comparison is only made across a moment in which it stood still.
    fn until_steady(what: &str, mut check: impl FnMut() -> bool, mut reading: impl FnMut() -> u64) {
        until(what, || {
            let before = reading();
            check() && reading() == before
        });
    }

    /// `sh` with two `sleep` children. Dropping it stops the children (found through the process
    /// table, all started here) and then the shell.
    struct Family(Kid);

    impl Family {
        fn start() -> Family {
            let family = Family(Kid(Command::new("sh").args(["-c", "sleep 600 & sleep 600 & wait"]).spawn().expect("spawn sh")));
            until("both children run sleep", || family.members().iter().filter(|p| read_stat(**p).is_some_and(|s| s.name == "sleep" && s.state == 'S')).count() == 2);
            family
        }

        fn root(&self) -> i32 {
            self.0.id() as i32
        }

        fn members(&self) -> Vec<i32> {
            std::iter::once(self.root()).chain(descendants(&snapshot(), self.root())).collect()
        }
    }

    impl Drop for Family {
        fn drop(&mut self) {
            descendants(&snapshot(), self.root()).into_iter().for_each(|pid| signal(pid, libc::SIGKILL));
        }
    }

    #[test]
    fn precise_figure_is_pss_plus_swap_pss() {
        let rollup = "55d0-7ffd ---p 00000000 00:00 0    [rollup]\nRss:               10240 kB\nPss:                4321 kB\nPss_Anon:            100 kB\nSwap:               9999 kB\nSwapPss:            1000 kB\nLocked:                0 kB\n";
        assert_eq!(precise_kb(rollup), Some(5321), "Pss + SwapPss; not Rss, Pss_Anon or Swap");
        assert_eq!(precise_kb("Rss: 10 kB\nPss:   0 kB\nSwapPss: 2048 kB\n"), Some(2048), "fully swapped out still counts");
        assert_eq!(precise_kb("Rss: 10 kB\nPss: 4321 kB\nSwap: 7 kB\n"), Some(4321), "kernels before 4.3 have no SwapPss");
        assert_eq!(precise_kb("Pss: 4321 kB\nSwapPss: lots kB\n"), Some(4321), "an unreadable SwapPss counts as none");
        assert_eq!(precise_kb(&format!("Pss: {} kB\nSwapPss: 5 kB\n", u64::MAX - 1)), Some(u64::MAX), "saturates, never wraps");
        assert_eq!(precise_kb("Rss: 10 kB\nSwapPss: 5 kB\n"), None, "without Pss there is no precise figure");
        assert_eq!(precise_kb(""), None);
    }

    #[test]
    fn snapshot_reports_resident_memory_and_never_the_precise_figure() {
        let child = settled_sleeper();
        let pid = child.id() as i32;
        // `sleep` shares almost everything it maps, so its proportional memory is far below its
        // resident memory: a snapshot that had opened smaps_rollup would report the smaller one.
        until_steady("the snapshot equals the stat line", || snapshot()[&pid].footprint == resident(pid), || resident(pid));
        assert!(rollup(pid) < resident(pid), "the two figures differ for sleep: {} vs {}", rollup(pid), resident(pid));
        // pid 1 belongs to root on an ordinary machine: still listed, from the stat line alone.
        until_steady("pid 1 is listed at its resident size", || snapshot().get(&1).is_some_and(|p| p.footprint == resident(1) && p.footprint > 0), || resident(1));
        reap(child);
    }

    #[test]
    fn precise_step_changes_only_the_requested_trees() {
        let (asked, bystander) = (settled_sleeper(), settled_sleeper());
        let (a, b) = (asked.id() as i32, bystander.id() as i32);
        let cheap = snapshot();
        assert_eq!(with_precise(cheap.clone(), []), cheap, "no sessions, nothing read, nothing changed");

        until_steady("the asked process shows Pss + SwapPss", || with_precise(cheap.clone(), [a])[&a].footprint == rollup(a), || rollup(a));
        let precise = with_precise(cheap.clone(), [a]);
        assert!(precise[&a].footprint < cheap[&a].footprint, "precise is below resident for sleep");
        let untouched = |t: &Table, skip: &[i32]| t.iter().filter(|(pid, _)| !skip.contains(pid)).all(|(pid, p)| cheap.get(pid) == Some(p));
        assert!(untouched(&precise, &[a]) && precise.len() == cheap.len(), "every other process, its sibling and its parent included, is as it was");
        assert_eq!(precise[&b], cheap[&b]);
        assert_eq!(Proc { footprint: 0, ..precise[&a].clone() }, Proc { footprint: 0, ..cheap[&a].clone() }, "only the footprint changes");

        // Asking for a root covers its descendants: this test process is the parent of both.
        let tree = with_precise(cheap.clone(), [me()]);
        assert!(tree[&a].footprint < cheap[&a].footprint && tree[&b].footprint < cheap[&b].footprint);
        let mine: Vec<i32> = std::iter::once(me()).chain(descendants(&cheap, me())).collect();
        assert!(untouched(&tree, &mine), "nothing outside the tree is read");
        // SAFETY: getppid cannot fail.
        assert_eq!(tree[&unsafe { libc::getppid() }], cheap[&unsafe { libc::getppid() }]);
        reap(asked);
        reap(bystander);
    }

    #[test]
    fn precise_step_leaves_what_it_cannot_vouch_for() {
        let child = settled_sleeper();
        let pid = child.id() as i32;
        let cheap = snapshot();
        // The pid now belongs to "another" process (different start): its memory is not this entry's.
        let reused: Table = cheap.iter().map(|(k, p)| (*k, if *k == pid { Proc { start: p.start + 3600, ..p.clone() } } else { p.clone() })).collect();
        assert_eq!(with_precise(reused.clone(), [pid]), reused, "a reused pid keeps the figure it had");
        // Not this user's process: the kernel refuses, resident memory stands.
        if std::fs::read_to_string("/proc/1/smaps_rollup").is_err() {
            assert_eq!(with_precise(cheap.clone(), [1])[&1], cheap[&1]);
        }
        // A root that is not in the table, and one that has exited since the snapshot.
        assert_eq!(with_precise(cheap.clone(), [9_999_999]), cheap);
        reap(child);
        assert_eq!(with_precise(cheap.clone(), [pid])[&pid], cheap[&pid], "gone: the last known figure stays");
    }

    #[test]
    fn a_tree_shows_the_sum_of_its_precise_figures() {
        let family = Family::start();
        let members = family.members();
        assert_eq!(members.len(), 3);
        let sum = || members.iter().map(|pid| rollup(*pid)).sum::<u64>();
        let shown = || tree_footprint(&with_precise(snapshot(), [family.root()]), family.root());
        until_steady("the tree shows the sum of Pss + SwapPss", || shown() == sum(), sum);
        let resident_sum: u64 = members.iter().map(|pid| resident(*pid)).sum();
        assert_eq!(tree_footprint(&snapshot(), family.root()), resident_sum, "before the precise step: resident memory");
        assert!(sum() < resident_sum, "shared pages are counted once per tree, not once per process");
    }

    #[test]
    fn snapshot_is_cheap_with_hundreds_of_processes() {
        let extra: Vec<Kid> = (0..300).map(|_| sleeper()).collect();
        let mut best = Duration::MAX;
        let mut count = 0;
        for _ in 0..5 {
            let t = Instant::now();
            count = snapshot().len();
            best = best.min(t.elapsed());
        }
        let seen = snapshot();
        let listed = extra.iter().filter(|c| seen.contains_key(&(c.id() as i32))).count();
        extra.into_iter().for_each(reap);
        eprintln!("snapshot cost: {count} processes in {:.2} ms (best of 5)", best.as_secs_f64() * 1000.0);
        assert_eq!(listed, 300);
        // Runs every 5 seconds: anything near this bound would be 5% of a core.
        assert!(best < Duration::from_millis(250), "snapshot took {best:?} for {count} processes");
    }

    /// A measurement, kept out of the normal run because it touches 1 GiB:
    /// `cargo test snapshot_cost -- --ignored --nocapture --test-threads=1`.
    #[test]
    #[ignore = "touches 1 GiB; run by hand to measure"]
    fn snapshot_cost_with_a_large_process() {
        let big = Kid(Command::new("python3").args(["-c", "import time; b = bytearray(b'x') * (1 << 30); time.sleep(600)"]).spawn().expect("spawn python3"));
        let pid = big.id() as i32;
        until("1 GiB is resident", || read_stat(pid).is_some_and(|s| s.rss_pages.saturating_mul(page_size()) >= 1 << 30));
        let best = |work: &dyn Fn()| {
            (0..5)
                .map(|_| {
                    let t = Instant::now();
                    work();
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .fold(f64::MAX, f64::min)
        };
        let whole = best(&|| drop(snapshot()));
        let one = best(&|| drop(std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))));
        let seen = snapshot();
        reap(big);
        eprintln!("snapshot cost: {} processes, one with 1 GiB touched, in {whole:.2} ms (best of 5); reading that one's smaps_rollup alone takes {one:.2} ms", seen.len());
        assert!(seen[&pid].footprint >= 1 << 30, "the large process is listed at its full size, got {}", seen[&pid].footprint);
    }
}
