//! Side effects: park (stop a session tree), resume (a new window, see term.rs), AI summary,
//! editor.

use crate::config::Cards;
use crate::discover::{Session, State};
use crate::model::{clip, count_each, Facts};
use crate::procs::{self, Table};
use crate::term::{self, Term};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const TERM_WAIT: Duration = Duration::from_secs(6);
const CHILD_WAIT: Duration = Duration::from_secs(2);

pub const SUMMARY_PROMPT: &str = "You are writing a handoff card for a parked Claude Code session so its owner can remember it at a glance. \
Using only the digest below, write plain text with exactly these three labelled lines, each one or two concrete sentences \
(names, PRs, hosts, files), no filler, no markdown:\nWhat: <what the session was working on and why>\n\
State: <what is done, what is in progress or blocked, any decision pending>\nNext: <the very next step on resume>\n\nDigest:\n";

#[derive(Debug, PartialEq)]
pub struct ActionError(pub String);

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(msg: impl Into<String>) -> Result<T, ActionError> {
    Err(ActionError(msg.into()))
}

pub fn check_parkable(s: &Session) -> Result<i32, ActionError> {
    let Some(live) = &s.live else { return err(format!("'{}' is not running", s.display_name())) };
    if s.is_self {
        return err("that is the session running focal; park it from another pane");
    }
    if live.status != "idle" {
        return err(format!("'{}' is {}; wait until it is idle", s.display_name(), live.status));
    }
    Ok(live.pid)
}

/// Close is for finished work. Returns the pid to stop, or None when the session isn't running
/// (then closing only marks it done).
pub fn check_closable(s: &Session) -> Result<Option<i32>, ActionError> {
    if s.state() == State::Closed {
        return err(format!("'{}' is already closed", s.display_name()));
    }
    let Some(live) = &s.live else { return Ok(None) };
    if s.is_self {
        return err("that is the session running focal; close it from another pane");
    }
    // Only idle: "waiting" has a prompt pending and "busy"/"shell" still have work running.
    if live.status != "idle" {
        return err(format!("'{}' is {}; close it once it is idle", s.display_name(), live.status));
    }
    Ok(Some(live.pid))
}

/// (pid, start time) pairs: a process is only ever signalled while it is still the same process.
type Target = (i32, i64);

fn wait_gone(targets: &[Target], timeout: Duration) -> Vec<Target> {
    let start = Instant::now();
    loop {
        let left: Vec<Target> = targets.iter().copied().filter(|(pid, st)| procs::same(*pid, *st)).collect();
        if left.is_empty() || start.elapsed() >= timeout {
            return left;
        }
        sleep(Duration::from_millis(150));
    }
}

fn signal_same(targets: &[Target], sig: i32) {
    for (pid, start) in targets {
        if procs::same(*pid, *start) {
            procs::signal(*pid, sig);
        }
    }
}

/// SIGTERM the session so Claude exits cleanly, then clear any children it left behind.
/// Every signal is preceded by an identity check (pid + start time from `table`), so a pid that
/// was reused since the table was read is never touched. Returns how many processes were stopped;
/// 0 means the root was no longer the same process and nothing was signalled.
pub fn stop_tree(table: &Table, root: i32) -> usize {
    let target = |pid: i32| table.get(&pid).map(|p| (pid, p.start));
    let Some(root_t) = target(root).filter(|(pid, st)| procs::same(*pid, *st)) else { return 0 };
    // Children are collected first, before they get reparented to launchd.
    let children: Vec<Target> = procs::descendants(table, root).into_iter().filter_map(target).filter(|(pid, st)| procs::same(*pid, *st)).collect();
    signal_same(&[root_t], libc::SIGTERM);
    signal_same(&wait_gone(&[root_t], TERM_WAIT), libc::SIGKILL);
    signal_same(&children, libc::SIGTERM);
    signal_same(&wait_gone(&children, CHILD_WAIT), libc::SIGKILL);
    1 + children.len()
}

/// What else stops with a session, for the confirm dialog: "node ×6, mcp-grafana, sleep".
pub fn child_summary(table: &Table, root: i32) -> String {
    let names = procs::descendants(table, root).into_iter().filter_map(|pid| table.get(&pid)).map(|p| if p.name.is_empty() { "?" } else { p.name.as_str() });
    let mut counts = count_each(names);
    counts.sort_by_key(|(n, c)| (std::cmp::Reverse(*c), *n));
    let shown: Vec<String> = counts.iter().take(6).map(|(n, c)| if *c > 1 { format!("{n} ×{c}") } else { n.to_string() }).collect();
    let more = counts.len().saturating_sub(6);
    format!("{}{}", shown.join(", "), if more > 0 { format!(", +{more} more") } else { String::new() })
}

/// The Claude CLI to run, as an absolute path when it can be found on PATH (FOCAL_CLAUDE overrides;
/// tests point it at a fake). An absolute path matters for a new pane: one started without the
/// user's interactive shell config may not have ~/.local/bin on its PATH.
pub fn claude_bin() -> String {
    if let Ok(c) = std::env::var("FOCAL_CLAUDE") {
        return c;
    }
    which("claude").unwrap_or_else(|| "claude".into())
}

pub fn which(bin: &str) -> Option<String> {
    std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths).map(|d| d.join(bin)).find(|p| p.is_file()).map(|p| p.to_string_lossy().to_string()))
}

/// How to reopen a session: a command to run and where it opens, or, in a terminal focal cannot
/// open a window in, the line for the user to run themselves.
#[derive(Debug, PartialEq)]
pub enum Resume {
    Run(Vec<String>, String),
    Print(String),
}

pub fn resume_command(s: &Session, term: &Term) -> Result<Resume, ActionError> {
    if s.state() == State::Running {
        return err(format!("'{}' is already running", s.display_name()));
    }
    let cwd = s.cwd();
    if !cwd.is_empty() && !std::path::Path::new(cwd).is_dir() {
        return err(format!("its folder no longer exists: {cwd}"));
    }
    let claude = [claude_bin(), "--resume".to_string(), s.id.clone()];
    Ok(match term.open_new(cwd, &clip(&s.display_name(), 40), &claude) {
        Some(args) => Resume::Run(args, format!("in a new {} window", term.name().unwrap_or_default())),
        None => Resume::Print(term::shell_line(cwd, &claude)),
    })
}

pub fn run_detached(args: &[String], cwd: &str) -> Result<(), ActionError> {
    let mut cmd = Command::new(&args[0]);
    cmd.args(&args[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    if !cwd.is_empty() {
        cmd.current_dir(cwd);
    }
    let out = cmd.output().map_err(|e| ActionError(format!("could not run {}: {e}", args[0])))?;
    if !out.status.success() {
        return err(format!("{} failed: {}", args[0], clip(&String::from_utf8_lossy(&out.stderr), 200)));
    }
    Ok(())
}

/// Compact digest of the transcript facts: sent to the summarizer and shown in the notes editor.
pub fn digest(f: &Facts, cwd: &str) -> String {
    let mut out = Vec::new();
    let push = |out: &mut Vec<String>, label: &str, v: &str| {
        if !v.trim().is_empty() {
            out.push(format!("{label}: {v}"));
        }
    };
    push(&mut out, "Title", &f.title);
    push(&mut out, "Folder", cwd);
    push(&mut out, "Git branch", &f.branch);
    push(&mut out, "Started with", &clip(&f.first_ask, 800));
    if !f.recent_asks.is_empty() {
        out.push("Recent requests (oldest first):".into());
        out.extend(f.recent_asks.iter().map(|a| format!("  - {}", clip(a, 300))));
    }
    if !f.artifacts.is_empty() {
        out.push("Artifacts:".into());
        out.extend(f.artifacts.iter().take(25).map(|a| format!("  - {}", a.label)));
    }
    push(&mut out, "Claude's last reply", &clip(&f.last_reply, 1200));
    out.join("\n")
}

/// A light `claude -p`: no MCP servers, no tools, not saved as a session. It is run from the temp
/// folder so no project CLAUDE.md is loaded.
pub fn summary_args(model: &str) -> Vec<String> {
    let mut args = vec![claude_bin()];
    args.extend(["-p", "--model", model, "--strict-mcp-config", "--mcp-config", r#"{"mcpServers":{}}"#, "--no-session-persistence", "--tools", ""].iter().map(|s| s.to_string()));
    args
}

/// The program that writes cards: the user's own command (through `sh -c`), or Claude.
pub fn card_command(cards: &Cards) -> Vec<String> {
    match cards.custom() {
        Some(cmd) => vec!["sh".into(), "-c".into(), cmd.to_string()],
        None => summary_args(&cards.model),
    }
}

/// Run `args`, feed `input` on stdin, and return stdout. The child is always reaped: on timeout
/// it is killed and waited for, and its output is read on another thread so a chatty program can
/// never block on a full pipe.
pub fn run_with_input(args: &[String], input: &str, timeout: Duration) -> Result<String, ActionError> {
    use std::os::unix::process::CommandExt;
    let mut child = Command::new(&args[0])
        .args(&args[1..])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0) // its own group, so a timeout can stop a whole `sh -c` pipeline
        .spawn()
        .map_err(|e| ActionError(format!("could not run {}: {e}", args[0])))?;
    let pid = child.id() as i32;
    let stdin = child.stdin.take();
    let input = input.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(input.as_bytes()); // a program that ignores stdin is fine
        }
        let _ = tx.send(child.wait_with_output());
    });
    let out = match rx.recv_timeout(timeout) {
        Ok(out) => out.map_err(|e| ActionError(e.to_string()))?,
        Err(_) => {
            procs::signal(-pid, libc::SIGKILL); // negative pid = the whole process group
            let _ = rx.recv_timeout(Duration::from_secs(5)); // reap it
            return err(format!("timed out after {}s", timeout.as_secs()));
        }
    };
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || text.is_empty() {
        let why = clip(&String::from_utf8_lossy(&out.stderr), 200);
        return err(format!("{} failed: {}", args[0], if why.is_empty() { "no output".into() } else { why }));
    }
    Ok(text)
}

pub fn summarize(f: &Facts, cwd: &str, cards: &Cards) -> Result<String, ActionError> {
    if f.first_ask.is_empty() && f.last_reply.is_empty() {
        return err("no conversation in the transcript to summarize");
    }
    let input = format!("{SUMMARY_PROMPT}{}", digest(f, cwd));
    run_with_input(&card_command(cards), &input, Duration::from_secs(cards.timeout_secs))
}

pub const NOTE_MARKER: &str = "──────── everything below this line is reference only and is not saved ────────";

pub fn note_template(note: &str, reference: &str) -> String {
    let body = if note.trim().is_empty() { String::new() } else { format!("{}\n", note.trim_end()) };
    format!("{body}\n{NOTE_MARKER}\nWrite what was going on, decisions, blockers, what to do next.\n\n{reference}\n")
}

/// The note part of an edited file. None when the marker line is gone: the notes can then no
/// longer be told from the reference text below them.
pub fn parse_note(text: &str) -> Option<String> {
    text.split_once(NOTE_MARKER).map(|(note, _)| note.trim_end().to_string())
}

/// An edited note and its working file. The caller removes the file once the note is saved, so
/// a save that fails never loses what was typed.
#[derive(Debug, PartialEq)]
pub struct Edited {
    pub note: String,
    pub file: PathBuf,
}

/// Where the typed text is and why it was not saved: the path first and short (`~/…`), so it
/// can be read in the one-row message line.
pub fn kept(file: &Path, why: &str) -> String {
    format!("your text is kept in {} (not saved: {why})", crate::paths::tilde(&file.to_string_lossy()))
}

/// Create the working file: in a folder only the user can enter, readable only by the user,
/// and never through an existing file or link (`create_new`).
pub fn note_file(path: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(text.as_bytes())
}

/// Open $VISUAL/$EDITOR (default nano) on the note and return the edited note.
pub fn edit_note(note: &str, reference: &str) -> Result<Edited, ActionError> {
    let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "nano".into());
    edit_note_with(&editor, note, reference)
}

/// When the editor fails or the marker line was removed, nothing is saved and the file is kept
/// (under a name no later edit reuses), so what was typed is never lost.
pub fn edit_note_with(editor: &str, note: &str, reference: &str) -> Result<Edited, ActionError> {
    static EDITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let n = EDITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = crate::paths::notes_dir().join(format!("{stamp}-{}-{n}.md", std::process::id()));
    note_file(&path, &note_template(note, reference)).map_err(|e| ActionError(format!("cannot write {}: {e}", path.display())))?;
    let mut parts = editor.split_whitespace();
    let status = Command::new(parts.next().unwrap_or("nano")).args(parts).arg(&path).status();
    // An editor that saves by replacing the file may have made a new one with wider permissions.
    let _ = std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    match status {
        Err(e) => {
            let _ = std::fs::remove_file(&path); // never opened: nothing typed, nothing to keep
            err(format!("could not run the editor `{editor}`: {e}"))
        }
        Ok(status) if !status.success() => err(kept(&path, "the editor exited with an error")),
        Ok(_) => match std::fs::read_to_string(&path).ok().as_deref().and_then(parse_note) {
            Some(note) => Ok(Edited { note, file: path }),
            None => err(kept(&path, "the marker line was removed, so your notes cannot be told from the reference text")),
        },
    }
}

/// Open a URL, or show a file: macOS `open` (reveals it in Finder), elsewhere `xdg-open` (its folder).
pub fn open_target(target: &str) -> Result<(), ActionError> {
    let (path, mac) = (std::path::Path::new(target), cfg!(target_os = "macos"));
    let opener = if mac { "open" } else { "xdg-open" }.to_string();
    let args = if target.starts_with("http") {
        vec![opener, target.into()]
    } else if !path.exists() {
        return err(format!("not a link or an existing file: {target}"));
    } else if mac {
        vec![opener, "-R".into(), target.into()]
    } else {
        vec![opener, path.parent().unwrap_or(path).to_string_lossy().into()]
    };
    run_detached(&args, "")
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
