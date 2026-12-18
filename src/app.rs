//! Application state and behaviour (no drawing here; see ui.rs). This file holds the state and how
//! it is refreshed and saved; what the keys do with it is in the modules below.

mod cards;
mod projects;
mod sessions;
mod view;

use crate::actions::ActionError;
use crate::config::Config;
use crate::discover::{self, Session};
use crate::index::{self, Index};
use crate::indexer::{Indexer, Update};
use crate::paths;
use crate::procs::{self, Table};
use crate::store::{self, Store, StoreError};
use crate::term::Term;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};

pub const UNASSIGNED: &str = "";
/// Starts the message for a change to the table that could not be saved.
const NOT_SAVED: &str = "✗ not saved: ";
/// Starts the message that carries the command to run where focal cannot open a window.
pub const RUN_THIS: &str = "to resume it, run: ";
/// After a resume is issued, another one for the same session is refused for this long: Claude
/// needs a few seconds to start and show up as running (after which "already running" refuses),
/// and 30 s covers a slow start (a large transcript, many MCP servers) without making anyone who
/// closed the new window by mistake wait long. A resume that failed is not held back at all.
pub const RESUME_GUARD_SECS: i64 = 30;
/// A closed session stays in the list, greyed, this long after it was closed; then search only.
pub const CLOSED_SHOWN_SECS: i64 = 7 * 86_400;

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Project(String),
    Session(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum View {
    List,
    Detail(String),
    Project(String),
    Search,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    Aim(String),
    NewProjectName(Option<String>),
    NewProjectGoal(String, Option<String>),
    ProjectGoal(String),
    ProjectName(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Confirm {
    Park(Vec<String>),
    Close(Vec<String>),
    DeleteProject(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PickItem {
    pub label: String,
    pub project: Option<String>,
    pub new: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Popup {
    Confirm(Confirm, String),
    Input(Purpose, String, String),
    Picker { session: String, items: Vec<PickItem>, sel: usize, filter: String },
    Help,
}

/// Work the main loop must do outside the TUI (terminal suspended).
#[derive(Debug, Clone, PartialEq)]
pub enum External {
    SessionNote(String),
    ProjectNotes(String),
}

/// Background work that finished: a stopped session (see `App::parked`, `App::closed`) or a card.
pub enum JobDone {
    Parked { id: String, stopped: usize },
    Closed { id: String, stopped: usize, pane: Option<Result<(), ActionError>>, shell: bool },
    Summary { id: String, result: Result<String, ActionError> },
}

pub struct App {
    pub store: Store,
    pub index: Index,
    pub sessions: Vec<Session>,
    pub table: Table,
    pub memory: (Option<u8>, Option<u64>),
    /// Whether Claude's session files could be read (a format change must never look like "no sessions").
    pub health: discover::Health,
    pub view: View,
    pub back: Vec<View>,
    pub sel: usize,
    pub detail_sel: usize,
    pub scroll: u16,
    pub collapsed: HashSet<String>,
    pub popup: Option<Popup>,
    pub message: String,
    pub busy: std::collections::HashMap<String, String>,
    pub query: String,
    pub park_after: i64,
    pub config: Config,
    /// The terminal focal runs in: Rex, tmux or plain.
    pub term: Term,
    /// Where the table is saved, and the state of that file when this window last read or wrote
    /// it: if it differs, another focal window saved and its version is loaded before changing.
    pub store_path: PathBuf,
    pub store_stamp: Option<(u128, u64)>,
    /// Re-read processes when a park/close is confirmed (off only in tests with fixed sessions).
    pub refresh_on_confirm: bool,
    card_queue: VecDeque<String>,
    cards_running: usize,
    pub external: Option<External>,
    /// Set with `quit` by a resume in a plain terminal: the command the screen prints as it leaves.
    pub run_this: Option<String>,
    pub quit: bool,
    pub now: i64,
    /// The screen's background indexer. None for the plain commands, which index before acting.
    indexer: Option<Indexer>,
    jobs_tx: Sender<JobDone>,
    jobs_rx: Receiver<JobDone>,
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl App {
    /// With the default settings (tests); the binary loads the settings file first.
    #[cfg(test)]
    pub fn new(store: Store, index: Index) -> App {
        App::with_config(store, index, Config::default())
    }

    pub fn with_config(store: Store, index: Index, config: Config) -> App {
        let (jobs_tx, jobs_rx) = channel();
        let store_path = paths::store_file();
        App {
            store,
            index,
            sessions: Vec::new(),
            table: Table::new(),
            memory: (None, None),
            health: discover::Health::default(),
            view: View::List,
            back: Vec::new(),
            sel: 0,
            detail_sel: 0,
            scroll: 0,
            collapsed: HashSet::new(),
            popup: None,
            message: String::new(),
            busy: Default::default(),
            query: String::new(),
            park_after: config.park_after_secs(),
            term: Term::detect(&config.terminal.kind, |k| std::env::var(k).ok()),
            config,
            store_stamp: store::stamp(&store_path),
            store_path,
            refresh_on_confirm: true,
            card_queue: VecDeque::new(),
            cards_running: 0,
            external: None,
            run_this: None,
            quit: false,
            now: now(),
            indexer: None,
            jobs_tx,
            jobs_rx,
        }
    }

    /// Re-read processes, live sessions and changed transcripts. Cheap enough to run every few
    /// seconds: an unchanged transcript is not read and a grown one is read from where it stopped.
    /// Without a background indexer (the plain commands) the index is complete when this returns;
    /// with one (the screen) the transcripts are read off this thread and arrive in `poll_index`.
    pub fn refresh(&mut self) {
        match self.indexer.as_mut() {
            Some(indexer) => indexer.request(&self.index),
            None => {
                let (index, read) = self.index.refreshed(&index::transcript_files(&paths::claude_home()));
                if read > 0 {
                    let _ = index.save(&paths::index_file());
                }
                self.index = index;
            }
        }
        self.reload_store_if_changed();
        self.refresh_live();
    }

    /// From now on transcripts are indexed on their own thread, so drawing and keys never wait.
    pub fn index_in_background(&mut self, claude_home: PathBuf, cache: PathBuf) {
        self.indexer = Some(Indexer::start(&self.index, claude_home, cache));
        self.message = "indexing transcripts…".into();
    }

    #[cfg(test)]
    pub fn indexing(&self) -> bool {
        self.indexer.as_ref().is_some_and(|i| i.running)
    }

    #[cfg(test)]
    pub fn indexer_mut(&mut self) -> Option<&mut Indexer> {
        self.indexer.as_mut()
    }

    /// Take in what the background indexer has read so far. True if the list changed.
    pub fn poll_index(&mut self) -> bool {
        let Some(indexer) = self.indexer.as_mut() else { return false };
        let mut changed = false;
        loop {
            match indexer.updates.try_recv() {
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // The worker thread is gone. Say so once; the next refresh starts another.
                    if !indexer.stopped {
                        indexer.stopped = true;
                        indexer.running = false;
                        self.message = "✗ indexing stopped; press g to retry".into();
                    }
                    break;
                }
                Ok(Update::Read(id, entry)) => {
                    self.index.sessions.insert(id, *entry);
                    changed = true;
                }
                Ok(Update::Done(ids)) => {
                    indexer.running = false;
                    let before = self.index.sessions.len();
                    self.index.sessions.retain(|id, _| ids.binary_search(id).is_ok());
                    changed |= self.index.sessions.len() != before;
                    if std::mem::take(&mut indexer.first) && self.message.starts_with("indexing") {
                        self.message = format!("{} sessions indexed · ? for help", ids.len());
                    }
                }
            }
        }
        if changed {
            // Rows move as results arrive: keep the cursor on the row it was on, not on its number.
            let selected = if self.view == View::List { self.rows().get(self.sel).cloned() } else { None };
            let live = self.live_now();
            self.rebuild(live);
            if let Some(at) = selected.and_then(|row| self.rows().iter().position(|r| *r == row)) {
                self.sel = at;
            }
        }
        changed
    }

    /// The live sessions as last seen, to rebuild the list without re-reading processes.
    fn live_now(&self) -> Vec<discover::LiveSession> {
        self.sessions.iter().filter_map(|s| s.live.clone().map(|l| (s.id.clone(), s.name.clone(), s.last_active, l))).collect()
    }

    /// Re-read only what park/close depend on: the process table and which sessions are live.
    pub fn refresh_live(&mut self) {
        let (table, live, health) = discover::live_sessions(&paths::claude_home(), procs::snapshot());
        self.table = table;
        self.health = health;
        self.memory = procs::system_memory();
        self.now = now();
        self.rebuild(live);
    }

    /// Another focal window saved: show its version. A file that cannot be read is left alone
    /// (the next change reports the problem).
    fn reload_store_if_changed(&mut self) {
        let on_disk = store::stamp(&self.store_path);
        if on_disk != self.store_stamp {
            if let Ok(latest) = Store::load(&self.store_path) {
                self.store = latest;
                self.store_stamp = on_disk;
            }
        }
    }

    pub fn rebuild(&mut self, live: Vec<discover::LiveSession>) {
        self.sessions = discover::world(live, &self.index, &self.store, std::process::id() as i32, &self.table);
        let n = self.rows().len();
        self.sel = self.sel.min(n.saturating_sub(1));
    }

    pub fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    /// Change the table and save it. Under a lock, the change is applied to the newest version on
    /// disk (another window may have saved since), so two windows never lose each other's edits.
    /// Returns false, with the reason in the message line, if nothing was saved.
    pub fn update(&mut self, change: impl FnOnce(&Store) -> Store) -> bool {
        let result = (|| {
            let _lock = store::Lock::acquire(&self.store_path)?;
            let base = if store::stamp(&self.store_path) != self.store_stamp { Store::load(&self.store_path)? } else { self.store.clone() };
            let next = change(&base);
            next.save(&self.store_path)?;
            Ok((next, store::stamp(&self.store_path)))
        })();
        match result {
            Ok((next, stamp)) => {
                self.store = next;
                self.store_stamp = stamp;
                let live = self.live_now();
                self.rebuild(live);
                true
            }
            Err(StoreError(e)) => {
                self.message = format!("{NOT_SAVED}{e}");
                false
            }
        }
    }

    pub fn poll_jobs(&mut self) -> bool {
        let mut changed = false;
        while let Ok(done) = self.jobs_rx.try_recv() {
            changed = true;
            match done {
                JobDone::Parked { id, stopped } => {
                    self.busy.remove(&id);
                    self.parked(&id, stopped);
                }
                JobDone::Closed { id, stopped, pane, shell } => {
                    self.busy.remove(&id);
                    self.closed(stopped, pane, shell);
                }
                JobDone::Summary { id, result } => {
                    self.busy.remove(&id);
                    self.card_done(&id, result);
                }
            }
        }
        changed
    }

    /// Show a failure in the message line.
    fn fail(&mut self, why: impl std::fmt::Display) {
        self.message = format!("✗ {why}");
    }

    fn report(&mut self, r: Result<String, ActionError>) {
        match r {
            Ok(done) => self.message = done,
            Err(e) => self.fail(e),
        }
    }

    pub fn confirmed(&mut self, what: Confirm) {
        let close = matches!(what, Confirm::Close(_));
        match what {
            Confirm::Park(ids) | Confirm::Close(ids) => {
                // The dialog may have been open for a long time: look at the processes again
                // first, so a session that became busy, exited, or changed is skipped.
                if self.refresh_on_confirm {
                    self.message.clear();
                    self.refresh_live();
                }
                if close { self.close(&ids) } else { self.park(&ids) }
            }
            Confirm::DeleteProject(p) => {
                if self.update(|st| st.remove_project(&p)) {
                    self.go_back();
                    self.message = "project deleted; its sessions are now unassigned".into();
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
