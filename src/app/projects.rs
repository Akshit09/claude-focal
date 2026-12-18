//! Projects: the assign picker, the text inputs, and closing a finished project's sessions.

use super::{now, App, Confirm, PickItem, Popup, Purpose};
use crate::discover::{Session, State};
use crate::{actions, find};

impl App {
    pub fn open_picker(&mut self, session: &str) {
        let Some(s) = self.session(session) else { return };
        let suggested = find::suggest_project(s, &self.sessions, &self.store);
        let mut items = Vec::new();
        if let Some(p) = &suggested {
            items.push(PickItem { label: format!("★ {} (suggested)", self.store.projects[p].name), project: Some(p.clone()), new: false });
        }
        for (id, p) in &self.store.projects {
            if Some(id) != suggested.as_ref() && p.status != crate::store::ProjectStatus::Done {
                items.push(PickItem { label: p.name.clone(), project: Some(id.clone()), new: false });
            }
        }
        items.push(PickItem { label: "+ New project…".into(), project: None, new: true });
        if s.entry.project.is_some() {
            items.push(PickItem { label: "− Remove from project".into(), project: None, new: false });
        }
        self.popup = Some(Popup::Picker { session: session.to_string(), items, sel: 0, filter: String::new() });
    }

    pub fn filtered(items: &[PickItem], filter: &str) -> Vec<PickItem> {
        let f = filter.to_lowercase();
        items.iter().filter(|i| f.is_empty() || i.new || i.label.to_lowercase().contains(&f)).cloned().collect()
    }

    pub fn assign(&mut self, session: &str, project: Option<String>) {
        let name = project.as_ref().and_then(|p| self.store.projects.get(p)).map(|p| p.name.clone());
        if self.update(|st| st.with_entry(session, |e| e.project = project)) {
            self.message = match name {
                Some(n) => format!("added to {n}"),
                None => "removed from project".into(),
            };
        }
    }

    pub fn submit_input(&mut self, purpose: Purpose, text: String) {
        let text = text.trim().to_string();
        match purpose {
            Purpose::Aim(id) => {
                self.update(|st| st.with_entry(&id, |e| e.aim = text));
            }
            Purpose::NewProjectName(session) if !text.is_empty() => {
                self.popup = Some(Popup::Input(Purpose::NewProjectGoal(text, session), "Goal (optional): ".into(), String::new()));
            }
            Purpose::NewProjectGoal(name, session) => {
                let mut pid = String::new();
                let saved = self.update(|st| {
                    let (next, id) = st.add_project(&name, &text, now());
                    pid = id;
                    next
                });
                match (saved, session) {
                    (false, _) => {} // never assign a session to a project that was not saved
                    (true, Some(s)) => self.assign(&s, Some(pid)),
                    (true, None) => self.message = format!("created project {name}"),
                }
            }
            Purpose::ProjectGoal(p) => {
                self.update(|st| st.with_project(&p, |pr| pr.goal = text));
            }
            Purpose::ProjectName(p) if !text.is_empty() => {
                self.update(|st| st.with_project(&p, |pr| pr.name = text));
            }
            _ => {}
        }
    }

    /// After a project is marked done, offer to close its sessions that can be closed right now
    /// (idle or parked); busy or waiting ones are left alone and counted in the question.
    pub fn offer_close_project(&mut self, project: &str) {
        let members: Vec<&Session> = self.project_members(project).into_iter().filter(|s| matches!(s.state(), State::Running | State::Parked)).collect();
        let ids: Vec<String> = members.iter().filter(|s| actions::check_closable(s).is_ok()).map(|s| s.id.clone()).collect();
        if ids.is_empty() {
            return;
        }
        let name = self.store.projects.get(project).map(|p| p.name.clone()).unwrap_or_default();
        let left = match members.len() - ids.len() {
            0 => String::new(),
            n => format!(" ({n} still working will be left running)"),
        };
        let panes = self.term.panes().map(|t| format!(" A {t} pane that only ran a session is closed; shell panes stay open.")).unwrap_or_default();
        self.popup = Some(Popup::Confirm(Confirm::Close(ids.clone()), format!("'{name}' is done. Close its {} idle/parked session(s)?{left}{panes}", ids.len())));
    }
}
