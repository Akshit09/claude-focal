use super::*;
use crate::discover::Live;
use crate::index::{Cached, Index};
use crate::model::Facts;
use crate::store::Store;
use crate::term::{Kind, Term};
use crate::test_support;

/// An App with fixed sessions: run1 (idle, live), run2 (busy, live), prk1 (parked), old1 (past).
fn app() -> App {
    let root = test_support::env();
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let mut a = App::new(Store::default(), Index::default());
    a.store_path = root.join(format!("cli-store-{}.json", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    a.store_stamp = None;
    a.refresh_on_confirm = false;
    for (id, title) in [("run1-aaaa", "Storage quotas"), ("run2-bbbb", "Dashboard rollout"), ("old1-cccc", "Old invoice work")] {
        let facts = Facts { session_id: id.into(), title: title.into(), cwd: std::env::temp_dir().to_string_lossy().to_string(), first_ask: format!("do {title}"), turns: 2, ..Facts::default() };
        a.index.sessions.insert(id.into(), Cached { mtime: 100, facts, ..Cached::default() });
    }
    a.store = a.store.with_entry("prk1-dddd", |e| {
        e.parked = true;
        e.title = "Parked doc".into();
        e.cwd = std::env::temp_dir().to_string_lossy().to_string();
    });
    a.now = 100 + 5 * 3600;
    a.rebuild(live(9_000_001));
    a
}

fn live(run1_pid: i32) -> Vec<(String, String, i64, Live)> {
    let l = |pid, status: &str| Live { pid, status: status.into(), kind: "interactive".into(), footprint: 50 * 1_048_576, children: 2, cwd: String::new() };
    vec![("run1-aaaa".into(), "auto-1".into(), 100, l(run1_pid, "idle")), ("run2-bbbb".into(), "auto-2".into(), 100, l(9_000_002, "busy"))]
}

/// Make run1 a real process the test owns, so verbs can really stop it.
fn with_real_run1(a: &mut App) -> std::process::Child {
    let child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = child.id() as i32;
    a.rebuild(live(pid));
    a.table = [(pid, crate::procs::real(pid, 1))].into_iter().collect();
    child
}

#[test]
fn plain_commands() {
    test_support::env();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(run(&s(&["ls"])).is_ok());
    assert!(run(&s(&["ls", "--json"])).is_ok());
    assert!(run(&s(&["search", "fixture"])).is_ok());
    assert!(run(&s(&["frobnicate"])).unwrap_err().contains("unknown command"));
    assert!(run(&s(&["config"])).is_ok());
    assert!(run(&s(&["config", "--bogus"])).unwrap_err().contains("unknown option"));
    assert_eq!(run(&s(&["doctor"])), Ok(()), "the test environment is a healthy sandbox");
    assert!(run(&s(&["doctor", "--fix"])).unwrap_err().contains("unknown option"));
    assert!(run(&s(&["park", "no-such-session-xyz"])).unwrap_err().contains("no session matches"));
    assert!(run(&s(&["card"])).unwrap_err().contains("which session"));
    let a = load_app().unwrap();
    print_rows(&a, &[("fixture".into(), "matched x".into()), ("missing".into(), String::new())]);
    for word in ["park SESSION", "close SESSION", "resume SESSION", "open SESSION", "FOCAL_TMUX", "card SESSION", "ls [--json]", "FOCAL_CONFIG", "focal doctor"] {
        assert!(USAGE.contains(word), "usage documents {word}");
    }
}

#[test]
fn config_init_writes_once_and_bad_config_stops_startup() {
    let root = test_support::env();
    // A private path: other tests read the shared FOCAL_CONFIG location, which stays absent.
    let path = root.join("init-test").join("config.toml");
    let init = ["config".to_string(), "--init".to_string()];
    config_command(&init, &path).unwrap();
    assert_eq!(config::Config::load(&path).unwrap(), config::Config::default().with_env(|k| std::env::var(k).ok()).unwrap());
    assert!(config_command(&init, &path).unwrap_err().contains("already exists"), "never overwrites");
    assert!(config_command(&["config".to_string()], &path).is_ok());
    std::fs::write(&path, "[cards]\nenabeld = false").unwrap();
    let err = config_command(&["config".to_string()], &path).unwrap_err();
    assert!(err.contains("config.toml") && err.contains("enabeld"), "{err}");
}

#[test]
fn tilde_paths() {
    let home = std::env::var("HOME").unwrap();
    assert_eq!(paths::tilde(&format!("{home}/x")), "~/x");
    assert_eq!(paths::tilde("/etc/hosts"), "/etc/hosts");
}

#[test]
fn picking_a_session() {
    let a = app();
    assert_eq!(pick(&a, "run1").unwrap(), "run1-aaaa");
    assert_eq!(pick(&a, "RUN2-B").unwrap(), "run2-bbbb", "id prefix, any case");
    assert_eq!(pick(&a, "dashboard").unwrap(), "run2-bbbb", "a word from the name");
    assert_eq!(pick(&a, "invoice old").unwrap(), "old1-cccc", "all words, any order");
    assert!(pick(&a, "run").unwrap_err().contains("matches 2 sessions"), "ambiguous ids are refused");
    assert!(pick(&a, "a").unwrap_err().contains("matches 3 sessions"), "ambiguous names are refused too");
    assert!(pick(&a, "a").unwrap_err().contains("use the full id"));
    assert!(pick(&a, "nothing-like-this").unwrap_err().contains("no session matches"));
    assert!(pick(&a, "  ").unwrap_err().contains("which session"));
}

#[test]
fn an_id_prefix_never_beats_a_name_silently() {
    // Session ids are hex, so ordinary words ("add", "bed", "cafe") can be id prefixes.
    let mut a = app();
    let facts = |id: &str, title: &str| Facts { session_id: id.into(), title: title.into(), first_ask: "x".into(), ..Facts::default() };
    a.index.sessions.insert("add1f00d-0000".into(), Cached { facts: facts("add1f00d-0000", "Unrelated old session"), ..Cached::default() });
    a.index.sessions.insert("77777777-0000".into(), Cached { facts: facts("77777777-0000", "Add billing export"), ..Cached::default() });
    a.rebuild(live(9_000_001));
    let err = pick(&a, "add").unwrap_err();
    assert!(err.contains("matches 2 sessions") && err.contains("Unrelated old session") && err.contains("Add billing export"), "{err}");
    assert!(act(&mut a, "close", "add").is_err(), "nothing is closed on an ambiguous name");
    assert!(!a.store.sessions.contains_key("add1f00d-0000") && !a.store.sessions.contains_key("77777777-0000"));
    assert_eq!(pick(&a, "add billing").unwrap(), "77777777-0000", "more words disambiguate");
    assert_eq!(pick(&a, "add1f").unwrap(), "add1f00d-0000", "a longer id prefix disambiguates");
    assert_eq!(pick(&a, "ADD1F00D-0000").unwrap(), "add1f00d-0000", "a full id always wins");
}

#[test]
fn unknown_options_are_refused() {
    test_support::env();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(run(&s(&["ls", "--jsno"])).unwrap_err().contains("unknown option '--jsno'"));
    assert!(run(&s(&["park", "x", "--force"])).unwrap_err().contains("unknown option '--force'"));
    assert_eq!(run(&s(&["resume", "prk1", "--bg"])).unwrap_err(), "unknown option '--bg' for `focal resume`", "background resume is gone");
}

#[test]
fn a_reused_pid_is_reported_as_already_exited_and_left_alone() {
    // Between reading the process list and stopping, the session exited and its pid was reused:
    // the table's identity no longer matches the live process. Nothing is signalled, and the
    // message says the session had already gone.
    let mut a = app();
    a.config.cards.enabled = false;
    let mut bystander = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = bystander.id() as i32;
    a.rebuild(live(pid));
    let mut stale = crate::procs::real(pid, 1);
    stale.start += 777;
    a.table = [(pid, stale)].into_iter().collect();
    let msg = act(&mut a, "park", "run1").unwrap();
    assert!(msg.contains("already exited"), "{msg}");
    assert!(crate::procs::same(pid, crate::procs::start_of(pid).unwrap()), "the process now holding that pid is untouched");
    let _ = bystander.kill();
    let _ = bystander.wait();
}

#[test]
fn json_listing_has_every_session_and_the_fields_scripts_need() {
    let a = app();
    let v = sessions_json(&a);
    let rows = v["sessions"].as_array().unwrap();
    let get = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("{id} listed"));
    assert_eq!(rows.len(), 4);
    let r = get("run1-aaaa");
    assert_eq!((r["state"].as_str(), r["status"].as_str(), r["pid"].as_i64()), (Some("running"), Some("idle"), Some(9_000_001)));
    assert_eq!((r["children"].as_u64(), r["footprint_bytes"].as_u64(), r["turns"].as_u64()), (Some(2), Some(50 * 1_048_576), Some(2)));
    assert_eq!(r["suggest_park"], true, "idle 5h");
    assert_eq!(r["name"], "Storage quotas");
    assert_eq!(get("run2-bbbb")["suggest_park"], false, "busy is never suggested");
    assert_eq!((get("prk1-dddd")["state"].as_str(), get("prk1-dddd")["pid"].is_null()), (Some("parked"), true));
    assert_eq!(get("old1-cccc")["state"], "past");
    assert_eq!(v["park_after_secs"], 4 * 3600);
}

#[test]
fn park_verb_stops_the_process_and_reports() {
    let mut a = app();
    let mut child = with_real_run1(&mut a);
    let pid = child.id() as i32;
    let msg = act(&mut a, "park", "storage").unwrap();
    let _ = child.wait();
    assert!(!crate::procs::alive(pid));
    assert!(a.store.sessions["run1-aaaa"].parked);
    assert!(msg.starts_with("parked"), "{msg}");
    assert!(a.store.sessions["run1-aaaa"].summary.is_empty(), "the default config writes no card on park");
}

#[test]
fn park_verb_writes_a_card_when_the_settings_ask_for_one() {
    let mut a = app();
    a.config.cards.on_park = true;
    let mut child = with_real_run1(&mut a);
    let msg = act(&mut a, "park", "storage").unwrap();
    let _ = child.wait();
    assert!(msg.contains("card written"), "{msg}");
    assert!(a.store.sessions["run1-aaaa"].summary.starts_with("What: fixture"), "written by the fake model");
}

#[test]
fn verbs_refuse_exactly_what_the_screen_refuses() {
    let mut a = app();
    assert!(act(&mut a, "park", "run2").unwrap_err().contains("busy"));
    assert!(act(&mut a, "close", "run2").unwrap_err().contains("once it is idle"));
    assert!(act(&mut a, "park", "prk1").unwrap_err().contains("not running"));
    assert!(act(&mut a, "park", "old1").unwrap_err().contains("not running"));
    assert!(act(&mut a, "resume", "run2").unwrap_err().contains("already running"));
    assert!(act(&mut a, "dance", "run1").unwrap_err().contains("unknown action"));
    assert!(act(&mut a, "park", "zzz").unwrap_err().contains("no session matches"));
    assert!(a.busy.is_empty() && !a.store.sessions.contains_key("run2-bbbb"), "nothing was changed");
}

#[test]
fn close_resume_and_card_verbs() {
    let mut a = app();
    a.term = Term { kind: Kind::Rex, own: None };
    assert!(act(&mut a, "close", "prk1").unwrap().starts_with("closing 1"));
    assert!(a.store.sessions["prk1-dddd"].closed);
    assert!(act(&mut a, "close", "prk1").unwrap_err().contains("already closed"));
    let msg = act(&mut a, "resume", "prk1").unwrap();
    assert!(msg.starts_with("resumed 'Parked doc'"), "{msg}");
    assert!(!a.store.sessions["prk1-dddd"].closed);
    assert_eq!(a.store.sessions["prk1-dddd"].title, "Parked doc", "closing never erases a saved title");
    assert_eq!(act(&mut a, "card", "old1").unwrap(), "handoff card written");
    assert!(a.store.sessions["old1-cccc"].summary.starts_with("What: fixture"));
    a.config.cards.enabled = false;
    assert!(act(&mut a, "card", "run2").unwrap_err().contains("turned off"));
    // A real running session in a pane of its own: close stops it and closes that pane.
    a.config.cards.enabled = true;
    let mut child = with_real_run1(&mut a);
    let pid = child.id() as i32;
    let (_, pane) = test_support::own_pane(pid);
    let msg = act(&mut a, "close", "run1").unwrap();
    let _ = child.wait();
    assert!(msg.contains("closed its Rex pane"), "{msg}");
    assert!(test_support::calls().contains(&format!("rex block close {pane}")));
    assert!(!crate::procs::alive(pid) && a.store.sessions["run1-aaaa"].closed);
    // Started from a shell (this test process, which the fake reports as block:host's program).
    let mut a = app();
    a.term = Term { kind: Kind::Rex, own: None };
    let mut child = with_real_run1(&mut a);
    let (pid, me) = (child.id() as i32, std::process::id() as i32);
    a.table = [(pid, crate::procs::real(pid, me)), (me, crate::procs::real(me, 1))].into_iter().collect();
    let msg = act(&mut a, "close", "run1").unwrap();
    let _ = child.wait();
    assert_eq!(msg, "closed: stopped 1 processes; its Rex shell pane stays open");
    assert!(!crate::procs::alive(pid) && a.store.sessions["run1-aaaa"].closed);
}

#[test]
fn a_verb_reports_a_failed_save_and_leaves_the_session_running() {
    let mut a = app();
    let mut child = with_real_run1(&mut a);
    let pid = child.id() as i32;
    let blocker = test_support::env().join(format!("cli-blocker-{}", std::process::id()));
    std::fs::write(&blocker, "x").unwrap();
    a.store_path = blocker.join("store.json");
    assert!(act(&mut a, "park", "run1").unwrap_err().starts_with("not saved"));
    assert!(crate::procs::same(pid, crate::procs::start_of(pid).unwrap()));
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn resume_in_a_plain_terminal_prints_the_command_and_open_is_a_verb() {
    let mut a = app(); // tests run in no known terminal: plain
    let line = act(&mut a, "resume", "prk1").unwrap();
    assert_eq!(line, format!("cd -- {} && {} --resume prk1-dddd", std::env::temp_dir().to_string_lossy(), crate::actions::claude_bin()));
    assert!(a.store.sessions["prk1-dddd"].parked, "nothing was started, so it stays parked");
    assert_eq!(act(&mut a, "open", "prk1").unwrap(), line, "open on a stopped session is a resume");
    assert!(act(&mut a, "open", "run1").unwrap().contains("is running (pid 9000001"));
    a.term = Term { kind: Kind::Tmux, own: Some("%0".into()) };
    assert_eq!(act(&mut a, "open", "prk1").unwrap(), "resumed 'Parked doc' in a new tmux window");
    assert!(!a.store.sessions["prk1-dddd"].parked);
    assert!(act(&mut a, "resume", "prk1").unwrap_err().contains("was resumed"), "a second resume right away is refused");
    assert!(act(&mut a, "open", "run2").unwrap_err().contains("no tmux pane found"));
}
