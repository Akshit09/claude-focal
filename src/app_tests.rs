use super::*;
use crate::actions;
use crate::discover::{Live, Session, State};
use crate::index::Cached;
use crate::keys;
use crate::model::{Artifact, ArtifactKind, Facts};
use crate::term::Kind;
use crate::test_support::{calls, own_pane};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Each App starts from an empty in-memory store; saves go to the shared temp test environment.
fn app() -> App {
    crate::test_support::env();
    let root = crate::test_support::env();
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let mut a = App::new(Store::default(), Index::default());
    // Its own store file, and fixed sessions (no re-reading the real process list on confirm).
    a.store_path = root.join(format!("store-{}.json", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    a.store_stamp = None;
    a.refresh_on_confirm = false;
    let facts = |id: &str, title: &str, cwd: &str| Facts { session_id: id.into(), title: title.into(), cwd: cwd.into(), first_ask: format!("do {title}"), ..Facts::default() };
    for (id, title, cwd, mtime) in [("run1", "Storage quotas", "/w/store", 900), ("run2", "Dashboard rollout", "/w/dash", 800), ("old1", "Old invoice work", "/w/inv", 100)] {
        a.index.sessions.insert(id.into(), Cached { mtime, facts: facts(id, title, cwd), ..Cached::default() });
    }
    a.index.sessions.get_mut("run1").unwrap().facts.artifacts.push(Artifact { kind: ArtifactKind::PullRequest, target: "https://github.com/o/store/pull/18".into(), label: "PR #18 created · store".into() });
    a.store = a.store.with_entry("prk1", |e| {
        e.parked = true;
        e.parked_at = 500;
        e.title = "Parked doc".into();
        e.cwd = "/w/doc".into();
    });
    a.now = 900 + 5 * 3600;
    a.rebuild(live());
    a
}

/// The fixed sessions, as seen from one kind of terminal (tests themselves run in none).
fn app_in(kind: Kind) -> App {
    let mut a = app();
    // In tmux focal knows its own pane ("%0" is a pane of the fake that hosts nothing).
    a.term = Term { kind, own: (kind == Kind::Tmux).then(|| "%0".to_string()) };
    a
}

fn tmp() -> String {
    std::env::temp_dir().to_string_lossy().to_string()
}

/// A parked session of its own, in a real folder: its id tells its calls apart in the shared log.
fn parked(a: &mut App, id: &str) {
    a.store = a.store.with_entry(id, |e| {
        e.parked = true;
        e.title = format!("Title {id}");
        e.cwd = tmp();
    });
    a.rebuild(live());
}

/// How many times a terminal was asked to start Claude on this session.
fn starts(id: &str) -> usize {
    calls().iter().filter(|c| c.ends_with(&format!("--resume {id}"))).count()
}

/// Make run1 a real process the test owns, launched (as far as the fake terminals can tell) from
/// the pane "block:host" / "%7".
fn real_run1(a: &mut App) -> std::process::Child {
    let child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let (pid, me) = (child.id() as i32, std::process::id() as i32);
    let mut l = live();
    l[0].3.pid = pid;
    a.rebuild(l);
    a.table = [(pid, crate::procs::real(pid, me)), (me, crate::procs::real(me, 1))].into_iter().collect();
    child
}

fn live() -> Vec<(String, String, i64, Live)> {
    let l = |pid, status: &str| Live { pid, status: status.into(), kind: "interactive".into(), footprint: 100 * 1_048_576, children: 3, cwd: String::new() };
    vec![("run1".into(), "auto-1".into(), 900, l(9_000_001, "idle")), ("run2".into(), "auto-2".into(), 800, l(9_000_002, "busy"))]
}

fn press(a: &mut App, keys_: &str) {
    for c in keys_.chars() {
        keys::key(a, KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
}

fn code(a: &mut App, c: KeyCode) {
    keys::key(a, KeyEvent::new(c, KeyModifiers::NONE));
}

#[test]
fn list_groups_running_then_parked_and_hides_past() {
    let a = app();
    assert_eq!(a.rows(), vec![Row::Project(UNASSIGNED.into()), Row::Session("run1".into()), Row::Session("run2".into()), Row::Session("prk1".into())]);
    let rec: Vec<&str> = a.recommended().iter().map(|s| s.id.as_str()).collect();
    assert_eq!(rec, vec!["run1"], "idle ≥4h only; busy run2 is never suggested");
}

#[test]
fn project_flow_create_assign_suggest_collapse() {
    let mut a = app();
    // N → name → goal creates a project
    press(&mut a, "N");
    press(&mut a, "Storage work");
    code(&mut a, KeyCode::Enter);
    press(&mut a, "ship user-scoped storage quotas");
    code(&mut a, KeyCode::Enter);
    assert_eq!(a.store.projects["storage-work"].goal, "ship user-scoped storage quotas");
    // select run1 and assign through the picker (filter + enter)
    a.sel = a.rows().iter().position(|r| *r == Row::Session("run1".into())).unwrap();
    press(&mut a, "a");
    assert!(matches!(a.popup, Some(Popup::Picker { .. })));
    press(&mut a, "stor");
    code(&mut a, KeyCode::Enter);
    assert_eq!(a.store.entry("run1").project.as_deref(), Some("storage-work"));
    assert_eq!(a.rows()[0], Row::Project("storage-work".into()));
    // collapse the project group with space
    a.sel = 0;
    press(&mut a, " ");
    assert!(!a.rows().contains(&Row::Session("run1".into())));
    press(&mut a, " ");
    assert!(a.rows().contains(&Row::Session("run1".into())));
    // run2 shares no folder/branch and only generic words -> no suggestion in its picker
    a.sel = a.rows().iter().position(|r| *r == Row::Session("run2".into())).unwrap();
    press(&mut a, "a");
    let Some(Popup::Picker { items, .. }) = a.popup.take() else { panic!("picker") };
    assert_eq!(items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), vec!["Storage work", "+ New project…"]);
    // old1 shares words with the project: it is suggested, listed first, and ⏎ takes it
    a.index.sessions.get_mut("old1").unwrap().facts.title = "Old storage work".into();
    a.rebuild(live());
    a.go(View::Detail("old1".into()));
    assert!(screen(&a, 160, 30).join("\n").contains("project: none (★ suggested: Storage work; press a, then ⏎)"));
    press(&mut a, "a");
    assert!(matches!(&a.popup, Some(Popup::Picker { items, sel: 0, .. }) if items[0].label == "★ Storage work (suggested)"));
    code(&mut a, KeyCode::Enter);
    assert_eq!((a.store.entry("old1").project.as_deref(), a.message.as_str()), (Some("storage-work"), "added to Storage work"));
}

#[test]
fn picker_new_project_and_remove() {
    let mut a = app();
    a.sel = 1; // run1
    press(&mut a, "a");
    let Some(Popup::Picker { items, .. }) = &a.popup else { panic!("picker") };
    assert_eq!(items.len(), 1, "only '+ New project…' when no projects exist");
    code(&mut a, KeyCode::Enter);
    press(&mut a, "Docs");
    code(&mut a, KeyCode::Enter);
    code(&mut a, KeyCode::Enter); // empty goal
    assert_eq!(a.store.entry("run1").project.as_deref(), Some("docs"));
    a.sel = a.rows().iter().position(|r| *r == Row::Session("run1".into())).unwrap();
    press(&mut a, "a");
    code(&mut a, KeyCode::Down);
    code(&mut a, KeyCode::Down);
    code(&mut a, KeyCode::Enter); // "− Remove from project"
    assert_eq!(a.store.entry("run1").project, None);
}

#[test]
fn aim_edit_escape_and_backspace() {
    let mut a = app();
    a.sel = 1;
    press(&mut a, "e");
    let Some(Popup::Input(_, _, text)) = &a.popup else { panic!("input") };
    assert_eq!(text, "Storage quotas", "pre-filled with Claude's title");
    code(&mut a, KeyCode::Esc);
    assert_eq!(a.store.entry("run1").aim, "");
    press(&mut a, "e");
    for _ in 0..6 {
        code(&mut a, KeyCode::Backspace);
    }
    press(&mut a, "ingest");
    code(&mut a, KeyCode::Enter);
    assert_eq!(a.store.entry("run1").aim, "Storage ingest");
    assert_eq!(a.session("run1").unwrap().display_name(), "Storage ingest");
}

#[test]
fn park_refusals_and_confirm_cancel() {
    let mut a = app();
    a.sel = 2; // run2 is busy
    press(&mut a, "p");
    assert!(a.message.contains("busy") && a.popup.is_none());
    a.sel = 3; // parked
    press(&mut a, "p");
    assert!(a.message.contains("not running"));
    a.sel = 1; // idle: asks, and 'n' cancels
    press(&mut a, "p");
    assert!(matches!(a.popup, Some(Popup::Confirm(Confirm::Park(_), _))));
    press(&mut a, "n");
    assert!(a.popup.is_none() && !a.store.entry("run1").parked);
    press(&mut a, "Z");
    let Some(Popup::Confirm(Confirm::Park(ids), msg)) = &a.popup else { panic!("confirm") };
    assert_eq!(ids, &vec!["run1".to_string()]);
    assert!(msg.contains("100M"));
}

#[test]
fn search_detail_and_navigation() {
    let mut a = app();
    press(&mut a, "/");
    assert_eq!(a.view, View::Search);
    press(&mut a, "pr #18");
    let hits = a.search_hits();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].via, "PR #18 created · store");
    press(&mut a, "x");
    assert!(a.search_hits().is_empty());
    code(&mut a, KeyCode::Backspace);
    code(&mut a, KeyCode::Enter);
    assert_eq!(a.view, View::Detail("run1".into()));
    assert_eq!(a.current_session().as_deref(), Some("run1"));
    code(&mut a, KeyCode::Enter);
    assert!(a.message.contains("pick an artifact"), "nothing selected yet");
    code(&mut a, KeyCode::Down);
    code(&mut a, KeyCode::Down);
    assert_eq!(a.detail_sel, 1, "one artifact: selection stops on it");
    code(&mut a, KeyCode::PageDown);
    assert_eq!(a.scroll, 15);
    code(&mut a, KeyCode::Esc);
    assert_eq!(a.view, View::Search);
    // past sessions are searchable even though the list hides them
    a.query = "invoice".into();
    assert_eq!(a.search_hits()[0].id, "old1");
    code(&mut a, KeyCode::Esc);
    code(&mut a, KeyCode::Esc);
    assert!(a.quit, "esc on the list quits");
}

#[test]
fn project_view_keys() {
    let mut a = app();
    let (next, pid) = a.store.add_project("Storage", "", 1);
    a.store = next.with_entry("run1", |e| e.project = Some(pid.clone()));
    a.rebuild(live());
    a.sel = 0;
    code(&mut a, KeyCode::Enter);
    assert_eq!(a.view, View::Project(pid.clone()));
    assert_eq!(a.current_session().as_deref(), Some("run1"));
    // t toggles between the two states: done (which offers to close run1, declined here) and active.
    press(&mut a, "t");
    assert_eq!(a.store.projects[&pid].status, crate::store::ProjectStatus::Done);
    assert!(matches!(a.popup, Some(Popup::Confirm(Confirm::Close(_), _))));
    press(&mut a, "n");
    press(&mut a, "t");
    assert!(a.store.projects[&pid].status == crate::store::ProjectStatus::Active && a.popup.is_none(), "active again; nothing is offered");
    press(&mut a, "g");
    press(&mut a, "new goal");
    code(&mut a, KeyCode::Enter);
    assert_eq!(a.store.projects[&pid].goal, "new goal");
    press(&mut a, "n");
    assert_eq!(a.external, Some(External::ProjectNotes(pid.clone())));
    a.external = None;
    press(&mut a, "X");
    press(&mut a, "y");
    assert!(a.store.projects.is_empty() && a.store.entry("run1").project.is_none());
    assert_eq!(a.view, View::List);
}

/// Done projects are never listed; one is reached from a session of its own, and `t` reopens it.
#[test]
fn a_done_project_is_hidden_and_reached_through_its_session() {
    let mut a = app();
    let (next, pid) = a.store.add_project("Finished", "", 1);
    a.store = next.with_project(&pid, |p| p.status = crate::store::ProjectStatus::Done).with_entry("old1", |e| e.project = Some(pid.clone()));
    a.rebuild(live());
    assert!(!a.rows().contains(&Row::Project(pid.clone())));
    press(&mut a, "/");
    press(&mut a, "finished");
    assert_eq!(a.search_hits().iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), vec!["old1"], "search finds a done project's sessions by its name");
    code(&mut a, KeyCode::Enter);
    assert!(screen(&a, 160, 30).join("\n").contains("project: Finished (done)"));
    press(&mut a, "P");
    assert_eq!(a.view, View::Project(pid.clone()));
    press(&mut a, "P");
    assert_eq!((&a.view, a.back.len()), (&View::Project(pid.clone()), 3), "already there: P is not a key of the project view");
    press(&mut a, "t");
    assert_eq!(a.store.projects[&pid].status, crate::store::ProjectStatus::Active);
    assert!(a.popup.is_none(), "reopening offers nothing");
    for _ in 0..3 {
        code(&mut a, KeyCode::Esc);
    }
    assert!(a.view == View::List && a.rows().contains(&Row::Project(pid)), "active again, so listed again");
    // A session in no project says so.
    a.view = View::Detail("run2".into());
    press(&mut a, "P");
    assert!(a.view == View::Detail("run2".into()) && a.message.contains("not in a project"), "{}", a.message);
}

#[test]
fn summary_job_result_is_stored() {
    let mut a = app();
    a.busy.insert("run1".into(), "summarizing…".into());
    a.jobs_tx.send(JobDone::Summary { id: "run1".into(), result: Ok("What: x\nState: y\nNext: z".into()) }).unwrap();
    a.jobs_tx.send(JobDone::Summary { id: "run2".into(), result: Err(ActionError("boom".into())) }).unwrap();
    assert!(a.poll_jobs());
    assert_eq!(a.store.entry("run1").summary, "What: x\nState: y\nNext: z");
    assert!(a.busy.is_empty());
    assert!(a.message.contains("boom"));
    assert!(!a.poll_jobs());
}

#[test]
fn mouse_clicks_map_to_actions() {
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    let mut a = app();
    let mut term = Terminal::new(TestBackend::new(200, 30)).unwrap();
    let mut hits = Vec::new();
    term.draw(|f| hits = crate::ui::draw(f, &a)).unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    for want in ["Unassigned", "Storage quotas", "[park]", "[resume]", "[open]", "💤", "Z to park"] {
        assert!(screen.contains(want), "screen lacks {want}");
    }
    let click = |a: &mut App, hits: &crate::ui::Hits, pred: &dyn Fn(&crate::ui::Click) -> bool| {
        let (r, _) = hits.iter().find(|(_, c)| pred(c)).expect("hit");
        keys::mouse(a, MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: r.x, row: r.y, modifiers: KeyModifiers::NONE }, hits);
    };
    click(&mut a, &hits, &|c| matches!(c, crate::ui::Click::Park(id) if id == "run1"));
    assert!(matches!(a.popup, Some(Popup::Confirm(..))));
    a.popup = None;
    click(&mut a, &hits, &|c| matches!(c, crate::ui::Click::Details(id) if id == "run2"));
    assert_eq!(a.view, View::Detail("run2".into()));
    term.draw(|f| hits = crate::ui::draw(f, &a)).unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    assert!(screen.contains("At a glance") && screen.contains("Asked:") && screen.contains("AI handoff card"));
    a.go_back();
    let fresh = hits_after(&mut term, &a);
    click(&mut a, &fresh, &|c| matches!(c, crate::ui::Click::ParkRecommended));
    assert!(matches!(a.popup, Some(Popup::Confirm(Confirm::Park(_), _))));
}

fn hits_after(term: &mut ratatui::Terminal<ratatui::backend::TestBackend>, a: &App) -> crate::ui::Hits {
    let mut hits = Vec::new();
    term.draw(|f| hits = crate::ui::draw(f, a)).unwrap();
    hits
}

#[test]
fn every_view_and_popup_renders() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    let mut a = app();
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    let (next, pid) = a.store.add_project("Storage", "goal", 1);
    a.store = next.with_entry("run1", |e| e.project = Some(pid.clone()));
    a.rebuild(live());
    for view in [View::List, View::Search, View::Detail("run1".into()), View::Detail("missing".into()), View::Project(pid.clone()), View::Project("missing".into())] {
        a.view = view;
        term.draw(|f| {
            crate::ui::draw(f, &a);
        })
        .unwrap();
    }
    for p in [Popup::Help, Popup::Confirm(Confirm::DeleteProject("x".into()), "sure?".into()), Popup::Input(Purpose::Aim("x".into()), "Aim: ".into(), "t".into())] {
        a.popup = Some(p);
        term.draw(|f| {
            crate::ui::draw(f, &a);
        })
        .unwrap();
    }
    a.popup = None;
    a.open_picker("run2");
    term.draw(|f| {
        crate::ui::draw(f, &a);
    })
    .unwrap();
    let mut tiny = Terminal::new(TestBackend::new(30, 6)).unwrap();
    tiny.draw(|f| {
        crate::ui::draw(f, &a);
    })
    .unwrap();
}


fn wait_jobs(a: &mut App) {
    for _ in 0..100 {
        a.poll_jobs();
        if a.busy.is_empty() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("jobs did not finish: {:?}", a.busy);
}

#[test]
fn park_stops_a_real_process_and_writes_card() {
    let mut a = app();
    let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = child.id() as i32;
    let mut l = live();
    l[0].3.pid = pid;
    a.rebuild(l);
    a.table = [(pid, crate::procs::real(pid, 1))].into_iter().collect();
    a.config.cards.on_park = true; // off by default
    a.ask_park("run1");
    assert!(matches!(&a.popup, Some(Popup::Confirm(_, msg)) if msg.contains("A handoff card is written afterwards.")));
    a.popup = None;
    a.park(&["run1".to_string()]);
    assert!(a.store.entry("run1").parked, "recorded before the stop");
    assert_eq!(a.store.entry("run1").title, "Storage quotas");
    wait_jobs(&mut a);
    let _ = child.wait();
    assert!(!crate::procs::alive(pid));
    assert_eq!(a.store.entry("run1").summary, "What: fixture\nState: done\nNext: ship", "fake claude -p output stored");
}

#[test]
fn park_with_fresh_card_skips_summary() {
    let mut a = app();
    let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = child.id() as i32;
    a.store = a.store.with_entry("run1", |e| {
        e.summary = "old card".into();
        e.summary_at = 10_000;
    });
    let mut l = live();
    l[0].3.pid = pid;
    a.rebuild(l);
    a.table = [(pid, crate::procs::real(pid, 1))].into_iter().collect();
    (a.config.cards.on_park, a.config.cards.on_open) = (true, true); // automatic cards turned on
    a.park(&["run1".to_string()]);
    wait_jobs(&mut a);
    let _ = child.wait();
    assert_eq!(a.store.entry("run1").summary, "old card");
    assert!(a.message.starts_with("parked"), "{}", a.message);
    assert!(a.session("run1").unwrap().summary_fresh(), "parking is not conversation: the card stays fresh");
    a.go(View::Detail("run1".into()));
    assert!(a.busy.is_empty(), "so opening it later does not spend tokens again");
}

#[test]
fn summarize_and_resume_with_fake_claude() {
    let mut a = app();
    a.summarize("run2");
    a.summarize("run2"); // second press while busy is ignored
    wait_jobs(&mut a);
    assert!(a.store.entry("run2").summary.starts_with("What: fixture"));
    a.term = app_in(Kind::Rex).term;
    a.store = a.store.with_entry("prk1", |e| e.cwd = tmp());
    a.rebuild(live());
    a.resume("prk1");
    assert_eq!(a.message, "resumed 'Parked doc' in a new Rex window");
    assert!(!a.store.entry("prk1").parked);
    a.resume("run1");
    assert!(a.message.contains("already running"));
}

#[test]
fn notes_through_the_editor() {
    let mut a = app();
    a.finish_external(External::SessionNote("run1".into()));
    assert_eq!((a.store.entry("run1").note.as_str(), a.message.as_str()), ("edited by test", "notes saved"));
    let (next, pid) = a.store.add_project("P", "g", 1);
    a.store = next;
    a.finish_external(External::ProjectNotes(pid.clone()));
    assert_eq!(a.store.projects[&pid].notes, "edited by test");
    a.finish_external(External::SessionNote("missing".into()));
}

#[test]
fn refresh_reads_the_claude_home() {
    let mut a = app();
    a.refresh();
    assert!(a.index.sessions.contains_key("fixture"));
    assert!(a.session("fixture").is_some_and(|s| s.state() == State::Past));
    assert_eq!(a.session("fixture").unwrap().facts.first_ask, "Fixture storage work");
}


#[test]
fn close_parked_marks_done_greyed_at_bottom() {
    let mut a = app();
    a.sel = 3; // prk1
    press(&mut a, "c");
    let Some(Popup::Confirm(Confirm::Close(ids), msg)) = &a.popup else { panic!("confirm") };
    assert_eq!(ids, &vec!["prk1".to_string()]);
    assert!(!msg.contains("Rex pane"), "not running: nothing to stop");
    press(&mut a, "y");
    assert!(a.store.entry("prk1").closed && !a.store.entry("prk1").parked);
    assert_eq!(a.session("prk1").unwrap().state(), State::Closed);
    assert_eq!(a.rows().last(), Some(&Row::Session("prk1".into())), "closed sorts last in its group");
    a.sel = a.rows().iter().position(|r| *r == Row::Session("prk1".into())).unwrap();
    press(&mut a, "c");
    assert!(a.message.contains("already closed"));
    // resuming a closed session clears the flag
    a.term = app_in(Kind::Rex).term;
    a.store = a.store.with_entry("prk1", |e| e.cwd = tmp());
    a.rebuild(live());
    a.resume("prk1");
    assert!(a.message.starts_with("resumed") && !a.store.entry("prk1").closed, "{}", a.message);
}

#[test]
fn close_refusals() {
    let mut a = app();
    a.sel = 2; // run2 busy
    press(&mut a, "c");
    assert!(a.message.contains("busy") && a.popup.is_none());
}

/// Close run1 from its confirm dialog: (what the dialog said, the result message).
fn confirm_close(a: &mut App, child: &mut std::process::Child) -> (String, String) {
    a.ask_close("run1");
    let Some(Popup::Confirm(what, msg)) = a.popup.take() else { panic!("confirm") };
    a.confirmed(what);
    assert!(a.store.entry("run1").closed, "recorded before the stop");
    wait_jobs(a);
    let _ = child.wait();
    assert!(!crate::procs::alive(child.id() as i32), "the session is stopped either way");
    (msg, a.message.clone())
}

/// For tmux and Rex alike.
#[test]
fn close_closes_a_pane_that_was_just_claude_and_leaves_a_shell_pane_open() {
    for (kind, name) in [(Kind::Tmux, "tmux"), (Kind::Rex, "Rex")] {
        // The pane's own program is the session (as when focal resumed it into a new window).
        let mut a = app_in(kind);
        let mut child = real_run1(&mut a);
        let pid = child.id() as i32;
        a.table = [(pid, crate::procs::real(pid, 1))].into_iter().collect(); // launched by the terminal, not by a shell
        let (tmux_pane, rex_pane) = own_pane(pid);
        let (asked, done) = confirm_close(&mut a, &mut child);
        assert!(asked.contains(&format!("It stops the session and closes its {name} pane. ")), "{asked}");
        assert_eq!(done, format!("closed: stopped 1 processes and closed its {name} pane"));
        let closing = if kind == Kind::Tmux { format!("tmux kill-pane -t {tmux_pane}") } else { format!("rex block close {rex_pane}") };
        assert!(calls().contains(&closing), "missing: {closing}");
        // Started by hand from a shell: the shell's pane ("%7" / "block:host") hosts it.
        let mut a = app_in(kind);
        let mut child = real_run1(&mut a);
        let (asked, done) = confirm_close(&mut a, &mut child);
        assert!(asked.contains(&format!("It stops the session; its {name} shell pane stays open. ")), "{asked}");
        assert_eq!(done, format!("closed: stopped 1 processes; its {name} shell pane stays open"));
    }
    // No test closes a shell's pane, so in the whole log neither fake was ever asked to.
    let shell_panes = ["tmux kill-pane -t %7", "rex block close block:host"];
    assert!(!calls().iter().any(|c| shell_panes.contains(&c.as_str())), "a shell pane was closed");
}

#[test]
fn project_done_offers_to_close_its_sessions() {
    let mut a = app();
    let (next, pid) = a.store.add_project("Storage", "", 1);
    a.store = next.with_entry("run1", |e| e.project = Some(pid.clone())).with_entry("prk1", |e| e.project = Some(pid.clone()));
    a.rebuild(live());
    a.go(View::Project(pid.clone()));
    press(&mut a, "t"); // active -> done: offer
    let Some(Popup::Confirm(Confirm::Close(ids), msg)) = &a.popup else { panic!("offer") };
    let mut ids = ids.clone();
    ids.sort();
    assert_eq!(ids, vec!["prk1".to_string(), "run1".to_string()]);
    assert!(msg.contains("'Storage' is done") && !msg.contains("pane"), "a plain terminal has no panes to speak of: {msg}");
    press(&mut a, "n");
    for (kind, name) in [(Kind::Tmux, "tmux"), (Kind::Rex, "Rex")] {
        a.term = app_in(kind).term;
        a.offer_close_project(&pid);
        let Some(Popup::Confirm(_, msg)) = a.popup.take() else { panic!("offer") };
        assert!(msg.ends_with(&format!(" A {name} pane that only ran a session is closed; shell panes stay open.")), "{msg}");
    }
    assert!(!a.store.entry("prk1").closed, "declining closes nothing");
}

#[test]
fn closed_rows_render_greyed_with_buttons() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    let mut a = app();
    a.store = a.store.with_entry("prk1", |e| e.closed = true);
    a.rebuild(live());
    let mut term = Terminal::new(TestBackend::new(140, 20)).unwrap();
    term.draw(|f| {
        crate::ui::draw(f, &a);
    })
    .unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    for want in ["✓ closed", "[close]", "1 closed"] {
        assert!(screen.contains(want), "screen lacks {want}");
    }
}


#[test]
fn open_jumps_to_running_pane_or_resumes() {
    let mut a = app_in(Kind::Rex);
    let mut child = real_run1(&mut a);
    a.sel = 1; // run1
    press(&mut a, "o");
    assert!(a.message.starts_with("jumped to"), "{}", a.message);
    assert!(calls().contains(&"rex block focus block:host".to_string()));
    // a running session whose pane can't be found says so
    a.table.clear();
    press(&mut a, "o");
    assert!(a.message.contains("no Rex pane found"), "{}", a.message);
    // a background agent has no pane: say how to reach it
    let mut bg = live();
    bg[0].3.kind = "bg".into();
    a.rebuild(bg);
    a.open("run1");
    assert!(a.message.contains("claude agents"), "{}", a.message);
    // not running: open resumes it
    a.store = a.store.with_entry("prk1", |e| e.cwd = std::env::temp_dir().to_string_lossy().to_string());
    a.rebuild(live());
    a.open("prk1");
    assert!(a.message.starts_with("resumed"), "{}", a.message);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn opening_details_writes_a_missing_card() {
    let mut a = app();
    a.config.cards.on_open = true; // off by default
    a.go(View::Detail("run2".into()));
    assert!(a.busy.contains_key("run2"), "card generation started on open");
    wait_jobs(&mut a);
    assert!(a.store.entry("run2").summary.starts_with("What: fixture"));
    a.go_back();
    a.go(View::Detail("run2".into()));
    assert!(!a.busy.contains_key("run2"), "fresh card is not rewritten");
}


#[test]
fn header_is_ordered_and_fits_every_width() {
    let mut a = app();
    a.memory = (Some(30), Some(4800));
    let texts = |segs: &[crate::ui::Seg]| segs.iter().map(|s| s.text.trim().to_string()).collect::<Vec<_>>();
    let (left, right) = crate::ui::header_segments(&a, 200);
    assert_eq!(texts(&left), vec!["focal", "● 2 running  ⏸ 1 parked", "💤 1 idle ≥4h · Z to park · frees 100M"]);
    assert_eq!(texts(&right), vec!["Claude 200M │ Mac free 30% │ swap 4.7G"]);
    assert!(left[2].click.is_some(), "the suggestion chip is clickable");
    assert_eq!(right[0].style.bg, Some(ratatui::style::Color::Indexed(136)), "tight memory shows yellow");
    for width in [200usize, 120, 100, 80, 60, 40] {
        let (l, r) = crate::ui::header_segments(&a, width);
        let used: usize = l.iter().chain(r.iter()).map(|s| ratatui::text::Span::raw(s.text.as_str()).width()).sum::<usize>() + l.len() + r.len();
        assert!(used <= width + 1 || width <= 40, "width {width}: {used}");
        assert_eq!(l[0].text.trim(), "focal", "brand always first");
    }
    let (l, r) = crate::ui::header_segments(&a, 80);
    assert_eq!(texts(&l)[1], "●2 ⏸1", "narrow: compact counts, zero closed hidden");
    assert!(!r.is_empty(), "memory kept at 80 columns");
    let (_, r) = crate::ui::header_segments(&a, 65);
    assert_eq!(texts(&r), vec!["free 30% · swap 4.7G"], "65 columns: tiny memory form kept");
    a.store = Store::default();
    a.rebuild(Vec::new());
    let (l, _) = crate::ui::header_segments(&a, 200);
    assert_eq!(texts(&l)[1], "● 0 running", "no sessions: running count still shown, nothing else");
}


// ---------- review fixes: stale confirm, failed save, two windows, card settings ----------

#[test]
fn confirm_rechecks_and_skips_sessions_that_changed() {
    // The dialog was open for a long time. On `y`, processes are re-read; the test Claude home
    // has no live sessions, so "run1" is no longer running and must not be touched.
    let mut a = app();
    let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = child.id() as i32;
    let mut l = live();
    l[0].3.pid = pid;
    a.rebuild(l);
    a.table = [(pid, crate::procs::real(pid, 1))].into_iter().collect();
    a.refresh_on_confirm = true;
    a.sel = 1;
    press(&mut a, "p");
    assert!(matches!(a.popup, Some(Popup::Confirm(Confirm::Park(_), _))));
    press(&mut a, "y");
    assert!(a.message.contains("skipped 1"), "{}", a.message);
    assert!(!a.store.entry("run1").parked && a.busy.is_empty());
    assert!(crate::procs::same(pid, crate::procs::start_of(pid).unwrap()), "the process was not signalled");
    // Close re-checks too: the session is no longer running, so it is only marked done.
    a.confirmed(Confirm::Close(vec!["run1".into()]));
    assert!(a.store.entry("run1").closed && a.busy.is_empty(), "marked done, nothing to stop");
    assert!(crate::procs::same(pid, crate::procs::start_of(pid).unwrap()), "and still nothing was signalled");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_failed_save_never_stops_the_session() {
    // The store cannot be written (its folder is a file). Park and close must leave the process running.
    let mut a = app();
    let blocker = crate::test_support::env().join(format!("blocker-{}", std::process::id()));
    std::fs::write(&blocker, "x").unwrap();
    a.store_path = blocker.join("store.json");
    let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = child.id() as i32;
    let mut l = live();
    l[0].3.pid = pid;
    a.rebuild(l);
    a.table = [(pid, crate::procs::real(pid, 1))].into_iter().collect();
    a.park(&["run1".to_string()]);
    assert!(a.message.starts_with("✗ not saved"), "{}", a.message);
    assert!(a.busy.is_empty() && !a.store.entry("run1").parked);
    a.close(&["run1".to_string()]);
    assert!(a.message.starts_with("✗ not saved") && a.busy.is_empty());
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(crate::procs::same(pid, crate::procs::start_of(pid).unwrap()), "still running");
    // Other edits report the failure instead of pretending.
    a.assign("run1", None);
    assert!(a.message.starts_with("✗ not saved"));
    a.submit_input(Purpose::NewProjectGoal("P".into(), Some("run1".into())), String::new());
    assert!(a.store.projects.is_empty() && a.store.entry("run1").project.is_none(), "no dangling project link");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn two_windows_do_not_lose_each_others_edits() {
    // Window B was opened before A saved. B's save must keep A's change.
    let mut a = app();
    let mut b = app();
    b.store_path = a.store_path.clone();
    assert!(a.update(|st| st.with_entry("run1", |e| e.note = "from A".into())));
    assert!(b.update(|st| st.with_entry("run1", |e| e.aim = "from B".into())));
    assert_eq!((b.store.entry("run1").note.as_str(), b.store.entry("run1").aim.as_str()), ("from A", "from B"));
    let on_disk = Store::load(&a.store_path).unwrap();
    assert_eq!(on_disk.entry("run1").note, "from A");
    // A sees B's edit at its next refresh, and its own next save keeps it.
    a.refresh();
    assert_eq!(a.store.entry("run1").aim, "from B");
    assert!(a.update(|st| st.with_entry("run2", |e| e.note = "more".into())));
    assert_eq!(Store::load(&a.store_path).unwrap().entry("run1").aim, "from B");
    // A project deleted in the other window: its sessions show as Unassigned instead of vanishing.
    a.rebuild(live());
    let (with_p, pid) = a.store.add_project("Gone soon", "", 1);
    a.store = with_p.with_entry("run1", |e| e.project = Some(pid.clone()));
    a.store.projects.clear();
    a.rebuild(live());
    assert!(a.rows().contains(&Row::Session("run1".into())), "dangling project id falls back to Unassigned");
    assert_eq!(a.group_of(a.session("run1").unwrap()), UNASSIGNED);
}

fn park_real(a: &mut App) -> std::process::Child {
    let child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = child.id() as i32;
    let mut l = live();
    l[0].3.pid = pid;
    a.rebuild(l);
    a.table = [(pid, crate::procs::real(pid, 1))].into_iter().collect();
    a.park(&["run1".to_string()]);
    child
}

#[test]
fn cards_can_be_turned_off() {
    let mut a = app();
    a.config.cards.enabled = false;
    a.go(View::Detail("run2".into()));
    assert!(a.busy.is_empty(), "no card on open");
    press(&mut a, "s");
    assert!(a.message.contains("turned off") && a.busy.is_empty());
    a.go_back();
    let mut child = park_real(&mut a);
    wait_jobs(&mut a);
    let _ = child.wait();
    assert!(a.store.entry("run1").parked && a.store.entry("run1").summary.is_empty(), "parked without calling a model");
}

/// What the screen shows, row by row.
fn screen(a: &App, width: u16, height: u16) -> Vec<String> {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    term.draw(|f| {
        crate::ui::draw(f, a);
    })
    .unwrap();
    let cells: Vec<&str> = term.backend().buffer().content.iter().map(|c| c.symbol()).collect();
    cells.chunks(width as usize).map(|row| row.concat()).collect()
}

/// A project without a goal ends its row at the status (or at "(done)"), not at a separator.
#[test]
fn a_project_row_without_a_goal_has_no_dangling_separator() {
    let mut a = app();
    let (next, pid) = a.store.add_project("Old thing", "  ", 1);
    a.store = next.with_entry("run1", |e| e.project = Some(pid.clone()));
    a.rebuild(live());
    let row = |a: &App| screen(a, 120, 20).into_iter().find(|r| r.contains("Old thing")).unwrap().trim_end().to_string();
    assert!(row(&a).ends_with(") · active"), "{}", row(&a));
    a.store = a.store.with_project(&pid, |p| p.status = crate::store::ProjectStatus::Done);
    a.rebuild(live());
    assert!(row(&a).contains("Old thing (done)") && row(&a).ends_with(')'), "{}", row(&a));
    a.store = a.store.with_project(&pid, |p| p.goal = "ship it\nlater".into());
    assert!(row(&a).ends_with(") · ship it"), "a goal still follows its separator: {}", row(&a));
}

/// A new install never spends tokens unasked: no card on open, none on park, until `s`.
#[test]
fn by_default_a_card_is_written_only_when_asked() {
    let mut a = app();
    assert_eq!(a.config.cards, crate::config::Cards::default(), "the test starts from the defaults");
    a.ask_park("run1");
    assert!(matches!(&a.popup, Some(Popup::Confirm(_, msg)) if !msg.contains("card")), "the confirm promises no card");
    a.popup = None;
    let mut child = park_real(&mut a);
    wait_jobs(&mut a);
    let _ = child.wait();
    assert!(a.store.entry("run1").parked && a.store.entry("run1").summary.is_empty(), "parked without calling a model");
    a.go(View::Detail("run2".into()));
    assert!(a.busy.is_empty() && a.store.entry("run2").summary.is_empty(), "opening details calls no model");
    // The details say how to get a card, next to the free "At a glance" block.
    let text = screen(&a, 200, 40).join("\n");
    assert!(text.contains("At a glance") && text.contains("(none yet: press s to write one."), "{text}");
    assert!(text.contains("set on_open or on_park under [cards] in the settings file"), "{text}");
    press(&mut a, "s"); // on demand
    wait_jobs(&mut a);
    assert!(a.store.entry("run2").summary.starts_with("What: fixture"));
}

/// The warning has a row of its own, shown only for an unreadable format.
#[test]
fn an_unreadable_session_format_is_warned_about_and_no_message_replaces_it() {
    let mut a = app();
    let warned = |a: &App| screen(a, 160, 12).iter().position(|row| row.contains("focal doctor"));
    assert_eq!(warned(&a), None, "sessions that can all be read");
    a.health = discover::Health { files: 5, alive: 2, matched: 1, unreadable: 0 };
    assert_eq!(warned(&a), None, "dead and reused pids are normal");
    a.health = discover::Health { files: 5, alive: 3, matched: 1, unreadable: 2 };
    for message in ["parked: stopped 3 processes", "notes saved", ""] {
        a.message = message.into();
        let rows = screen(&a, 160, 12);
        assert!(rows[1].contains("2 running session(s) cannot be shown; run `focal doctor`: Claude Code's session files have a format focal does not understand"), "{rows:#?}");
        assert!(rows[10].contains(message), "the message line is still there: {rows:#?}");
    }
    for view in [View::Search, View::Detail("run1".into())] {
        a.view = view;
        assert_eq!(warned(&a), Some(1), "in every view");
    }
}

/// At the caller: a failed edit saves nothing and says where the text is.
#[test]
fn a_failed_note_edit_saves_nothing_and_reports_the_kept_file() {
    let mut a = app();
    a.store = a.store.with_entry("run1", |e| e.note = "the old note".into());
    let before = a.store.clone();
    a.save_note(Err(ActionError("your text is kept in /tmp/x.md (not saved: the editor exited with an error)".into())), "notes saved", |st, note| st.with_entry("run1", |e| e.note = note));
    assert_eq!(a.message, "✗ your text is kept in /tmp/x.md (not saved: the editor exited with an error)");
    assert_eq!(a.store, before);
    assert!(!a.store_path.exists(), "nothing was written");
}

/// The edit went well but the table cannot be saved: the typed text must survive.
#[test]
fn a_note_that_cannot_be_saved_is_kept_in_its_file() {
    let mut a = app();
    let blocker = crate::test_support::env().join(format!("note-blocker-{}", std::process::id()));
    std::fs::write(&blocker, "x").unwrap();
    a.store_path = blocker.join("store.json"); // its folder is a file: nothing can be saved
    a.finish_external(External::SessionNote("run1".into()));
    assert!(a.store.entry("run1").note.is_empty(), "not saved");
    let rest = a.message.strip_prefix("✗ your text is kept in ").unwrap_or_else(|| panic!("{}", a.message));
    let (file, why) = rest.split_once(" (not saved: ").unwrap();
    assert!(why.len() > 5 && !why.contains('✗'), "the save's own reason: {why}");
    assert!(std::fs::read_to_string(file).unwrap().starts_with("edited by test\n"), "what was typed is still there");
    std::fs::remove_file(file).unwrap();
    // A save that works removes the working file: nothing of this process is left in the folder.
    let mut ok = app();
    ok.finish_external(External::SessionNote("run2".into()));
    assert_eq!((ok.store.entry("run2").note.as_str(), ok.message.as_str()), ("edited by test", "notes saved"));
}

#[test]
fn cards_are_written_one_at_a_time_and_can_use_another_program() {
    let mut a = app();
    a.config.cards.command = Some("sleep 0.4; echo card-from-local-model".into());
    assert_eq!(a.config.cards.max_parallel, 1);
    a.summarize("run1");
    a.summarize("run2");
    a.summarize("old1");
    assert!(a.message.contains("with sleep"), "{}", a.message);
    let states: Vec<&str> = ["run1", "run2", "old1"].iter().map(|id| a.busy[*id].as_str()).collect();
    assert_eq!(states, vec!["summarizing…", "card queued…", "card queued…"], "one runs, the rest wait");
    wait_jobs(&mut a);
    for id in ["run1", "run2", "old1"] {
        assert_eq!(a.store.entry(id).summary, "card-from-local-model");
    }
    // With two allowed, two start at once.
    a.config.cards.max_parallel = 2;
    a.store = Store::default();
    a.rebuild(live());
    a.summarize("run1");
    a.summarize("run2");
    assert_eq!((a.busy["run1"].as_str(), a.busy["run2"].as_str()), ("summarizing…", "summarizing…"));
    wait_jobs(&mut a);
}

#[test]
fn confirm_names_the_child_processes() {
    let mut a = app_in(Kind::Rex);
    let named = |pid, ppid, name: &str| crate::procs::Proc { name: name.into(), ..crate::procs::proc(pid, ppid, 1) };
    a.table = [named(9_000_001, 1, "claude"), named(11, 9_000_001, "node"), named(12, 9_000_001, "node"), named(13, 9_000_001, "vite")].into_iter().map(|p| (p.pid, p)).collect();
    a.sel = 1;
    press(&mut a, "p");
    let Some(Popup::Confirm(_, msg)) = &a.popup else { panic!("confirm") };
    assert!(msg.contains("It also stops its child processes: node ×2, vite."), "{msg}");
    a.popup = None;
    press(&mut a, "c");
    let Some(Popup::Confirm(_, msg)) = &a.popup else { panic!("confirm") };
    assert!(msg.contains("node ×2, vite") && msg.contains("It stops the session. "), "{msg}");
    assert!(!msg.contains("pane"), "no pane hosts it, so none is promised: {msg}");
}

/// The message line would cut the command off, so the screen leaves and prints it.
#[test]
fn plain_resume_leaves_the_screen_with_the_command_and_changes_nothing() {
    let mut a = app_in(Kind::Plain);
    parked(&mut a, "plain-r1");
    let before = a.store.clone();
    let command = format!("cd -- {} && {} --resume plain-r1", tmp(), actions::claude_bin());
    let line = format!("{RUN_THIS}{command}");
    // r, and o (open on a stopped session is a resume).
    for key in ["r", "o"] {
        a.view = View::Detail("plain-r1".into());
        (a.quit, a.run_this) = (false, None);
        press(&mut a, key);
        assert_eq!((a.quit, a.run_this.as_deref(), a.message.as_str()), (true, Some(command.as_str()), line.as_str()), "key {key}");
    }
    // A session that is running, or whose folder is gone, has no command: the screen stays.
    (a.quit, a.run_this) = (false, None);
    a.resume("run1");
    assert!(!a.quit && a.run_this.is_none() && a.message.contains("already running"), "{}", a.message);
    assert_eq!(a.store, before, "nothing was started, so nothing is recorded");
    assert!(!a.store_path.exists() && starts("plain-r1") == 0, "nothing saved, nothing run");
}

#[test]
fn plain_open_says_where_it_is_and_close_has_no_pane_to_close() {
    let mut a = app_in(Kind::Plain);
    let mut child = real_run1(&mut a);
    let pid = child.id() as i32;
    a.open("run1");
    assert!(a.message.contains(&format!("is running (pid {pid}")) && a.message.contains("from inside tmux or Rex"), "{}", a.message);
    assert!(crate::procs::alive(pid), "open only tells");
    a.ask_close("run1");
    let Some(Popup::Confirm(_, msg)) = &a.popup else { panic!("confirm") };
    assert!(msg.contains("It stops the session. ") && !msg.contains("pane"), "{msg}");
    a.close(&["run1".to_string()]);
    wait_jobs(&mut a);
    let _ = child.wait();
    assert!(!crate::procs::alive(pid));
    assert_eq!(a.message, "closed: stopped 1 processes (no pane to close in this terminal)");
}

#[test]
fn tmux_resume_open_and_close() {
    let mut a = app_in(Kind::Tmux);
    parked(&mut a, "tmux-r1");
    a.resume("tmux-r1");
    assert_eq!(a.message, "resumed 'Title tmux-r1' in a new tmux window");
    let want = format!("tmux new-window -n Title tmux-r1 -c {} -- {} --resume tmux-r1", tmp(), actions::claude_bin());
    assert!(calls().contains(&want), "missing: {want}");
    assert!(!a.store.entry("tmux-r1").parked);
    // A running session: open switches the client to its pane; close kills that pane.
    let mut child = real_run1(&mut a);
    a.open("run1");
    assert_eq!(a.message, "jumped to 'Storage quotas'");
    assert!(calls().contains(&"tmux switch-client -t %7".to_string()));
    assert!(!a.quit && a.run_this.is_none(), "only a plain terminal leaves the screen to resume");
    let (asked, done) = confirm_close(&mut a, &mut child);
    assert!(asked.contains("It stops the session; its tmux shell pane stays open."), "{asked}");
    assert_eq!(done, "closed: stopped 1 processes; its tmux shell pane stays open");
    // focal's own pane is never the answer, even when it is the one hosting the process.
    let mut own = app_in(Kind::Tmux);
    own.term.own = Some("%7".into());
    let mut child = real_run1(&mut own);
    own.open("run1");
    assert!(own.message.contains("no tmux pane found"), "{}", own.message);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_second_resume_is_refused_until_the_window_passes() {
    let mut a = app_in(Kind::Rex);
    parked(&mut a, "dbl-1");
    a.resume("dbl-1");
    assert!(a.message.starts_with("resumed 'Title dbl-1' in a new Rex window"), "{}", a.message);
    a.resume("dbl-1"); // r again, or a double click
    assert!(a.message.starts_with("✗ 'Title dbl-1' was resumed") && a.message.contains("try again in"), "{}", a.message);
    // Another focal (its own App, as `focal resume` is) sharing the table is refused as well.
    let mut b = app_in(Kind::Tmux);
    b.store_path = a.store_path.clone();
    b.store = Store::load(&b.store_path).unwrap();
    b.rebuild(live());
    b.resume("dbl-1");
    assert!(b.message.contains("was resumed"), "{}", b.message);
    assert_eq!(starts("dbl-1"), 1, "one Claude was started");
    // Once the window has passed it is allowed again.
    a.update(|st| st.with_entry("dbl-1", |e| e.resumed_at -= RESUME_GUARD_SECS));
    a.resume("dbl-1");
    assert!(a.message.starts_with("resumed"), "{}", a.message);
    assert_eq!(starts("dbl-1"), 2);
    // Parking or closing it ends the window: it was seen and stopped on purpose.
    a.close(&["dbl-1".to_string()]);
    assert_eq!(a.store.entry("dbl-1").resumed_at, 0);
    a.resume("dbl-1");
    assert!(a.message.starts_with("resumed"), "{}", a.message);
}

#[test]
fn a_failed_resume_starts_nothing_and_can_be_retried_at_once() {
    let mut a = app_in(Kind::Tmux);
    parked(&mut a, "fail-1");
    a.store = a.store.with_entry("fail-1", |e| e.aim = "FAILME".into()); // the fake tmux refuses this name
    a.rebuild(live());
    a.resume("fail-1");
    assert!(a.message.starts_with('✗') && a.message.contains("no window for you"), "{}", a.message);
    let e = a.store.entry("fail-1");
    assert!(e.parked && e.resumed_at == 0, "still parked, and not held back");
    a.update(|st| st.with_entry("fail-1", |e| e.aim = "Fixed".into()));
    a.resume("fail-1");
    assert_eq!(a.message, "resumed 'Fixed' in a new tmux window");
    // If the claim cannot be saved, nothing is started.
    parked(&mut a, "nosave-r1");
    let blocker = crate::test_support::env().join("resume-blocker");
    std::fs::write(&blocker, "x").unwrap();
    a.store_path = blocker.join("store.json");
    a.resume("nosave-r1");
    assert!(a.message.starts_with("✗ not saved"), "{}", a.message);
    assert_eq!(starts("nosave-r1"), 0);
}

#[test]
fn a_failed_resume_gives_back_only_its_own_claim() {
    // A's terminal command hangs past the window; B claims and starts the session; then A fails.
    let mut a = app_in(Kind::Rex);
    parked(&mut a, "claim-1");
    let (mine, theirs) = (1_000, 1_031);
    a.update(|st| st.with_entry("claim-1", |e| e.resumed_at = theirs));
    a.release_claim("claim-1", mine);
    assert_eq!(a.store.entry("claim-1").resumed_at, theirs, "B's claim stands, so a third resume is still refused");
    a.release_claim("claim-1", theirs);
    assert_eq!(a.store.entry("claim-1").resumed_at, 0);
    a.release_claim("never-seen", 5);
    assert!(!a.store.sessions.contains_key("never-seen"));
}

#[test]
fn tmux_without_a_known_own_pane_closes_and_switches_to_nothing() {
    let mut a = app_in(Kind::Tmux);
    a.term.own = None; // forced `kind = "tmux"` outside tmux, or TMUX_PANE stripped
    let mut child = real_run1(&mut a);
    let pid = child.id() as i32;
    a.open("run1");
    assert!(a.message.contains(&format!("is running (pid {pid}")), "{}", a.message);
    a.ask_close("run1");
    let Some(Popup::Confirm(_, msg)) = &a.popup else { panic!("confirm") };
    assert!(!msg.contains("pane"), "{msg}");
    a.close(&["run1".to_string()]);
    wait_jobs(&mut a);
    let _ = child.wait();
    assert_eq!(a.message, "closed: stopped 1 processes (no pane to close in this terminal)");
    // A new window needs no own pane.
    parked(&mut a, "blind-r1");
    a.resume("blind-r1");
    assert_eq!(a.message, "resumed 'Title blind-r1' in a new tmux window");
}

// ---------- features that were removed ----------

/// A closed session leaves the list by itself; search still reaches it and it can be resumed.
#[test]
fn a_closed_session_stays_listed_for_seven_days_then_is_search_only() {
    const DAY: i64 = 86_400;
    let mut a = app_in(Kind::Rex);
    a.now = 1_800_000_000;
    for (id, days) in [("cls6", 6), ("cls8", 8)] {
        let closed_at = a.now - days * DAY;
        a.store = a.store.with_entry(id, |e| {
            e.closed = true;
            e.closed_at = closed_at;
            e.title = format!("Closed {days} days ago");
            e.cwd = tmp();
        });
    }
    a.rebuild(live());
    assert_eq!(a.rows().last(), Some(&Row::Session("cls6".into())), "greyed at the bottom of its group for 7 days");
    assert!(!a.rows().contains(&Row::Session("cls8".into())), "after 7 days it is not listed");
    // The header and the group line count what is shown, not every session ever closed.
    let counts = |a: &App| crate::ui::header_segments(a, 200).0[1].text.trim().to_string();
    assert_eq!(counts(&a), "● 2 running  ⏸ 1 parked  ✓ 1 closed");
    let text = screen(&a, 200, 20).join("\n");
    assert!(text.contains("(2 running, 1 parked, 1 closed, ") && text.contains("Closed 6 days ago") && !text.contains("Closed 8 days ago"), "{text}");
    // The rule is the age alone: one second short of 7 days is listed, 7 days is not.
    a.now += DAY - 1;
    assert!(a.rows().contains(&Row::Session("cls6".into())));
    a.now += 1;
    assert!(!a.rows().contains(&Row::Session("cls6".into())));
    assert_eq!(counts(&a), "● 2 running  ⏸ 1 parked", "nothing closed is shown, so none is counted");
    // Search still finds it, as closed, and it can be resumed from there.
    press(&mut a, "/");
    press(&mut a, "closed 8 days");
    assert_eq!(a.search_hits().iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), vec!["cls8"]);
    assert_eq!(a.session("cls8").unwrap().status(), "closed");
    code(&mut a, KeyCode::Enter);
    assert_eq!(a.view, View::Detail("cls8".into()));
    press(&mut a, "r");
    assert_eq!(a.message, "resumed 'Closed 8 days ago' in a new Rex window");
    assert!(!a.store.entry("cls8").closed && starts("cls8") == 1);
}

/// The 7 days run from the session's last activity: one closed long ago, then resumed by hand
/// (which records nothing) and worked on, must not vanish the moment it exits.
#[test]
fn the_seven_days_count_from_the_last_activity_not_only_from_the_close() {
    const DAY: i64 = 86_400;
    let mut a = app();
    a.now = 1_800_000_000;
    let closed_at = a.now - 10 * DAY;
    a.store = a.store.with_entry("old1", |e| (e.closed, e.closed_at) = (true, closed_at));
    a.rebuild(live());
    assert!(!a.rows().contains(&Row::Session("old1".into())), "closed 10 days ago, untouched since");
    a.index.sessions.get_mut("old1").unwrap().facts.last_ts = a.now - DAY;
    a.rebuild(live());
    assert!(a.rows().contains(&Row::Session("old1".into())), "worked on yesterday: listed, still marked closed");
    list_agrees_with_the_counts(&a);
    a.now += 6 * DAY;
    assert!(!a.rows().contains(&Row::Session("old1".into())), "7 days after that work it leaves the list");
}

/// Every running or parked session is in the list, and the header and the 💤 suggestion count
/// exactly what the list shows (no group folded).
fn list_agrees_with_the_counts(a: &App) {
    let shown: Vec<&Session> = a.rows().iter().filter_map(|r| if let Row::Session(id) = r { a.session(id) } else { None }).collect();
    for s in a.sessions.iter().filter(|s| matches!(s.state(), State::Running | State::Parked)) {
        assert!(shown.iter().any(|x| x.id == s.id), "{} is {} but not listed (as `focal ls` lists it)", s.id, s.status());
    }
    let n = |st: State| shown.iter().filter(|s| s.state() == st).count();
    let want: Vec<String> = [("●", State::Running, "running"), ("⏸", State::Parked, "parked"), ("✓", State::Closed, "closed")]
        .iter()
        .filter(|(_, st, _)| n(*st) > 0 || *st == State::Running)
        .map(|(icon, st, label)| format!("{icon} {} {label}", n(*st)))
        .collect();
    assert_eq!(crate::ui::header_segments(a, 200).0[1].text.trim(), want.join("  "));
    assert!(a.recommended().iter().all(|r| shown.iter().any(|x| x.id == r.id)), "only listed sessions are suggested for parking");
}

/// A done project never hides a session that is running or parked.
#[test]
fn a_done_project_stays_listed_until_none_of_its_sessions_is() {
    let mut a = app();
    a.now = now();
    let (next, active) = a.store.add_project("Active one", "", 1);
    let (next, pid) = next.add_project("Wrapping up", "ship it", 2);
    a.store = next.with_entry("run2", |e| e.project = Some(pid.clone())).with_entry("prk1", |e| e.project = Some(pid.clone()));
    a.rebuild(live());
    // Marked done while run2 is busy; the offer to close the rest is declined.
    a.go(View::Project(pid.clone()));
    press(&mut a, "t");
    assert!(matches!(&a.popup, Some(Popup::Confirm(Confirm::Close(ids), msg)) if ids == &vec!["prk1".to_string()] && msg.contains("1 still working")));
    press(&mut a, "n");
    code(&mut a, KeyCode::Esc);
    let group = |a: &App| screen(a, 160, 20).into_iter().find(|row| row.contains("Wrapping up")).unwrap_or_default();
    // Still listed, marked done, after the active projects and before Unassigned.
    assert_eq!(a.rows(), vec![Row::Project(active.clone()), Row::Project(pid.clone()), Row::Session("run2".into()), Row::Session("prk1".into()), Row::Project(UNASSIGNED.into()), Row::Session("run1".into())]);
    assert!(group(&a).trim_end().starts_with("▾ Wrapping up (done) (1 running, 1 parked, 0 past · 100M) · ship it"), "{}", group(&a));
    list_agrees_with_the_counts(&a);
    // t on the listed done project makes it active again, and back: nothing is stranded.
    a.sel = 1;
    code(&mut a, KeyCode::Enter);
    press(&mut a, "t");
    assert!(a.store.projects[&pid].status == crate::store::ProjectStatus::Active && a.popup.is_none());
    press(&mut a, "t");
    press(&mut a, "n");
    code(&mut a, KeyCode::Esc);
    assert_eq!((a.store.projects[&pid].status, &a.view), (crate::store::ProjectStatus::Done, &View::List));
    // run2 ends: the parked one alone keeps the group listed.
    a.rebuild(vec![live().remove(0)]);
    assert_eq!(a.rows()[1..3], [Row::Project(pid.clone()), Row::Session("prk1".into())]);
    list_agrees_with_the_counts(&a);
    // Closed: listed (greyed) for 7 days more, and counted; then the group leaves the list.
    a.close(&["prk1".to_string()]);
    a.now = now();
    assert_eq!(a.rows()[1..3], [Row::Project(pid.clone()), Row::Session("prk1".into())]);
    assert!(group(&a).contains("(0 running, 0 parked, 1 closed, 1 past"), "{}", group(&a));
    list_agrees_with_the_counts(&a);
    a.now += CLOSED_SHOWN_SECS + 5;
    assert_eq!(a.rows(), vec![Row::Project(active), Row::Project(UNASSIGNED.into()), Row::Session("run1".into())], "empty of listed sessions: gone");
    list_agrees_with_the_counts(&a);
    // Search and P still reach it.
    a.go(View::Detail("prk1".into()));
    press(&mut a, "P");
    assert_eq!(a.view, View::Project(pid));
}

/// Keys removed in the pruning are not bound any more: nothing changes and nothing starts.
#[test]
fn keys_removed_in_the_pruning_do_nothing() {
    let mut a = app_in(Kind::Rex);
    parked(&mut a, "nokey-1");
    let (next, shared) = a.store.add_project("Shared", "", 1);
    let (next, done) = next.add_project("Finished", "", 2);
    // nokey-1 has a suggestion (the folder of Shared's member); a done project and a closed session exist.
    a.store = next
        .with_project(&done, |p| p.status = crate::store::ProjectStatus::Done)
        .with_entry("mate", |e| (e.parked, e.cwd, e.project) = (true, tmp(), Some(shared.clone())))
        .with_entry("fin", |e| (e.parked, e.project) = (true, Some(done.clone())))
        .with_entry("shut", |e| (e.closed, e.closed_at) = (true, 18_000));
    a.rebuild(live());
    assert!(a.rows().contains(&Row::Session("shut".into())));
    let on = a.rows().iter().position(|r| *r == Row::Session("nokey-1".into())).unwrap();
    for (view, sel) in [(View::List, on), (View::Detail("nokey-1".into()), 0), (View::Project(shared.clone()), 0)] {
        for key in "LAbFDH".chars() {
            (a.view, a.sel) = (view.clone(), sel);
            let before = (a.store.clone(), a.rows(), a.collapsed.clone());
            press(&mut a, key.encode_utf8(&mut [0; 4]));
            assert!(a.popup.is_none() && a.external.is_none() && a.busy.is_empty() && !a.quit, "{key} in {view:?} started something");
            assert_eq!((a.store.clone(), a.rows(), a.collapsed.clone()), before, "{key} in {view:?} changed something");
            assert_eq!((&a.view, a.message.as_str()), (&view, ""), "{key} in {view:?}");
        }
    }
    assert!(!a.store_path.exists() && starts("nokey-1") == 0 && starts("mate") == 0, "nothing saved, nothing resumed");
}
