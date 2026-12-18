//! What the list shows, and moving between the views.

use super::{App, Row, View, CLOSED_SHOWN_SECS, UNASSIGNED};
use crate::discover::{Session, State};
use crate::{actions, find, paths, store};

impl App {
    /// Whether the list shows a session: running and parked ones always, and a closed one (greyed,
    /// at the bottom) until 7 days have passed since it was closed or last worked on. Search finds
    /// the rest.
    pub fn listed(&self, s: &Session) -> bool {
        match s.state() {
            State::Running | State::Parked => true,
            State::Closed => self.now - s.last_active < CLOSED_SHOWN_SECS,
            State::Past => false,
        }
    }

    /// The list group a session belongs to. A project id that no longer exists (deleted in another
    /// window, or a hand-edited file) counts as Unassigned, so the session never vanishes.
    pub fn group_of<'a>(&self, s: &'a Session) -> &'a str {
        s.entry.project.as_deref().filter(|p| self.store.projects.contains_key(*p)).unwrap_or(UNASSIGNED)
    }

    /// Project groups ordered by latest activity: active projects, then done ones, Unassigned
    /// last; inside, running then parked then closed. A done project stays for as long as one of
    /// its sessions is listed, so it never hides a session that is running or parked; after that
    /// search finds its sessions, and `P` on one opens the project.
    pub fn rows(&self) -> Vec<Row> {
        let mut groups: Vec<(bool, i64, &String)> = self
            .store
            .projects
            .iter()
            .map(|(id, p)| {
                let members = || self.sessions.iter().filter(|s| s.entry.project.as_deref() == Some(id));
                (p.status == store::ProjectStatus::Done, members().map(|s| s.last_active).max().unwrap_or(p.created), id, members().any(|s| self.listed(s)))
            })
            .filter(|(done, _, _, any_listed)| !done || *any_listed)
            .map(|(done, latest, id, _)| (done, latest, id))
            .collect();
        groups.sort_by_key(|g| (g.0, std::cmp::Reverse(g.1)));
        let mut rows = Vec::new();
        let push_group = |key: &str, rows: &mut Vec<Row>| {
            let mut members: Vec<&Session> = self
                .sessions
                .iter()
                .filter(|s| self.listed(s) && self.group_of(s) == key)
                .collect();
            if key == UNASSIGNED && members.is_empty() {
                return;
            }
            members.sort_by_key(|s| (s.state() as u8, -s.last_active));
            rows.push(Row::Project(key.to_string()));
            if !self.collapsed.contains(key) {
                rows.extend(members.into_iter().map(|s| Row::Session(s.id.clone())));
            }
        };
        for (_, _, id) in groups {
            push_group(id, &mut rows);
        }
        push_group(UNASSIGNED, &mut rows);
        rows
    }

    pub fn recommended(&self) -> Vec<&Session> {
        self.sessions.iter().filter(|s| s.should_park(self.now, self.park_after) && !self.busy.contains_key(&s.id)).collect()
    }

    pub fn search_hits(&self) -> Vec<find::Hit> {
        find::search(&self.sessions, &self.store, &self.query)
    }

    /// The session the cursor is on, in whichever view is showing.
    pub fn current_session(&self) -> Option<String> {
        match &self.view {
            View::Detail(id) => Some(id.clone()),
            View::List => match self.rows().get(self.sel) {
                Some(Row::Session(id)) => Some(id.clone()),
                _ => None,
            },
            View::Search => self.search_hits().get(self.sel).map(|h| h.id.clone()),
            View::Project(p) => self.project_members(p).get(self.sel).map(|s| s.id.clone()),
        }
    }

    pub fn project_members(&self, project: &str) -> Vec<&Session> {
        let mut m: Vec<&Session> = self.sessions.iter().filter(|s| s.entry.project.as_deref() == Some(project)).collect();
        m.sort_by_key(|s| (s.state() as u8, -s.last_active));
        m
    }

    pub fn len_of_view(&self) -> usize {
        match &self.view {
            View::List => self.rows().len(),
            View::Search => self.search_hits().len(),
            View::Project(p) => self.project_members(p).len(),
            View::Detail(id) => self.session(id).map_or(0, |s| s.facts.artifacts.len()),
        }
    }

    pub fn go(&mut self, view: View) {
        if let View::Detail(id) = &view {
            let id = id.clone();
            self.auto_card(&id);
        }
        let old = std::mem::replace(&mut self.view, view);
        self.back.push(old);
        self.sel = 0;
        self.detail_sel = 0;
        self.scroll = 0;
    }

    pub fn go_back(&mut self) {
        match self.back.pop() {
            Some(v) => {
                self.view = v;
                self.sel = 0;
                self.scroll = 0;
            }
            None => self.quit = true,
        }
    }

    pub fn move_sel(&mut self, delta: i64) {
        let n = self.len_of_view() as i64;
        if let View::Detail(_) = self.view {
            // 0 = nothing selected (view at the top); k = artifact k-1.
            self.detail_sel = (self.detail_sel as i64 + delta).clamp(0, n) as usize;
        } else {
            self.sel = (self.sel as i64 + delta).clamp(0, (n - 1).max(0)) as usize;
        }
    }

    pub fn open_current(&mut self) {
        match &self.view {
            View::List => match self.rows().get(self.sel).cloned() {
                Some(Row::Project(p)) if p.is_empty() => self.toggle_group(&p),
                Some(Row::Project(p)) => self.go(View::Project(p)),
                Some(Row::Session(id)) => self.go(View::Detail(id)),
                None => {}
            },
            View::Search | View::Project(_) => {
                if let Some(id) = self.current_session() {
                    self.go(View::Detail(id));
                }
            }
            View::Detail(id) => {
                if self.detail_sel == 0 {
                    self.message = "press ↓ to pick an artifact, then ⏎ to open it".into();
                    return;
                }
                let target = self.session(id).and_then(|s| s.facts.artifacts.get(self.detail_sel - 1)).map(|a| a.target.clone());
                if let Some(t) = target {
                    self.report(actions::open_target(&t).map(|_| format!("opened {}", paths::tilde(&t))));
                }
            }
        }
    }

    pub fn toggle_group(&mut self, key: &str) {
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key.to_string());
        }
    }
}
