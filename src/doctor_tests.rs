use super::*;
use crate::discover::parse_proc_start;
use crate::procs::proc;
use std::fs;
use std::path::PathBuf;

const START: &str = "Thu Jan  2 03:04:05 2025";

/// Processes 100 (started at START) and 101 are running; nothing else is.
fn table() -> Table {
    let mut claude = proc(100, 1, 150);
    claude.start = parse_proc_start(START).unwrap();
    [claude, proc(101, 1, 5)].into_iter().map(|p| (p.pid, p)).collect()
}

/// A throwaway Claude home with one transcript; focal's own files would live next to it.
fn sandbox(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("focal-doctor-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("claude/sessions")).unwrap();
    fs::create_dir_all(dir.join("claude/projects/-w")).unwrap();
    fs::write(dir.join("claude/projects/-w/a.jsonl"), "{}\n").unwrap();
    dir
}

fn session_file(dir: &Path, pid: i32, start: &str) {
    let meta = serde_json::json!({"pid": pid, "sessionId": format!("s{pid}"), "procStart": start, "status": "idle"});
    fs::write(dir.join(format!("claude/sessions/{pid}.json")), meta.to_string()).unwrap();
}

fn check(dir: &Path, claude: &str, env: &'static [(&'static str, &'static str)]) -> Vec<Line> {
    crate::test_support::env(); // the fake tmux and rex commands are the terminal's own command here
    let (home, config, store, index) = (dir.join("claude"), dir.join("config.toml"), dir.join("store.json"), dir.join("index.json"));
    let at = Places { home: &home, claude, config: &config, store: &store, index: &index };
    checks(&at, table(), |k| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()))
}

/// The line of one check, by how it starts.
fn line<'a>(lines: &'a [Line], start: &str) -> (&'static str, &'a str) {
    let found = lines.iter().find(|l| l.1.starts_with(start)).unwrap_or_else(|| panic!("no line starts with '{start}' in {lines:#?}"));
    (found.0, found.1.as_str())
}

fn private(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_healthy_sandbox_passes_every_check() {
    let dir = sandbox("healthy");
    session_file(&dir, 100, START); // running
    session_file(&dir, 4242, START); // its process is gone
    session_file(&dir, 101, "Mon Jan  1 00:00:00 2026"); // its pid now belongs to another program
    let lines = check(&dir, "/bin/echo", &[]);
    assert!(lines.iter().all(|l| l.0 == PASS || l.0 == NOTE), "{lines:#?}");
    assert_eq!(outcome(&lines), Ok(()));
    assert_eq!(lines[0], (PASS, format!("focal {} on {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS)));
    assert_eq!(line(&lines, "Claude Code home").1, format!("Claude Code home: {} (3 session files, 1 transcripts)", dir.join("claude").display()));
    assert_eq!(line(&lines, "sessions").1, "sessions: 1 running; 1 ended; 1 whose process ID now belongs to another program");
    let claude = line(&lines, "claude command").1;
    assert!(claude.starts_with("claude command: /bin/echo (") && !claude.contains("not reported"), "{claude}");
    assert!(line(&lines, "terminal").1.starts_with("terminal: plain (not tmux or Rex): resume prints the command to run"));
    assert!(line(&lines, "settings").1.starts_with("settings: defaults (no file at "));
    assert!(line(&lines, "table").1.starts_with("table: none yet") && line(&lines, "cache").1.starts_with("cache: none yet"));
    assert_eq!(lines.iter().any(|l| l.0 == NOTE && l.1.contains("system clock is stepped")), cfg!(target_os = "linux"), "the Linux limit, on Linux only");
    fs::remove_dir_all(dir).ok();
}

#[test]
fn a_missing_claude_home_fails() {
    let dir = sandbox("nohome");
    // Claude Code installed but never run: a clean machine must not fail.
    fs::remove_dir_all(dir.join("claude")).unwrap();
    let lines = check(&dir, "/bin/echo", &[]);
    let (level, text) = line(&lines, "Claude Code home");
    assert!(level == WARN && text.contains("does not exist yet (run `claude` once") && text.contains("CLAUDE_CONFIG_DIR"), "{text}");
    assert!(!lines.iter().any(|l| l.1.starts_with("sessions")), "nothing to say about session files that are not there");
    assert_eq!(outcome(&lines), Ok(()));
    // It exists but cannot be read as a folder: that is a failure.
    fs::write(dir.join("claude"), "not a folder").unwrap();
    let lines = check(&dir, "/bin/echo", &[]);
    let (level, text) = line(&lines, "Claude Code home");
    assert!(level == FAIL && text.contains("cannot read"), "{text}");
    assert_eq!(outcome(&lines), Err("doctor found 1 problem(s)".into()));
    fs::remove_dir_all(dir).ok();
}

/// An unreadable start time on a running pid is a format change and fails;
/// a dead pid with the same file, or a reused pid, is normal and passes.
#[test]
fn a_changed_session_format_fails_but_dead_and_reused_pids_do_not() {
    let dir = sandbox("format");
    session_file(&dir, 100, "2025-01-02T03:04:05Z");
    session_file(&dir, 101, "Mon Jan  1 00:00:00 2026");
    let lines = check(&dir, "/bin/echo", &[]);
    let want = "sessions: 1 of the 2 session files of running processes cannot be read: Claude Code's session files have a format focal does not understand (focal may need an update)";
    assert_eq!(line(&lines, "sessions"), (FAIL, want));
    assert!(outcome(&lines).is_err());
    // The same unreadable file for a process that is gone, next to a reused pid.
    fs::rename(dir.join("claude/sessions/100.json"), dir.join("claude/sessions/4242.json")).unwrap();
    fs::write(dir.join("claude/sessions/4242.json"), r#"{"pid":4242,"sessionId":"s","procStart":"2025-01-02T03:04:05Z"}"#).unwrap();
    let lines = check(&dir, "/bin/echo", &[]);
    assert_eq!(line(&lines, "sessions"), (PASS, "sessions: 0 running; 1 ended; 1 whose process ID now belongs to another program"));
    assert_eq!(outcome(&lines), Ok(()));
    fs::remove_dir_all(dir).ok();
}

#[test]
fn a_missing_claude_command_fails_and_says_what_stops_working() {
    let dir = sandbox("noclaude");
    for missing in ["definitely-not-claude-xyz", "/no/such/claude"] {
        let lines = check(&dir, missing, &[]);
        let (level, text) = line(&lines, "claude command");
        assert!(level == FAIL && text.contains(&format!("`{missing}` not found, so resume and handoff cards will not work")), "{text}");
        assert!(outcome(&lines).is_err());
    }
    // Found on PATH by name.
    let lines = check(&dir, "sh", &[]);
    let (level, text) = line(&lines, "claude command");
    assert!(level != FAIL && text.contains("/sh "), "{text}");
    let fake = crate::test_support::env().join("fake-claude");
    let lines = check(&dir, &fake.to_string_lossy(), &[]);
    assert_eq!(line(&lines, "claude command"), (PASS, format!("claude command: {} (0.0.0 (fake Claude Code))", fake.display()).as_str()));
    // Found, but it does not run: not a pass.
    let lines = check(&dir, "/usr/bin/false", &[]);
    let (level, text) = line(&lines, "claude command");
    assert!(level == WARN && text.starts_with("claude command: /usr/bin/false was found but did not run, so resume and handoff cards may not work"), "{text}");
    assert_eq!(outcome(&lines), Ok(()));
    fs::remove_dir_all(dir).ok();
}

#[test]
fn each_kind_of_terminal_is_named() {
    let dir = sandbox("terminal");
    let terminal = |env: &'static [(&'static str, &'static str)]| {
        let lines = check(&dir, "/bin/echo", env);
        let (level, text) = line(&lines, "terminal");
        (level, text.to_string())
    };
    let (level, text) = terminal(&[("TMUX", "/tmp/tmux-1/default,1,0"), ("TMUX_PANE", "%3")]);
    assert!(level == PASS && text.starts_with("terminal: tmux (focal's own pane: %3)"), "{text}");
    let (level, text) = terminal(&[("TMUX", "/tmp/tmux-1/default,1,0")]);
    assert!(level == WARN && text.contains("TMUX_PANE is not set") && text.contains("resume still opens a new window"), "{text}");
    let (level, text) = terminal(&[("REX_BLOCK", "block:me")]);
    assert!(level == PASS && text.starts_with("terminal: Rex (focal's own pane: block:me)"), "{text}");
    assert!(terminal(&[]).1.starts_with("terminal: plain"));
    // The setting wins over the environment, here as everywhere.
    fs::write(dir.join("config.toml"), "[terminal]\nkind = \"plain\"\n").unwrap();
    assert!(terminal(&[("TMUX", "x"), ("TMUX_PANE", "%3")]).1.starts_with("terminal: plain"));
    fs::write(dir.join("config.toml"), "[terminal]\nkind = \"rex\"\n").unwrap();
    let (level, text) = terminal(&[]);
    assert!(level == WARN && text.starts_with("terminal: Rex, but REX_BLOCK is not set, so focal cannot tell which pane is its own"), "{text}");
    // The terminal's own command is missing (a kind forced by the settings, or a broken PATH).
    for (kind, name) in [(Kind::Tmux, "tmux"), (Kind::Rex, "Rex")] {
        let (level, text) = super::terminal(&Term { kind, own: Some("p1".into()) }, "no-such-terminal-command");
        assert!(level == WARN && text.starts_with(&format!("terminal: {name}, but its command `no-such-terminal-command` was not found, so resume, open and close will not work")), "{text}");
    }
    assert_eq!(super::terminal(&Term { kind: Kind::Plain, own: None }, "no-such-terminal-command").0, PASS, "a plain terminal needs no command");
    fs::remove_dir_all(dir).ok();
}

#[test]
fn settings_table_and_cache_are_checked() {
    let dir = sandbox("files");
    let (config, store, index) = (dir.join("config.toml"), dir.join("store.json"), dir.join("index.json"));
    fs::write(&config, crate::config::TEMPLATE).unwrap();
    Store::default().save(&store).unwrap();
    fs::write(&index, "{}").unwrap();
    private(&index, 0o600);
    let lines = check(&dir, "/bin/echo", &[]);
    assert_eq!(line(&lines, "settings"), (PASS, format!("settings: {}", config.display()).as_str()));
    assert_eq!(line(&lines, "table"), (PASS, format!("table: {} (readable only by you)", store.display()).as_str()));
    assert_eq!(line(&lines, "cache"), (PASS, format!("cache: {} (readable only by you)", index.display()).as_str()));
    // Readable by others: a warning with the fix, not a failure.
    private(&store, 0o644);
    private(&index, 0o640);
    let lines = check(&dir, "/bin/echo", &[]);
    assert_eq!(line(&lines, "table"), (WARN, format!("table: {0} can be read by other users (run: chmod 600 {0})", store.display()).as_str()));
    assert_eq!(line(&lines, "cache").0, WARN);
    assert_eq!(outcome(&lines), Ok(()), "warnings do not fail");
    // A mistake in the settings, and a table that is not focal's data: each fails with its reason.
    fs::write(&config, "[cards]\nenabeld = false\n").unwrap();
    fs::write(&store, "not json").unwrap();
    let lines = check(&dir, "/bin/echo", &[]);
    let (level, text) = line(&lines, "settings");
    assert!(level == FAIL && text.contains("enabeld") && text.contains("config.toml"), "{text}");
    let (level, text) = line(&lines, "table");
    assert!(level == FAIL && text.contains("is not valid focal data"), "{text}");
    assert_eq!(outcome(&lines), Err("doctor found 2 problem(s)".into()));
    assert!(line(&lines, "terminal").1.starts_with("terminal: plain"), "a bad settings file does not stop the other checks");
    fs::remove_dir_all(dir).ok();
}
