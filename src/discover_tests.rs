use super::*;
use crate::index::Cached;
use crate::procs::proc;

fn table() -> Table {
    let mut claude = proc(100, 50, 150);
    claude.start = parse_proc_start("Thu Jan  2 03:04:05 2025").unwrap();
    [proc(1, 0, 0), proc(50, 1, 5), claude, proc(101, 100, 45), proc(102, 101, 70), proc(300, 102, 1)]
        .into_iter()
        .map(|p| (p.pid, p))
        .collect()
}

fn write_meta(home: &Path, pid: i32, sid: &str, start: &str, status: &str) {
    fs::create_dir_all(home.join("sessions")).unwrap();
    let meta = serde_json::json!({"pid": pid, "sessionId": sid, "procStart": start, "status": status, "cwd": "/meta/dir",
        "kind": "interactive", "name": "auto-1", "startedAt": 1_000_000, "updatedAt": 2_000_000});
    fs::write(home.join(format!("sessions/{pid}.json")), meta.to_string()).unwrap();
}

#[test]
fn proc_start_parsing() {
    assert_eq!(parse_proc_start("Thu Jan  2 03:04:05 2025"), Some(1735787045));
    assert_eq!(parse_proc_start("nonsense"), None);
}

#[test]
fn live_sessions_verify_start_time() {
    let home = std::env::temp_dir().join(format!("focal-disc-{}", std::process::id()));
    write_meta(&home, 100, "good", "Thu Jan  2 03:04:05 2025", "idle");
    write_meta(&home, 101, "reused-pid", "Mon Jan  1 00:00:00 2026", "idle");
    write_meta(&home, 4242, "dead", "Thu Jan  2 03:04:05 2025", "idle");
    fs::write(home.join("sessions/bad.json"), "{").unwrap();
    let (after, live, health) = live_sessions(&home, table());
    assert_eq!(after, table(), "entries that are not live processes keep their figures");
    assert_eq!(live.len(), 1);
    assert_eq!(health, Health { files: 4, alive: 2, matched: 1, unreadable: 0 }, "a dead pid, a reused pid and a half-written file are normal");
    assert_eq!(health.warning(), None);
    let (id, name, updated, l) = &live[0];
    assert_eq!((id.as_str(), name.as_str(), *updated), ("good", "auto-1", 2000));
    assert_eq!((l.pid, l.children, l.footprint), (100, 1, 266 * 1024 * 1024));
    assert_eq!(l.cwd, "/meta/dir");
    fs::remove_dir_all(home).ok();
}

/// On Linux the table comes back with the precise memory of each live session's tree filled
/// in, and the session shows exactly that. A process that is not a session keeps its figure.
#[cfg(target_os = "linux")]
#[test]
fn a_live_session_shows_precise_memory() {
    use std::process::{Command, Stdio};
    struct Kid(std::process::Child);
    impl Drop for Kid {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let spawn = || Kid(Command::new("sleep").arg("600").stdout(Stdio::null()).spawn().expect("spawn sleep"));
    let (session, bystander) = (spawn(), spawn());
    let (pid, other) = (session.0.id() as i32, bystander.0.id() as i32);
    let ps = Command::new("ps").args(["-o", "lstart=", "-p", &pid.to_string()]).env("TZ", "UTC").env("LC_ALL", "C").output().expect("run ps");
    let home = std::env::temp_dir().join(format!("focal-disc-precise-{}", std::process::id()));
    write_meta(&home, pid, "real", String::from_utf8_lossy(&ps.stdout).trim(), "idle");
    // Proportional memory moves while other tests start processes: retry until one quiet pass.
    let matched = (0..200).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let cheap = procs::snapshot();
        let expected = procs::with_precise(cheap.clone(), [pid]);
        let (table, live, _) = live_sessions(&home, cheap.clone());
        live.len() == 1
            && live[0].3.footprint == expected[&pid].footprint
            && live[0].3.footprint == procs::tree_footprint(&table, pid)
            && (1..cheap[&pid].footprint).contains(&live[0].3.footprint)
            && table[&other] == cheap[&other]
    });
    fs::remove_dir_all(home).ok();
    assert!(matched, "the session shows the precise figure of its tree, below its resident size, and the bystander is untouched");
}

/// A Claude Code update that changes the session files must be noticed, not
/// shown as an empty list. Only a running pid counts, and a reused pid is not a format change.
#[test]
fn a_changed_session_file_format_is_counted_not_hidden() {
    let home = std::env::temp_dir().join(format!("focal-disc-format-{}", std::process::id()));
    assert_eq!(live_sessions(&home, table()).2, Health::default(), "no session folder at all");
    let began = parse_proc_start("Thu Jan  2 03:04:05 2025").unwrap(); // when process 100 started
    // A start time in another format, for a session that began when its process did.
    let odd = |started_at: i64| fs::write(home.join("sessions/100.json"), serde_json::json!({"pid": 100, "sessionId": "iso-date", "procStart": "2025-01-02T03:04:05Z", "startedAt": started_at * 1000}).to_string()).unwrap();
    fs::create_dir_all(home.join("sessions")).unwrap();
    odd(began - 3);
    write_meta(&home, 101, "", "Thu Jan  2 03:04:05 2025", "idle");
    write_meta(&home, 4242, "dead-and-odd", "2025-01-02T03:04:05Z", "idle");
    // No `pid` and no `procStart` (renamed fields): the file name still says whose it is.
    fs::write(home.join("sessions/102.json"), r#"{"processId":102,"sessionId":"renamed","startedAtIso":"x"}"#).unwrap();
    fs::write(home.join("sessions/50.json"), r#"{"pid":50,"sessionId":"epoch","procStart":1735787045}"#).unwrap();
    let (_, live, health) = live_sessions(&home, table());
    assert!(live.is_empty(), "none can be matched to its process");
    // 101 has a start time that reads fine and differs from the process's (0): a reused pid.
    assert_eq!(health, Health { files: 5, alive: 4, matched: 0, unreadable: 3 });
    let warning = health.warning().unwrap();
    assert!(warning.starts_with("3 running session(s) cannot be shown; run `focal doctor`") && warning.contains(FORMAT_CHANGED), "{warning}");
    // A stale file is not a changed format: left by a crashed Claude with no start time focal can
    // read, its pid now belongs to a process that started long after that session began.
    odd(began - 3600);
    assert_eq!(live_sessions(&home, table()).2.unreadable, 2, "a reused pid, however its file looks");
    odd(began - 60);
    assert_eq!(live_sessions(&home, table()).2.unreadable, 3, "within a minute it is the same process");
    // A matching start time but no session id: a field focal depends on is missing.
    write_meta(&home, 100, "", "Thu Jan  2 03:04:05 2025", "idle");
    assert_eq!(live_sessions(&home, table()).2.unreadable, 3);
    write_meta(&home, 100, "back", "Thu Jan  2 03:04:05 2025", "idle");
    let (_, live, health) = live_sessions(&home, table());
    assert_eq!((live.len(), health.matched, health.unreadable), (1, 1, 2));
    fs::remove_dir_all(home).ok();
}

fn live(pid: i32, status: &str) -> Live {
    Live { pid, status: status.into(), kind: "interactive".into(), footprint: 10, children: 2, cwd: String::new() }
}

#[test]
fn world_merges_sources() {
    let mut index = Index::default();
    let facts = |id: &str, title: &str| Facts { session_id: id.into(), title: title.into(), cwd: "/w".into(), ..Facts::default() };
    index.sessions.insert("run".into(), Cached { mtime: 500, facts: facts("run", "Running title"), ..Cached::default() });
    index.sessions.insert("old".into(), Cached { mtime: 100, facts: facts("old", "Old work"), ..Cached::default() });
    // A transcript touched recently (mtime) but whose last message is old must not look active.
    let mut touched = facts("touched", "Touched file");
    touched.last_ts = 50;
    index.sessions.insert("touched".into(), Cached { mtime: 99_999, facts: touched, ..Cached::default() });
    let store = Store::default()
        .with_entry("run", |e| e.aim = "My aim".into())
        .with_entry("prk", |e| {
            e.parked = true;
            e.parked_at = 300;
            e.title = "Parked title".into();
            e.cwd = "/p".into();
        });
    let w = world(vec![("run".into(), "auto".into(), 900, live(100, "idle"))], &index, &store, 300, &table());
    let ids: Vec<(&str, State)> = w.iter().map(|s| (s.id.as_str(), s.state())).collect();
    assert_eq!(ids, vec![("run", State::Running), ("prk", State::Parked), ("old", State::Past), ("touched", State::Past)]);
    assert_eq!(w[3].last_active, 50);
    assert!(w[0].is_self, "pid 300 descends from session pid 100");
    assert_eq!(w[0].display_name(), "My aim");
    assert_eq!(w[1].display_name(), "Parked title");
    assert_eq!((w[1].cwd(), w[1].status()), ("/p", "parked"));
    assert_eq!((w[2].display_name(), w[2].status(), w[2].footprint()), ("Old work".into(), "past", 0));
}

#[test]
fn park_recommendation_and_freshness() {
    let mut s = Session { id: "x".into(), name: String::new(), live: Some(live(1, "idle")), facts: Facts::default(), entry: Entry::default(), last_active: 1000, is_self: false };
    assert!(s.should_park(1000 + 4 * 3600, 4 * 3600));
    assert!(!s.should_park(1000 + 3600, 4 * 3600));
    s.live = Some(live(1, "busy"));
    assert!(!s.should_park(99999, 1));
    s.live = Some(live(1, "idle"));
    s.is_self = true;
    assert!(!s.should_park(99999, 1));
    assert!(!s.summary_fresh());
    s.entry.summary = "x".into();
    s.entry.summary_at = 1000;
    assert!(s.summary_fresh());
    s.last_active = 5000; // parked or closed later: not conversation
    assert!(s.summary_fresh());
    s.facts.last_ts = 1001; // a newer message is
    assert!(!s.summary_fresh());
    assert_eq!(s.idle_secs(1000), 0);
    s.live = None;
    s.entry.parked = true;
    s.entry.closed = true;
    assert_eq!((s.state(), s.status()), (State::Closed, "closed"), "closed wins over parked when not running");
    s.live = Some(live(1, "idle"));
    assert_eq!(s.state(), State::Running, "a resumed session is running again");
    assert_eq!(s.cwd(), "", "no folder anywhere");
    s.live.as_mut().unwrap().cwd = "/from/meta".into();
    assert_eq!(s.cwd(), "/from/meta", "session-file folder is the last fallback");
}
