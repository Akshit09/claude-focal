//! Handoff cards (written one at a time, in the background) and notes (written in the editor).

use super::{now, App, External, JobDone, NOT_SAVED};
use crate::actions::{self, ActionError};
use crate::store::Store;

impl App {
    /// A card came back from the model (or did not): save it, and start the next one waiting.
    pub(super) fn card_done(&mut self, id: &str, result: Result<String, ActionError>) {
        self.cards_running = self.cards_running.saturating_sub(1);
        match result {
            Ok(text) => {
                let t = self.now.max(now());
                if self.update(|st| st.with_entry(id, |e| (e.summary, e.summary_at) = (text, t))) {
                    self.message = "handoff card written".into();
                }
            }
            Err(e) => self.message = format!("card not written: {e}"),
        }
        self.pump_cards();
    }

    /// Ask for a card. Cards are written at most `cards.max_parallel` at a time; the rest wait.
    pub(super) fn queue_card(&mut self, id: &str) {
        if self.busy.contains_key(id) || self.card_queue.iter().any(|q| q == id) {
            return;
        }
        self.busy.insert(id.to_string(), "card queued…".into());
        self.card_queue.push_back(id.to_string());
        self.pump_cards();
    }

    pub(super) fn pump_cards(&mut self) {
        while self.cards_running < self.config.cards.max_parallel {
            let Some(id) = self.card_queue.pop_front() else { return };
            let Some(s) = self.session(&id).cloned() else {
                self.busy.remove(&id);
                continue;
            };
            self.cards_running += 1;
            self.busy.insert(id.clone(), "summarizing…".into());
            let (tx, cards) = (self.jobs_tx.clone(), self.config.cards.clone());
            std::thread::spawn(move || {
                let result = actions::summarize(&s.facts, s.cwd(), &cards);
                let _ = tx.send(JobDone::Summary { id, result });
            });
        }
    }

    /// With `cards.on_open = true`, opening a session's details writes its handoff card when it has
    /// none or new conversation has happened since. Off by default: no tokens are spent unasked.
    pub fn auto_card(&mut self, id: &str) {
        if !(self.config.cards.enabled && self.config.cards.on_open) {
            return;
        }
        let needs = self.session(id).is_some_and(|s| !s.summary_fresh() && !(s.facts.first_ask.is_empty() && s.facts.last_reply.is_empty()));
        if needs {
            self.queue_card(id);
        }
    }

    /// `s`: write or refresh the card now.
    pub fn summarize(&mut self, id: &str) {
        if !self.config.cards.enabled {
            self.message = "cards are turned off (cards.enabled = false in the config file)".into();
            return;
        }
        if self.session(id).is_none() || self.busy.contains_key(id) {
            return;
        }
        self.queue_card(id);
        self.message = format!("writing the handoff card with {}…", self.config.cards.writer());
    }

    /// Save what came back from the editor; only then is its working file removed. A failure
    /// (the editor's, or the save's) says where the typed text is; it is also printed, because
    /// the terminal is the normal one right now.
    pub(super) fn save_note(&mut self, edited: Result<actions::Edited, ActionError>, saved: &str, change: impl FnOnce(&Store, String) -> Store) {
        let problem = match edited {
            Ok(actions::Edited { note, file }) => {
                if self.update(|st| change(st, note)) {
                    let _ = std::fs::remove_file(&file);
                    return self.message = saved.into();
                }
                actions::kept(&file, self.message.trim_start_matches(NOT_SAVED))
            }
            Err(e) => e.0,
        };
        eprintln!("focal: {problem}");
        self.fail(problem);
    }

    pub fn finish_external(&mut self, what: External) {
        match what {
            External::SessionNote(id) => {
                let Some(s) = self.session(&id) else { return };
                let reference = format!("{}{}", if s.entry.summary.is_empty() { String::new() } else { format!("AI handoff card:\n{}\n\n", s.entry.summary) }, actions::digest(&s.facts, s.cwd()));
                let edited = actions::edit_note(&s.entry.note, &reference);
                self.save_note(edited, "notes saved", |st, note| st.with_entry(&id, |e| e.note = note));
            }
            External::ProjectNotes(p) => {
                let Some(pr) = self.store.projects.get(&p) else { return };
                let reference = format!("Project: {}\nGoal: {}", pr.name, pr.goal);
                let edited = actions::edit_note(&pr.notes, &reference);
                self.save_note(edited, "project notes saved", |st, note| st.with_project(&p, |pr| pr.notes = note));
            }
        }
    }
}
