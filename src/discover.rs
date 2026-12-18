//! Build one view of every session: live process info + transcript facts + the user's table.

use crate::index::Index;
use crate::model::Facts;
use crate::procs::{self, Table};
use crate::store::{Entry, Store};
use crate::transcript::days_from_civil;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub pid: i32,
    pub status: String,
    pub kind: String,
    pub footprint: u64,
    pub children: usize,
    /// Folder from the session file: known even before the first transcript line is written.
    pub cwd: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub id: String,
    pub name: String,
    pub live: Option<Live>,
    pub facts: Facts,
    pub entry: Entry,
    pub last_active: i64,
    pub is_self: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Parked,
    Closed,
    Past,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Parked => "parked",
            Self::Closed => "closed",
            Self::Past => "past",
        }
    }
}

impl Session {
    pub fn state(&self) -> State {
        match (&self.live, self.entry.closed, self.entry.parked) {
            (Some(_), _, _) => State::Running,
            (None, true, _) => State::Closed,
            (None, false, true) => State::Parked,
            (None, false, false) => State::Past,
        }
    }

    /// What Claude Code says a running session is doing (idle, busy, waiting…), else its state.
    pub fn status(&self) -> &str {
        self.live.as_ref().map_or(self.state().name(), |l| l.status.as_str())
    }

    /// What the user calls it: their aim, else Claude's title, else the auto name.
    pub fn display_name(&self) -> String {
        [&self.entry.aim, &self.facts.title, &self.entry.title, &self.name]
            .into_iter()
            .find(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| self.id.chars().take(8).collect())
    }

    pub fn cwd(&self) -> &str {
        let live = self.live.as_ref().map(|l| &l.cwd);
        [Some(&self.facts.cwd), Some(&self.entry.cwd), live].into_iter().flatten().find(|s| !s.is_empty()).map(String::as_str).unwrap_or("")
    }

    pub fn footprint(&self) -> u64 {
        self.live.as_ref().map_or(0, |l| l.footprint)
    }

    pub fn idle_secs(&self, now: i64) -> i64 {
        if self.last_active == 0 { 0 } else { (now - self.last_active).max(0) }
    }

    /// Running, not this app's own session, idle (not busy or waiting on you) for at least `threshold`.
    pub fn should_park(&self, now: i64, threshold: i64) -> bool {
        matches!(&self.live, Some(l) if l.status == "idle") && !self.is_self && self.idle_secs(now) >= threshold
    }

    /// The card is fresh if it was written after the last real message. Parking or closing does
    /// not make it stale: only new conversation does.
    pub fn summary_fresh(&self) -> bool {
        // `last_active` is deliberately not used: it also moves when focal parks or closes the
        // session. Without message timestamps there is nothing newer to compare against.
        !self.entry.summary.is_empty() && self.entry.summary_at >= self.facts.last_ts
    }
}

/// Parse Claude's `procStart` ("Thu Jan  2 03:04:05 2025", UTC) into epoch seconds.
pub fn parse_proc_start(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = s.split_whitespace().collect();
    let [_, mon, day, time, year] = parts.as_slice() else { return None };
    let m = MONTHS.iter().position(|x| x == mon)? as i64 + 1;
    let mut t = time.split(':').map(|x| x.parse::<i64>().ok());
    let (h, min, sec) = (t.next()??, t.next()??, t.next()??);
    Some(days_from_civil(year.parse().ok()?, m, day.parse().ok()?) * 86400 + h * 3600 + min * 60 + sec)
}

fn int(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// A running session: (session id, Claude's name for it, last update, process details).
pub type LiveSession = (String, String, i64, Live);

/// How Claude's session files compare with the running processes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Health {
    /// Session files found.
    pub files: usize,
    /// Of those, the ones whose pid is a running process.
    pub alive: usize,
    /// Of those, the ones that are that same process: the sessions listed as running.
    pub matched: usize,
    /// A running pid, but no start time or session id focal can read: a changed format, not a
    /// reused pid (whose start time reads fine and simply differs).
    pub unreadable: usize,
}

/// A process this much younger than the session its pid's file describes is another process.
const STALE_AFTER_SECS: i64 = 60;

pub const FORMAT_CHANGED: &str = "Claude Code's session files have a format focal does not understand (focal may need an update)";

impl Health {
    /// The one-line warning for the screen and `focal ls`. None in every normal case.
    pub fn warning(&self) -> Option<String> {
        (self.unreadable > 0).then(|| format!("{} running session(s) cannot be shown; run `focal doctor`: {FORMAT_CHANGED}", self.unreadable))
    }
}

/// Live sessions from `~/.claude/sessions/<pid>.json`, keeping only those whose pid is the same process
/// (start time matches) so a reused pid is never mistaken for a session. The table is handed
/// back with the precise memory of those sessions' trees filled in (see `procs::with_precise`).
pub fn live_sessions(claude_home: &Path, table: Table) -> (Table, Vec<LiveSession>, Health) {
    let Ok(dir) = fs::read_dir(claude_home.join("sessions")) else { return (table, Vec::new(), Health::default()) };
    let mut health = Health::default();
    let mut found: Vec<(i32, Value)> = Vec::new();
    for file in dir.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "json")) {
        health.files += 1;
        // Not JSON (yet): skipped. Claude Code rewrites these files while it runs.
        let Some(meta) = fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
        // The file is named after the pid, so one without a `pid` field still says whose it is.
        let named = || file.file_stem()?.to_str()?.parse::<i32>().ok();
        let Some(pid) = i32::try_from(int(&meta, "pid")).ok().filter(|p| *p > 0).or_else(named).filter(|p| table.contains_key(p)) else { continue };
        health.alive += 1;
        let (start, session_began) = (table[&pid].start, int(&meta, "startedAt") / 1000);
        match meta.get("procStart").and_then(Value::as_str).and_then(parse_proc_start) {
            Some(recorded) if (start - recorded).abs() > 2 => {} // a reused pid
            // No start time focal can read, but the process began well after the session did: a
            // file left behind by a crashed Claude whose pid was reused, not a changed format.
            None if session_began > 0 && start - session_began > STALE_AFTER_SECS => {}
            Some(_) if !text(&meta, "sessionId").is_empty() => {
                health.matched += 1;
                found.push((pid, meta));
            }
            _ => health.unreadable += 1,
        }
    }
    let table = procs::with_precise(table, found.iter().map(|(pid, _)| *pid));
    let kids = procs::children_map(&table);
    let live = found
        .into_iter()
        .map(|(pid, meta)| {
            let updated = int(&meta, "updatedAt").max(int(&meta, "statusUpdatedAt")) / 1000;
            let live = Live {
                pid,
                status: text(&meta, "status"),
                kind: text(&meta, "kind"),
                footprint: procs::tree_footprint(&table, pid),
                children: kids.get(&pid).map_or(0, Vec::len),
                cwd: text(&meta, "cwd"),
            };
            (text(&meta, "sessionId"), text(&meta, "name"), updated, live)
        })
        .collect();
    (table, live, health)
}

/// Every session focal knows about: live ones, ones in the user's table, and past transcripts.
pub fn world(live: Vec<LiveSession>, index: &Index, store: &Store, self_pid: i32, table: &Table) -> Vec<Session> {
    let mine = procs::ancestors(table, self_pid);
    let mut all: BTreeMap<String, Session> = BTreeMap::new();
    let blank = |id: &str| Session { id: id.to_string(), name: String::new(), live: None, facts: Facts::default(), entry: Entry::default(), last_active: 0, is_self: false };
    for (id, cached) in &index.sessions {
        let mut s = blank(id);
        s.facts = cached.facts.clone();
        s.last_active = if cached.facts.last_ts > 0 { cached.facts.last_ts } else { cached.mtime };
        all.insert(id.clone(), s);
    }
    for (id, entry) in &store.sessions {
        let s = all.entry(id.clone()).or_insert_with(|| blank(id));
        s.entry = entry.clone();
        s.last_active = s.last_active.max(entry.parked_at).max(entry.closed_at);
    }
    for (id, name, updated, live) in live {
        let s = all.entry(id.clone()).or_insert_with(|| blank(&id));
        s.is_self = mine.contains(&live.pid);
        s.name = name;
        s.last_active = s.last_active.max(updated);
        s.live = Some(live);
    }
    let mut out: Vec<Session> = all.into_values().collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.last_active));
    out
}

#[cfg(test)]
#[path = "discover_tests.rs"]
mod tests;
