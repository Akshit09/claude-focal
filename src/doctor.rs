//! `focal doctor`: can focal do its job here? One line per check, for the user or a bug report.

use crate::config::Config;
use crate::model::{clip, first_line};
use crate::procs::Table;
use crate::store::Store;
use crate::term::{Kind, Term};
use crate::{actions, discover, index, paths};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

pub const PASS: &str = "PASS";
pub const WARN: &str = "WARN";
pub const FAIL: &str = "FAIL";
pub const NOTE: &str = "NOTE";
pub type Line = (&'static str, String);

/// Everything doctor looks at, so tests can point it at a sandbox.
pub struct Places<'a> {
    pub home: &'a Path,
    pub claude: &'a str,
    pub config: &'a Path,
    pub store: &'a Path,
    pub index: &'a Path,
}

/// A command by path, or by name on PATH.
fn found(bin: &str) -> Option<String> {
    if bin.contains('/') { Path::new(bin).is_file().then(|| bin.to_string()) } else { actions::which(bin) }
}

fn claude_home(home: &Path, table: Table) -> Vec<Line> {
    if !home.exists() {
        // Claude Code installed but never run: nothing is wrong, there is just nothing to show.
        return vec![(WARN, format!("Claude Code home: {} does not exist yet (run `claude` once; if it is elsewhere, set CLAUDE_CONFIG_DIR)", home.display()))];
    }
    if std::fs::read_dir(home).is_err() {
        return vec![(FAIL, format!("Claude Code home: cannot read {} (check that it is a folder you may read)", home.display()))];
    }
    let (_, _, h) = discover::live_sessions(home, table);
    let found = format!("Claude Code home: {} ({} session files, {} transcripts)", home.display(), h.files, index::transcript_files(home).len());
    let sessions = if h.unreadable > 0 {
        (FAIL, format!("sessions: {} of the {} session files of running processes cannot be read: {}", h.unreadable, h.alive, discover::FORMAT_CHANGED))
    } else {
        (PASS, format!("sessions: {} running; {} ended; {} whose process ID now belongs to another program", h.matched, h.files - h.alive, h.alive - h.matched))
    };
    vec![(PASS, found), sessions]
}

fn claude_command(bin: &str) -> Line {
    match found(bin) {
        Some(path) => match actions::run_with_input(&[path.clone(), "--version".into()], "", Duration::from_secs(5)) {
            Ok(version) => (PASS, format!("claude command: {path} ({})", clip(first_line(&version), 40))),
            Err(e) => (WARN, format!("claude command: {path} was found but did not run, so resume and handoff cards may not work (`--version`: {e})")),
        },
        None => (FAIL, format!("claude command: `{bin}` not found, so resume and handoff cards will not work (install Claude Code, or set FOCAL_CLAUDE to its path)")),
    }
}

/// `cli` is the terminal's own command (`tmux` / `rex`), which every pane action goes through.
fn terminal(term: &Term, cli: &str) -> Line {
    let name = term.name().unwrap_or_default();
    match (term.kind, &term.own) {
        (Kind::Plain, _) => (PASS, "terminal: plain (not tmux or Rex): resume prints the command to run, open says where a session is, close stops it; no pane is opened or closed".into()),
        _ if found(cli).is_none() => (WARN, format!("terminal: {name}, but its command `{cli}` was not found, so resume, open and close will not work (install it, or set kind under [terminal] in the settings file)")),
        (Kind::Tmux, None) => (WARN, "terminal: tmux, but TMUX_PANE is not set, so focal cannot tell which pane is its own: open and close reach no pane (resume still opens a new window)".into()),
        (_, None) => (WARN, "terminal: Rex, but REX_BLOCK is not set, so focal cannot tell which pane is its own and cannot keep away from it".into()),
        (_, Some(own)) => (PASS, format!("terminal: {name} (focal's own pane: {own}): resume, open and close use its windows and panes")),
    }
}

fn settings(path: &Path) -> (Line, Config) {
    match Config::load(path) {
        Ok(c) if path.exists() => ((PASS, format!("settings: {}", path.display())), c),
        Ok(c) => ((PASS, format!("settings: defaults (no file at {}; `focal config --init` writes one)", path.display())), c),
        Err(e) => ((FAIL, format!("settings: {e} (fix it, or move the file aside to use the defaults)")), Config::default()),
    }
}

/// One of focal's own files: `problem` is why it cannot be used; it must be readable only by you.
fn own_file(what: &str, path: &Path, problem: Option<String>) -> Line {
    let mode = std::fs::metadata(path).map(|m| m.permissions().mode());
    match (problem, mode) {
        (Some(e), _) => (FAIL, format!("{what}: {e}")),
        (None, Err(_)) => (PASS, format!("{what}: none yet (it will be {})", path.display())),
        (None, Ok(m)) if m & 0o077 != 0 => (WARN, format!("{what}: {0} can be read by other users (run: chmod 600 {0})", path.display())),
        (None, Ok(_)) => (PASS, format!("{what}: {} (readable only by you)", path.display())),
    }
}

pub fn checks(at: &Places, table: Table, env: impl Fn(&str) -> Option<String>) -> Vec<Line> {
    let mut out = vec![(PASS, format!("focal {} on {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS))];
    out.extend(claude_home(at.home, table));
    out.push(claude_command(at.claude));
    let (line, config) = settings(at.config);
    let term = Term::detect(&config.terminal.kind, env);
    out.push(terminal(&term, &term.cli()));
    out.push(line);
    out.push(own_file("table", at.store, Store::load(at.store).err().map(|e| e.0)));
    out.push(own_file("cache", at.index, None));
    if cfg!(target_os = "linux") {
        out.push((NOTE, "Linux: if the system clock is stepped while sessions are running, they can show as past until focal is restarted".into()));
    }
    out
}

pub fn run() -> Result<(), String> {
    let (home, config, store, index) = (paths::claude_home(), paths::config_file(), paths::store_file(), paths::index_file());
    let at = Places { home: &home, claude: &actions::claude_bin(), config: &config, store: &store, index: &index };
    let lines = checks(&at, crate::procs::snapshot(), |k| std::env::var(k).ok());
    for (level, text) in &lines {
        println!("{level}  {text}");
    }
    outcome(&lines)
}

/// Warnings pass; any FAIL makes the command exit with 1.
pub fn outcome(lines: &[Line]) -> Result<(), String> {
    match lines.iter().filter(|l| l.0 == FAIL).count() {
        0 => Ok(()),
        n => Err(format!("doctor found {n} problem(s)")),
    }
}

#[cfg(test)]
#[path = "doctor_tests.rs"]
mod tests;
