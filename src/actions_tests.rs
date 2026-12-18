use super::*;
use crate::config::Cards;
use crate::discover::Live;
use crate::model::{Artifact, ArtifactKind};
use crate::store::Entry;
use crate::term::Kind;

fn session(live: Option<&str>, parked: bool, cwd: &str) -> Session {
    Session {
        id: "abc".into(),
        name: String::new(),
        live: live.map(|status| Live { pid: 42, status: status.into(), kind: "interactive".into(), footprint: 0, children: 0, cwd: String::new() }),
        facts: Facts { title: "Task".into(), cwd: cwd.into(), ..Facts::default() },
        entry: Entry { parked, ..Entry::default() },
        last_active: 0,
        is_self: false,
    }
}

#[test]
fn parkable_rules() {
    assert_eq!(check_parkable(&session(Some("idle"), false, "/")), Ok(42));
    assert!(check_parkable(&session(None, true, "/")).unwrap_err().0.contains("not running"));
    assert!(check_parkable(&session(Some("busy"), false, "/")).unwrap_err().0.contains("busy"));
    assert!(check_parkable(&session(Some("waiting"), false, "/")).unwrap_err().0.contains("waiting"));
    let mut me = session(Some("idle"), false, "/");
    me.is_self = true;
    assert!(check_parkable(&me).unwrap_err().0.contains("running focal"));
}

#[test]
fn resume_commands() {
    crate::test_support::env();
    let tmp = std::env::temp_dir();
    let cwd = tmp.to_str().unwrap();
    let term = |kind| Term { kind, own: None };
    let parked = session(None, true, cwd);
    let Resume::Run(args, where_) = resume_command(&parked, &term(Kind::Rex)).unwrap() else { panic!("rex opens a window") };
    assert!(args[0].ends_with("rex"));
    assert_eq!(&args[1..6], &["run", "--cwd", cwd, "--label", "Task"]);
    assert_eq!(&args[args.len() - 2..], &["--resume", "abc"]);
    assert_eq!(where_, "in a new Rex window");
    let Resume::Run(args, where_) = resume_command(&parked, &term(Kind::Tmux)).unwrap() else { panic!("tmux opens a window") };
    assert_eq!(&args[1..6], &["new-window", "-n", "Task", "-c", cwd]);
    assert_eq!(where_, "in a new tmux window");
    // A plain terminal: nothing to run, only the line to paste.
    assert_eq!(resume_command(&parked, &term(Kind::Plain)).unwrap(), Resume::Print(format!("cd -- {cwd} && {} --resume abc", claude_bin())));
    assert!(resume_command(&session(Some("idle"), false, cwd), &term(Kind::Rex)).unwrap_err().0.contains("already running"));
    assert!(resume_command(&session(None, true, "/no/such/dir"), &term(Kind::Plain)).unwrap_err().0.contains("no longer exists"));
}

#[test]
fn stop_tree_stops_parent_and_children() {
    let mut parent = Command::new("sh").args(["-c", "sleep 60 & sleep 60 & wait"]).spawn().unwrap();
    let root = parent.id() as i32;
    sleep(Duration::from_millis(400));
    // Build the table from ps so this works on Linux too.
    let ps = Command::new("ps").args(["-axo", "pid=,ppid="]).output().unwrap();
    let table: Table = String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace().map(|x| x.parse::<i32>().ok());
            let (pid, ppid) = (it.next()??, it.next()??);
            Some((pid, procs::real(pid, ppid)))
        })
        .collect();
    let kids = procs::descendants(&table, root);
    assert_eq!(kids.len(), 2, "two sleeps");
    assert_eq!(stop_tree(&table, root), 3);
    let _ = parent.wait();
    sleep(Duration::from_millis(300));
    assert!(kids.iter().all(|k| !procs::alive(*k)), "children must be gone");
}

#[test]
fn digest_and_summary_args() {
    let f = Facts {
        title: "Storage".into(),
        first_ask: "fix quotas".into(),
        recent_asks: vec!["add tests".into()],
        last_reply: "done".into(),
        artifacts: vec![Artifact { kind: ArtifactKind::PullRequest, target: "u".into(), label: "PR #1 created · r".into() }],
        ..Facts::default()
    };
    let d = digest(&f, "/w");
    for want in ["Title: Storage", "Folder: /w", "Started with: fix quotas", "  - add tests", "  - PR #1 created · r", "Claude's last reply: done"] {
        assert!(d.contains(want), "missing {want} in {d}");
    }
    assert!(!d.contains("Git branch"), "empty fields are left out");
    let args = summary_args("haiku");
    assert!(args.windows(2).any(|w| w == ["--model", "haiku"]));
    assert!(args.contains(&"--no-session-persistence".to_string()) && args.contains(&"--strict-mcp-config".to_string()));
    assert!(summarize(&Facts::default(), "", &Cards::default()).unwrap_err().0.contains("no conversation"));
}

#[test]
fn closable_rules() {
    assert_eq!(check_closable(&session(Some("idle"), false, "/")), Ok(Some(42)));
    for status in ["waiting", "shell", "", "something-new"] {
        let e = check_closable(&session(Some(status), false, "/")).unwrap_err().0;
        assert!(e.contains("once it is idle"), "{status}: only idle sessions can be closed");
    }
    assert_eq!(check_closable(&session(None, true, "/")), Ok(None), "parked: only marked done");
    assert!(check_closable(&session(Some("busy"), false, "/")).unwrap_err().0.contains("busy"));
    let mut me = session(Some("idle"), false, "/");
    me.is_self = true;
    assert!(check_closable(&me).unwrap_err().0.contains("running focal"));
    let mut closed = session(None, false, "/");
    closed.entry.closed = true;
    assert!(check_closable(&closed).unwrap_err().0.contains("already closed"));
}

#[test]
fn which_finds_binaries() {
    assert!(which("sh").is_some_and(|p| p.starts_with('/') && p.ends_with("/sh")));
    assert_eq!(which("definitely-not-a-binary-xyz"), None);
}

#[test]
fn note_template_roundtrip() {
    let t = note_template("line one\nline two\n\n", "Title: X");
    assert!(t.contains(NOTE_MARKER) && t.ends_with("Title: X\n"));
    assert_eq!(parse_note(&t).as_deref(), Some("line one\nline two"));
    assert_eq!(parse_note(&note_template("", "ref")).as_deref(), Some(""));
    assert_eq!(parse_note("no marker at all\n\n"), None, "without the marker the reference text would be saved as the note");
}

/// The file an editor failure message says the text was kept in.
fn kept_file(message: &str) -> std::path::PathBuf {
    let rest = message.strip_prefix("your text is kept in ").unwrap_or_else(|| panic!("the kept file comes first: {message}"));
    std::path::PathBuf::from(rest.split(" (not saved: ").next().unwrap())
}

fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The working file is never created through something that is already there, and the message
/// names it first, in its short form.
#[test]
fn the_note_file_is_created_safely_and_named_briefly() {
    let dir = std::env::temp_dir().join(format!("focal-notefile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (file, target, link) = (dir.join("notes/a.md"), dir.join("victim"), dir.join("notes/link.md"));
    note_file(&file, "mine").unwrap();
    assert_eq!((mode(&file), mode(&dir.join("notes"))), (0o600, 0o700));
    assert!(note_file(&file, "again").is_err(), "an existing file is not overwritten");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
    std::fs::write(&target, "someone else's").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(note_file(&link, "through the link").is_err(), "a planted link is not followed");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "someone else's");
    std::fs::remove_dir_all(dir).ok();
    let home = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/home/nobody".into()));
    let message = kept(&home.join(".cache/focal/notes/1-2-3.md"), "the editor exited with an error");
    if home.is_absolute() && home != std::path::Path::new("/") {
        assert_eq!(message, "your text is kept in ~/.cache/focal/notes/1-2-3.md (not saved: the editor exited with an error)");
    }
    assert!(message.find("(not saved").unwrap() < 60, "the path fits an 80-column message line: {message}");
}

#[test]
fn a_failed_editor_or_a_removed_marker_saves_nothing_and_keeps_the_file() {
    // A working editor: the note is the part above the marker, and the temporary file is removed.
    let dir = std::env::temp_dir().join(format!("focal-editors-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Run through `sh <file>`: a script written a moment ago is never executed directly.
    let editor = |name: &str, body: &str| {
        let path = dir.join(name);
        std::fs::write(&path, format!("{body}\n")).unwrap();
        format!("sh {}", path.display())
    };
    let typed = r#"{ echo 'typed by me'; cat "$1"; } > "$1.new" && mv "$1.new" "$1""#;
    crate::test_support::env();
    let good = edit_note_with(&editor("good", typed), "old note", "REFERENCE").unwrap();
    assert_eq!(good.note, "typed by me\nold note");
    // Its working file is in focal's own private folder (the file itself is created 0600, see
    // the test above; this stand-in editor replaces it), and stays until the caller has saved.
    assert_eq!(good.file.parent(), Some(crate::paths::notes_dir().as_path()));
    assert_eq!(mode(&crate::paths::notes_dir()), 0o700);
    std::fs::remove_file(&good.file).unwrap();
    // Vim's :cq, a crash: the editor exits non-zero after the user typed.
    let failed = edit_note_with(&editor("cq", &format!("{typed}; exit 1")), "old note", "REFERENCE").unwrap_err().0;
    assert!(failed.ends_with("(not saved: the editor exited with an error)"), "{failed}");
    assert_eq!(mode(&kept_file(&failed)), 0o600, "a kept note is readable only by its owner, even after an editor replaced the file");
    let text = std::fs::read_to_string(kept_file(&failed)).unwrap();
    assert!(text.starts_with("typed by me\nold note\n") && text.contains(NOTE_MARKER), "{text}");
    // The marker line deleted: the reference text must not become the note.
    let unmarked = edit_note_with(&editor("nomarker", r#"echo 'my words' > "$1"; echo REFERENCE >> "$1""#), "old note", "REFERENCE").unwrap_err().0;
    assert!(unmarked.contains("(not saved: the marker line was removed"), "{unmarked}");
    assert_eq!(std::fs::read_to_string(kept_file(&unmarked)).unwrap(), "my words\nREFERENCE\n");
    assert_ne!(kept_file(&failed), kept_file(&unmarked), "a kept file is never overwritten by a later edit");
    // An editor that cannot be started: nothing was typed, so nothing is kept.
    let missing = edit_note_with("/no/such/editor", "old note", "REFERENCE").unwrap_err().0;
    assert!(missing.contains("could not run the editor `/no/such/editor`") && !missing.contains("kept in"), "{missing}");
    for message in [&failed, &unmarked] {
        let _ = std::fs::remove_file(kept_file(message));
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn run_and_open_errors() {
    assert!(run_detached(&["false".into()], "").unwrap_err().0.contains("failed"));
    assert!(run_detached(&["/no/such/bin".into()], "").unwrap_err().0.contains("could not run"));
    assert!(run_detached(&["true".into()], "").is_ok());
    assert!(open_target("/definitely/missing").unwrap_err().0.contains("not a link"));
}


#[test]
fn stop_tree_never_signals_a_reused_pid() {
    // The table says pid X started at a different time: X is now some other process. Leave it alone.
    let mut bystander = Command::new("sleep").arg("60").spawn().unwrap();
    let pid = bystander.id() as i32;
    let mut stale = procs::real(pid, 1);
    stale.start += 999;
    let table: Table = [(pid, stale)].into_iter().collect();
    assert_eq!(stop_tree(&table, pid), 0, "nothing stopped");
    assert!(procs::same(pid, procs::start_of(pid).unwrap()), "the bystander is untouched");
    // A pid missing from the table is not signalled either.
    assert_eq!(stop_tree(&Table::new(), pid), 0);
    assert!(procs::alive(pid));
    // A child whose identity changed is skipped while the real root is stopped.
    let mut root = Command::new("sleep").arg("60").spawn().unwrap();
    let rpid = root.id() as i32;
    let mut wrong_child = procs::real(pid, rpid);
    wrong_child.start += 999;
    let table: Table = [(rpid, procs::real(rpid, 1)), (pid, wrong_child)].into_iter().collect();
    assert_eq!(stop_tree(&table, rpid), 1, "only the root");
    let _ = root.wait();
    assert!(procs::alive(pid), "the mismatched child survives");
    let _ = bystander.kill();
    let _ = bystander.wait();
}

#[test]
fn child_summary_names_what_else_stops() {
    let named = |pid, ppid, name: &str| procs::Proc { name: name.into(), ..procs::proc(pid, ppid, 1) };
    let table: Table = [named(1, 0, "claude"), named(2, 1, "node"), named(3, 1, "node"), named(4, 2, "mcp-grafana"), named(5, 1, "")].into_iter().map(|p| (p.pid, p)).collect();
    assert_eq!(child_summary(&table, 1), "node ×2, ?, mcp-grafana");
    assert_eq!(child_summary(&table, 4), "");
    let many: Table = (2..12).map(|i| named(i, 1, &format!("p{i:02}"))).chain([named(1, 0, "c")]).map(|p| (p.pid, p)).collect();
    assert!(child_summary(&many, 1).ends_with(", +4 more"));
}

#[test]
fn cards_from_a_custom_command_and_timeouts() {
    crate::test_support::env();
    let facts = Facts { first_ask: "do the thing".into(), ..Facts::default() };
    let custom = Cards { command: Some("grep -c 'Started with: do the thing' | sed 's/^/saw-digest:/'".into()), ..Cards::default() };
    assert_eq!(card_command(&custom)[..2], ["sh".to_string(), "-c".to_string()]);
    assert_eq!(summarize(&facts, "/w", &custom).unwrap(), "saw-digest:1", "the digest arrives on stdin");
    assert_eq!(card_command(&Cards { model: "sonnet".into(), ..Cards::default() }).iter().filter(|a| *a == "sonnet").count(), 1);
    // Failing and silent commands are errors with a reason.
    let run = |cmd: &str, secs| run_with_input(&["sh".into(), "-c".into(), cmd.into()], "in", Duration::from_secs(secs));
    assert!(run("echo oops >&2; exit 3", 10).unwrap_err().0.contains("oops"));
    assert!(run("true", 10).unwrap_err().0.contains("no output"));
    assert!(run_with_input(&["/no/such/program".into()], "", Duration::from_secs(5)).unwrap_err().0.contains("could not run"));
    // A hung pipeline is killed as a group and reported, quickly; more output than a pipe holds is fine.
    let t = Instant::now();
    assert!(run("sleep 30 | cat", 1).unwrap_err().0.contains("timed out after 1s"));
    assert!(t.elapsed() < Duration::from_secs(8));
    assert_eq!(run("head -c 300000 /dev/zero | tr '\\0' 'x'", 10).unwrap().len(), 300_000);
}
