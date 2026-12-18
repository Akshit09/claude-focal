//! Park, close, open and resume: what the keys and the scripted commands do to a session.

use super::{now, App, Confirm, JobDone, Popup, RESUME_GUARD_SECS, RUN_THIS};
use crate::actions::{self, ActionError, Resume};
use crate::discover::Session;
use crate::procs::{self, Table};
use crate::store;
use crate::term::{self, Term};

/// Remember what is needed to show and resume a session once its process is gone. Only known
/// values are written: an empty title or folder never replaces one saved earlier.
fn keep_snapshot(e: &mut store::Entry, s: &Session) {
    for (slot, value) in [(&mut e.name, s.name.as_str()), (&mut e.cwd, s.cwd()), (&mut e.title, s.facts.title.as_str())] {
        if !value.is_empty() {
            *slot = value.to_string();
        }
    }
}

/// The pane a running session is in, and whether the session is that pane's own program (close
/// then closes the pane) or was started from a shell in it (close leaves the pane alone).
fn pane_of(term: &Term, table: &Table, pid: i32) -> Option<(String, bool)> {
    term.host(&procs::ancestors(table, pid)).map(|(pane, launched)| (pane, launched == pid))
}

/// What a close does to the session's pane, for the confirm dialog ("closes") and the result
/// ("closed"): the pane goes when it is the session's own, and stays when it is a shell's.
fn pane_note(term: &str, own: bool, closes: &str) -> String {
    if own { format!(" and {closes} its {term} pane") } else { format!("; its {term} shell pane stays open") }
}

/// "parked: stopped 3 processes" / "closed: stopped 3 processes".
fn stopped_note(done: &str, stopped: usize) -> String {
    format!("{done}: stopped {stopped} processes")
}

impl App {
    /// "It also stops: node ×6, mcp-grafana." for the confirm dialog (empty when there are none).
    fn also_stops(&self, pid: i32) -> String {
        let kids = actions::child_summary(&self.table, pid);
        if kids.is_empty() { String::new() } else { format!(" It also stops its child processes: {kids}.") }
    }

    pub fn ask_park(&mut self, id: &str) {
        let Some(s) = self.session(id) else { return };
        match actions::check_parkable(s) {
            Ok(pid) => {
                let card = if self.config.cards.enabled && self.config.cards.on_park && !s.summary_fresh() { " A handoff card is written afterwards." } else { "" };
                let msg = format!("Park '{}' and free ~{}?{}{card}", crate::ui::clipw(&s.display_name(), 40), crate::ui::mb(s.footprint()), self.also_stops(pid));
                self.popup = Some(Popup::Confirm(Confirm::Park(vec![id.to_string()]), msg));
            }
            Err(e) => self.fail(e),
        }
    }

    pub fn ask_park_recommended(&mut self, project: Option<&str>) {
        let ids: Vec<String> = self.recommended().into_iter().filter(|s| project.is_none() || s.entry.project.as_deref() == project).map(|s| s.id.clone()).collect();
        if ids.is_empty() {
            self.message = format!("nothing idle for {} or more", crate::ui::ago(self.park_after));
            return;
        }
        let total: u64 = ids.iter().filter_map(|id| self.session(id)).map(Session::footprint).sum();
        let msg = format!("Park {} idle sessions (with their child processes) and free ~{}?", ids.len(), crate::ui::mb(total));
        self.popup = Some(Popup::Confirm(Confirm::Park(ids), msg));
    }

    /// "parked 3" / "parked 2, skipped 1 (no longer idle, or not saved)".
    fn outcome(verb: &str, done: usize, asked: usize) -> String {
        match asked - done {
            0 => format!("{verb} {done} session(s)…"),
            skipped => format!("{verb} {done}, skipped {skipped} (changed since you asked, or not saved)"),
        }
    }

    pub fn park(&mut self, ids: &[String]) {
        self.stop(ids, false);
    }

    pub fn close(&mut self, ids: &[String]) {
        self.stop(ids, true);
    }

    /// Park or close the sessions that can still be parked or closed *now*. Each is recorded
    /// first, and only if that save succeeded is a running one stopped (in the background): a
    /// session whose save fails keeps running. Close also closes the pane when the pane was the
    /// session's own; a shell's pane, with its scrollback, is left open.
    fn stop(&mut self, ids: &[String], close: bool) {
        self.message.clear();
        let mut done = 0;
        for id in ids {
            let Some(s) = self.session(id).cloned() else { continue };
            let check = if close { actions::check_closable(&s) } else { actions::check_parkable(&s).map(Some) };
            let Ok(pid) = check else { continue };
            let t = now();
            let saved = self.update(|st| {
                st.with_entry(id, |e| {
                    if close {
                        e.closed = true;
                        e.closed_at = t;
                        e.parked = false;
                    } else {
                        e.parked = true;
                        e.parked_at = t;
                        e.closed = false;
                    }
                    e.resumed_at = 0;
                    keep_snapshot(e, &s);
                })
            });
            if !saved {
                continue; // the reason is in the message line; never stop what we could not record
            }
            done += 1;
            let Some(pid) = pid else { continue }; // closed while not running: only marked done
            self.busy.insert(id.clone(), if close { "closing…" } else { "parking…" }.into());
            let (tx, table, term, id) = (self.jobs_tx.clone(), self.table.clone(), self.term.clone(), id.clone());
            std::thread::spawn(move || {
                // Find the pane before stopping: afterwards the process chain is gone.
                let found = if close { pane_of(&term, &table, pid) } else { None };
                let stopped = actions::stop_tree(&table, pid);
                // Only a pane of its own, and only if we really stopped this session.
                let pane = found.as_ref().filter(|(_, own)| *own && stopped > 0).map(|(p, _)| term.close(p));
                let shell = matches!(found, Some((_, false)));
                let _ = tx.send(if close { JobDone::Closed { id, stopped, pane, shell } } else { JobDone::Parked { id, stopped } });
            });
        }
        if done > 0 || self.message.is_empty() {
            self.message = Self::outcome(if close { "closing" } else { "parking" }, done, ids.len());
        }
    }

    /// A park finished: say so, and write the handoff card if the settings ask for one.
    pub(super) fn parked(&mut self, id: &str, stopped: usize) {
        self.message = if stopped == 0 { "parked: the process had already exited".into() } else { stopped_note("parked", stopped) };
        if self.config.cards.enabled && self.config.cards.on_park && self.session(id).is_some_and(|s| !s.summary_fresh()) {
            self.queue_card(id);
        }
    }

    /// A close finished. `pane`: the result of closing its pane, if it had one of its own.
    /// `shell`: it ran in a shell's pane, which was left open.
    pub(super) fn closed(&mut self, stopped: usize, pane: Option<Result<(), ActionError>>, shell: bool) {
        let pane = match (pane, self.term.panes()) {
            (Some(Ok(())), Some(term)) => pane_note(term, true, "closed"),
            (Some(Err(e)), _) => format!("; pane not closed ({e})"),
            (None, Some(term)) if shell => pane_note(term, false, ""),
            (None, Some(term)) => format!(" (no {term} pane found)"),
            (_, None) => " (no pane to close in this terminal)".into(),
        };
        self.message = stopped_note("closed", stopped) + &pane;
    }

    /// Jump to the pane a running session is in (tmux, Rex), or say where it is (any other
    /// terminal). A session that is not running is resumed.
    pub fn open(&mut self, id: &str) {
        let Some(s) = self.session(id).cloned() else { return };
        let Some(live) = &s.live else {
            self.resume(id);
            return;
        };
        if s.is_self {
            self.message = "that is the session running focal".into();
            return;
        }
        if live.kind == "bg" {
            self.message = format!("'{}' runs as a background agent, not in a pane: open it with `claude agents`", s.display_name());
            return;
        }
        let Some(term) = self.term.panes() else {
            self.message = format!("'{}' is running ({}); focal can only jump to it from inside tmux or Rex", s.display_name(), term::whereabouts(live.pid));
            return;
        };
        match self.term.find(&procs::ancestors(&self.table, live.pid)) {
            Some(pane) => self.report(self.term.focus(&pane).map(|_| format!("jumped to '{}'", s.display_name()))),
            None => self.message = format!("✗ no {term} pane found for '{}' (is it running outside {term}?)", s.display_name()),
        }
    }

    pub fn ask_close(&mut self, id: &str) {
        let Some(s) = self.session(id) else { return };
        match actions::check_closable(s) {
            Ok(pid) => {
                let pane = match (pid.and_then(|p| pane_of(&self.term, &self.table, p)), self.term.name()) {
                    (Some((_, own)), Some(term)) => pane_note(term, own, "closes"),
                    _ => String::new(),
                };
                let what = match pid {
                    Some(pid) => format!("It stops the session{pane}.{} ", self.also_stops(pid)),
                    None => String::new(),
                };
                let msg = format!("Close '{}' as done? {what}The transcript stays searchable and resumable.", crate::ui::clipw(&s.display_name(), 40));
                self.popup = Some(Popup::Confirm(Confirm::Close(vec![id.to_string()]), msg));
            }
            Err(e) => self.fail(e),
        }
    }

    /// Reopen a session: in a new tmux or Rex window, or (plain terminal) by handing back the
    /// command to run, which starts nothing and so changes nothing.
    pub fn resume(&mut self, id: &str) {
        let Some(s) = self.session(id).cloned() else { return };
        let (args, where_) = match actions::resume_command(&s, &self.term) {
            Ok(Resume::Run(args, where_)) => (args, where_),
            Ok(Resume::Print(line)) => {
                // The message line would cut the command off: the screen leaves and prints it.
                self.message = format!("{RUN_THIS}{line}");
                self.run_this = Some(line);
                return self.quit = true;
            }
            Err(e) => return self.fail(e),
        };
        // Claim the resume in the table, under its lock, before starting anything: a second key
        // press, click or `focal resume` (another process) then sees the claim and is refused.
        let (t, mut since) = (now(), 0);
        let claimed = self.update(|st| {
            since = t - st.sessions.get(id).map_or(0, |e| e.resumed_at);
            if (0..RESUME_GUARD_SECS).contains(&since) { st.clone() } else { st.with_entry(id, |e| e.resumed_at = t) }
        });
        if !claimed {
            return; // not saved: the reason is in the message line, and nothing was started
        }
        if (0..RESUME_GUARD_SECS).contains(&since) {
            self.message = format!("✗ '{}' was resumed {since}s ago and is still starting; try again in {}s", s.display_name(), RESUME_GUARD_SECS - since);
            return;
        }
        match actions::run_detached(&args, s.cwd()) {
            Ok(()) => {
                self.message = format!("resumed '{}' {where_}", s.display_name());
                // On a failed save, update() replaces the message with the reason.
                self.update(|st| {
                    st.with_entry(id, |e| {
                        e.parked = false;
                        e.closed = false;
                    })
                });
            }
            Err(e) => {
                self.release_claim(id, t);
                self.fail(e);
            }
        }
    }

    /// A resume failed, so nothing was started: give its claim back so a retry is not held up.
    /// Only its own claim (written at `t`): if the command hung past the window, another resume
    /// may have claimed and started the session since, and that claim must stand.
    pub(super) fn release_claim(&mut self, id: &str, t: i64) {
        self.update(|st| if st.sessions.get(id).is_some_and(|e| e.resumed_at == t) { st.with_entry(id, |e| e.resumed_at = 0) } else { st.clone() });
    }
}
