//! The terminal focal runs in. One small interface for three kinds: where a resumed session
//! opens (`open_new`), and how the pane hosting a running one is found, focused and closed.
//! Rex and tmux can do all four; in any other terminal (plain) focal says what to run instead.
//! Nothing here goes through a shell: every value is passed as one argument.

use crate::actions::{run_detached, ActionError};
use std::collections::HashSet;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// All the questions one action asks a terminal get this long together. They are asked on the
/// screen's thread, so a terminal command that hangs must not freeze the screen.
const QUERY_LIMIT: Duration = Duration::from_secs(2);

/// Valid values of the `terminal.kind` setting.
pub const KINDS: [&str; 4] = ["auto", "tmux", "rex", "plain"];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Rex,
    Tmux,
    Plain,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Term {
    pub kind: Kind,
    /// focal's own pane (`REX_BLOCK` / `TMUX_PANE`): never found, focused or closed.
    pub own: Option<String>,
}

/// What a command prints, or None if it cannot be run or has not finished by `deadline` (it is
/// then killed). No answer always means "no pane found", which leaves every pane alone.
fn stdout_of(args: &[&str], deadline: Instant) -> Option<Vec<u8>> {
    let mut child = Command::new(args[0]).args(&args[1..]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut pipe = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = pipe.read_to_end(&mut out);
        let _ = tx.send(out);
    });
    let out = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok();
    if out.is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    out
}

impl Term {
    /// `setting` is `terminal.kind`. With "auto": tmux when `TMUX` is set (it is the inner layer
    /// even inside a Rex pane), else Rex when `REX_BLOCK` is set, else plain. Empty counts as unset.
    pub fn detect(setting: &str, get: impl Fn(&str) -> Option<String>) -> Term {
        let var = |k: &str| get(k).filter(|v| !v.is_empty());
        let kind = match setting {
            "tmux" => Kind::Tmux,
            "rex" => Kind::Rex,
            "plain" => Kind::Plain,
            _ if var("TMUX").is_some() => Kind::Tmux,
            _ if var("REX_BLOCK").is_some() => Kind::Rex,
            _ => Kind::Plain,
        };
        let own = match kind {
            Kind::Tmux => var("TMUX_PANE"),
            Kind::Rex => var("REX_BLOCK"),
            Kind::Plain => None,
        };
        Term { kind, own }
    }

    /// "Rex" or "tmux" for messages; None where there are no panes to open, find or close.
    pub fn name(&self) -> Option<&'static str> {
        match self.kind {
            Kind::Rex => Some("Rex"),
            Kind::Tmux => Some("tmux"),
            Kind::Plain => None,
        }
    }

    /// As `name`, but only when focal may find, focus and close panes. In tmux that needs
    /// `TMUX_PANE`: without it focal cannot tell which pane is its own, so it touches none.
    pub fn panes(&self) -> Option<&'static str> {
        self.name().filter(|_| self.kind != Kind::Tmux || self.own.is_some())
    }

    /// The terminal's CLI (FOCAL_REX / FOCAL_TMUX override; tests point them at fakes).
    pub fn cli(&self) -> String {
        let (var, default) = if self.kind == Kind::Rex { ("FOCAL_REX", "rex") } else { ("FOCAL_TMUX", "tmux") };
        std::env::var(var).unwrap_or_else(|_| default.into())
    }

    /// The command that runs `command` in a new window in `cwd`, named `label`. None in a plain
    /// terminal, which has no window to open.
    pub fn open_new(&self, cwd: &str, label: &str, command: &[String]) -> Option<Vec<String>> {
        let mut args = vec![self.cli()];
        match self.kind {
            Kind::Plain => return None,
            // No --interactive: loading ~/.zshrc in the new pane can wrap or block the command
            // (seen with shell integrations); the Claude path is already absolute.
            Kind::Rex => args.extend(["run", "--cwd", cwd, "--label", label, "--"].map(String::from)),
            Kind::Tmux => {
                args.extend(["new-window".into(), "-n".into(), tmux_literal(label)]);
                if !cwd.is_empty() {
                    args.extend(["-c".into(), tmux_literal(cwd)]);
                }
                args.push("--".into());
            }
        }
        args.extend(command.iter().cloned());
        Some(args)
    }

    /// The pane hosting a process: the one whose launched process is among the process's
    /// `ancestors` (itself included). Never focal's own pane.
    pub fn find(&self, ancestors: &HashSet<i32>) -> Option<String> {
        self.host(ancestors).map(|(pane, _)| pane)
    }

    /// As `find`, with the pid the pane launched: the process itself when the pane's own program
    /// is that process, a shell when it was started by hand from one.
    pub fn host(&self, ancestors: &HashSet<i32>) -> Option<(String, i32)> {
        self.panes()?;
        let (cli, deadline) = (self.cli(), Instant::now() + QUERY_LIMIT);
        let other = |id: &&str| Some(*id) != self.own.as_deref();
        match self.kind {
            Kind::Plain => None,
            Kind::Tmux => {
                let out = stdout_of(&[&cli, "list-panes", "-a", "-F", "#{pane_id} #{pane_pid}"], deadline)?;
                let text = String::from_utf8_lossy(&out);
                let mut panes = text.lines().filter_map(|l| l.split_once(' ')).filter_map(|(id, pid)| Some((id, pid.trim().parse::<i32>().ok()?)));
                panes.find(|(id, pid)| other(id) && ancestors.contains(pid)).map(|(id, pid)| (id.to_string(), pid))
            }
            Kind::Rex => {
                let json = |args: &[&str]| stdout_of(args, deadline).and_then(|o| serde_json::from_slice::<serde_json::Value>(&o).ok());
                let list = json(&[&cli, "block", "list", "--json"])?;
                let blocks = list.get("blocks")?.as_array()?;
                let launched = |id: &str| json(&[&cli, "block", "call", "process", "{}", "-b", id])?.pointer("/child/pid")?.as_i64().map(|p| p as i32);
                blocks
                    .iter()
                    .filter(|b| b.get("flavor").and_then(|f| f.as_str()).is_some_and(|f| f.ends_with("terminal.shell")))
                    .filter_map(|b| b.get("block_id").and_then(|i| i.as_str()))
                    .filter(other)
                    .find_map(|id| launched(id).filter(|pid| ancestors.contains(pid)).map(|pid| (id.to_string(), pid)))
            }
        }
    }

    fn pane_command(&self, rex: [&str; 2], tmux: [&str; 2], pane: &str) -> Result<(), ActionError> {
        if self.own.as_deref() == Some(pane) {
            return Err(ActionError("that is focal's own pane".into()));
        }
        let verb = match self.kind {
            Kind::Rex => rex,
            Kind::Tmux => tmux,
            Kind::Plain => return Err(ActionError("this terminal has no panes focal can reach".into())),
        };
        run_detached(&[self.cli(), verb[0].into(), verb[1].into(), pane.into()], "")
    }

    /// Jump to a pane. In tmux this switches the client to the pane's session, window and pane.
    pub fn focus(&self, pane: &str) -> Result<(), ActionError> {
        self.pane_command(["block", "focus"], ["switch-client", "-t"], pane)
    }

    /// Close a pane. One that is already gone (it exits with its command) counts as closed; that
    /// is recognised by each terminal's own words, so no other failure passes for it.
    pub fn close(&self, pane: &str) -> Result<(), ActionError> {
        let gone = |e: &str| match self.kind {
            Kind::Tmux => e.contains("can't find pane"),
            _ => e.contains("block target") && e.contains("not found"),
        };
        match self.pane_command(["block", "close"], ["kill-pane", "-t"], pane) {
            Err(ActionError(e)) if gone(&e) => Ok(()),
            other => other,
        }
    }
}

/// User text (a window name, a folder) as tmux will read it back unchanged. tmux expands #{...}
/// and runs #(...) there, so # is doubled, except before [ (a style, which is left alone: doubled
/// it would stay doubled). A last ; would end the tmux command; \; is a plain one.
fn tmux_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '#' && chars.peek() != Some(&'[') {
            out.push('#');
        }
    }
    if out.ends_with(';') {
        out.insert(out.len() - 1, '\\');
    }
    out
}

/// One word of a shell command line, quoted only if it needs to be (zsh expands a leading =).
fn quoted(word: &str) -> String {
    if !word.is_empty() && !word.starts_with('=') && word.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c)) {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// `cd -- <cwd> && <command>`: the line to paste into a shell where focal cannot open a window.
/// The `--` keeps a folder that starts with `-` from being read as an option.
pub fn shell_line(cwd: &str, command: &[String]) -> String {
    let command = command.iter().map(|w| quoted(w)).collect::<Vec<_>>().join(" ");
    // `cd -- -` still means "the previous folder", so a folder named just "-" is spelled "./-".
    let folder = if cwd == "-" { "./-" } else { cwd };
    if cwd.is_empty() { command } else { format!("cd -- {} && {command}", quoted(folder)) }
}

/// Where a process is, for a terminal focal cannot jump in: "pid 4242 on ttys004".
pub fn whereabouts(pid: i32) -> String {
    let tty = stdout_of(&["ps", "-o", "tty=", "-p", &pid.to_string()], Instant::now() + QUERY_LIMIT).map(|o| String::from_utf8_lossy(&o).trim().to_string());
    match tty.filter(|t| !t.is_empty() && !t.starts_with('?')) {
        Some(tty) => format!("pid {pid} on {tty}"),
        None => format!("pid {pid}"),
    }
}

#[cfg(test)]
#[path = "term_tests.rs"]
mod tests;
