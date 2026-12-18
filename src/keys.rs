//! Keyboard and mouse input → App actions.

use crate::app::{App, Confirm, External, Popup, Purpose, Row, View, UNASSIGNED};
use crate::ui::{Click, Hits};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

pub fn key(app: &mut App, k: KeyEvent) {
    if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
        app.quit = true;
        return;
    }
    if let Some(p) = app.popup.take() {
        popup_key(app, p, k);
        return;
    }
    if app.view == View::Search && search_key(app, k) {
        return;
    }
    app.message.clear();
    match k.code {
        KeyCode::Up | KeyCode::Char('k') => app.move_sel(-1),
        KeyCode::Down | KeyCode::Char('j') => app.move_sel(1),
        KeyCode::PageUp => page(app, -1),
        KeyCode::PageDown => page(app, 1),
        KeyCode::Enter => app.open_current(),
        KeyCode::Esc | KeyCode::Char('q') => app.go_back(),
        KeyCode::Char(' ') => {
            if let (View::List, Some(Row::Project(p))) = (&app.view, app.rows().get(app.sel).cloned()) {
                app.toggle_group(&p);
            }
        }
        KeyCode::Char('/') => {
            app.query.clear();
            app.go(View::Search);
        }
        KeyCode::Char('?') => app.popup = Some(Popup::Help),
        KeyCode::Char('g') if !matches!(app.view, View::Project(_)) => {
            app.refresh();
            app.message = "refreshed".into();
        }
        KeyCode::Char('N') => app.popup = Some(Popup::Input(Purpose::NewProjectName(None), "New project name: ".into(), String::new())),
        KeyCode::Char('Z') => {
            let project = match &app.view {
                View::Project(p) => Some(p.clone()),
                _ => None,
            };
            app.ask_park_recommended(project.as_deref());
        }
        KeyCode::Char(c) => match &app.view {
            View::Project(p) => {
                let p = p.clone();
                if !project_key(app, &p, c) {
                    session_key(app, c);
                }
            }
            _ => session_key(app, c),
        },
        _ => {}
    }
}

fn page(app: &mut App, dir: i64) {
    if let View::Detail(_) = app.view {
        app.detail_sel = 0;
        app.scroll = (app.scroll as i64 + dir * 15).max(0) as u16;
    } else {
        app.move_sel(dir * 15);
    }
}

fn session_key(app: &mut App, c: char) {
    let Some(id) = app.current_session() else {
        if "prsneacoP".contains(c) {
            app.message = "select a session first".into();
        }
        return;
    };
    match c {
        'p' => app.ask_park(&id),
        'c' => app.ask_close(&id),
        'o' => app.open(&id),
        'r' => app.resume(&id),
        's' => app.summarize(&id),
        'n' => app.external = Some(External::SessionNote(id)),
        'e' => {
            let current = app.session(&id).map(|s| if s.entry.aim.is_empty() { s.facts.title.clone() } else { s.entry.aim.clone() }).unwrap_or_default();
            app.popup = Some(Popup::Input(Purpose::Aim(id), "Aim of this session: ".into(), current));
        }
        'a' => app.open_picker(&id),
        'P' if !matches!(app.view, View::Project(_)) => match app.session(&id).map(|s| app.group_of(s).to_string()) {
            Some(p) if p != UNASSIGNED => app.go(View::Project(p)),
            _ => app.message = "this session is not in a project; press a to assign it".into(),
        },
        _ => {}
    }
}

/// Keys that act on the project itself in the project view. Returns false if not a project key.
fn project_key(app: &mut App, p: &str, c: char) -> bool {
    let Some(project) = app.store.projects.get(p).cloned() else { return false };
    let p = p.to_string();
    match c {
        'g' => app.popup = Some(Popup::Input(Purpose::ProjectGoal(p), "Goal: ".into(), project.goal)),
        'R' => app.popup = Some(Popup::Input(Purpose::ProjectName(p), "Name: ".into(), project.name)),
        't' => {
            let saved = app.update(|st| st.with_project(&p, |pr| pr.status = pr.status.toggled()));
            if saved && app.store.projects.get(&p).is_some_and(|pr| pr.status == crate::store::ProjectStatus::Done) {
                app.offer_close_project(&p);
            }
        }
        'n' => app.external = Some(External::ProjectNotes(p)),
        'X' => app.popup = Some(Popup::Confirm(Confirm::DeleteProject(p), format!("Delete project '{}'? Its sessions stay, unassigned.", project.name))),
        _ => return false,
    }
    true
}

/// Typing in search edits the query. Returns true if the key was consumed.
fn search_key(app: &mut App, k: KeyEvent) -> bool {
    match k.code {
        KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::ALT) => {
            app.query.push(c);
            app.sel = 0;
        }
        KeyCode::Backspace => {
            app.query.pop();
            app.sel = 0;
        }
        _ => return false,
    }
    true
}

fn popup_key(app: &mut App, p: Popup, k: KeyEvent) {
    match p {
        Popup::Help => {}
        Popup::Confirm(what, _) => {
            if k.code == KeyCode::Char('y') || k.code == KeyCode::Char('Y') {
                app.confirmed(what);
            } else {
                app.message = "cancelled".into();
            }
        }
        Popup::Input(purpose, prompt, mut text) => {
            match k.code {
                KeyCode::Enter => return app.submit_input(purpose, text),
                KeyCode::Esc => return app.message = "cancelled".into(),
                KeyCode::Backspace => drop(text.pop()),
                KeyCode::Char(c) => text.push(c),
                _ => {}
            }
            app.popup = Some(Popup::Input(purpose, prompt, text));
        }
        Popup::Picker { session, items, mut sel, mut filter } => {
            let shown = App::filtered(&items, &filter);
            match k.code {
                KeyCode::Esc => return,
                KeyCode::Enter => {
                    if let Some(choice) = shown.get(sel) {
                        if choice.new {
                            app.popup = Some(Popup::Input(Purpose::NewProjectName(Some(session)), "New project name: ".into(), filter));
                        } else {
                            app.assign(&session, choice.project.clone());
                        }
                    }
                    return;
                }
                KeyCode::Up => sel = sel.saturating_sub(1),
                KeyCode::Down => sel = (sel + 1).min(shown.len().saturating_sub(1)),
                KeyCode::Backspace => {
                    filter.pop();
                    sel = 0;
                }
                KeyCode::Char(c) => {
                    filter.push(c);
                    sel = 0;
                }
                _ => {}
            }
            app.popup = Some(Popup::Picker { session, items, sel, filter });
        }
    }
}

pub fn mouse(app: &mut App, m: MouseEvent, hits: &Hits) {
    match m.kind {
        MouseEventKind::ScrollUp => app.move_sel(-1),
        MouseEventKind::ScrollDown => app.move_sel(1),
        MouseEventKind::Down(MouseButton::Left) if app.popup.is_none() => {
            // Buttons are recorded after their row, so search from the end to prefer them.
            let Some((_, click)) = hits.iter().rev().find(|(r, _)| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height) else { return };
            app.message.clear();
            match click.clone() {
                Click::Select(i) => app.sel = i,
                Click::Park(id) => app.ask_park(&id),
                Click::Close(id) => app.ask_close(&id),
                Click::Open(id) => app.open(&id),
                Click::Resume(id) => app.resume(&id),
                Click::Details(id) => app.go(View::Detail(id)),
                Click::OpenProject(p) => app.go(View::Project(p)),
                Click::ToggleGroup(p) => app.toggle_group(&p),
                Click::ParkRecommended => app.ask_park_recommended(None),
                Click::Artifact(i) => {
                    app.detail_sel = i + 1;
                    app.open_current();
                }
            }
        }
        _ => {}
    }
}
