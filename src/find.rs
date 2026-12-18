//! Search across every session, and suggest a project for an unassigned one.

use crate::discover::Session;
use crate::store::{ProjectStatus, Store};
use std::collections::HashSet;

const STOPWORDS: [&str; 24] = [
    "this", "that", "with", "from", "have", "what", "when", "will", "into", "your", "there", "they", "them", "also", "should", "would",
    "could", "about", "which", "where", "session", "claude", "please", "check",
];

/// One search hit: the session and, when the match came from an artifact, that artifact's label.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: String,
    pub via: String,
}

fn haystack(s: &Session, store: &Store) -> Vec<(String, String)> {
    let project = s.entry.project.as_ref().and_then(|p| store.projects.get(p));
    let mut fields = vec![
        ("".to_string(), s.display_name()),
        ("".to_string(), s.facts.title.clone()),
        ("".to_string(), s.facts.first_ask.clone()),
        ("".to_string(), s.facts.search_text.clone()),
        ("".to_string(), s.entry.note.clone()),
        ("".to_string(), s.entry.summary.clone()),
        ("".to_string(), s.cwd().to_string()),
        ("".to_string(), s.facts.branch.clone()),
        ("".to_string(), s.id.clone()),
    ];
    if let Some(p) = project {
        fields.push((String::new(), format!("{} {}", p.name, p.goal)));
    }
    fields.extend(s.facts.artifacts.iter().map(|a| (a.label.clone(), format!("{} {}", a.label, a.target))));
    fields.into_iter().map(|(via, text)| (via, text.to_lowercase())).collect()
}

/// Sessions where every query word appears somewhere. Newest first (input order is kept).
pub fn search(sessions: &[Session], store: &Store, query: &str) -> Vec<Hit> {
    let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
    if words.is_empty() {
        return Vec::new();
    }
    sessions
        .iter()
        .filter_map(|s| {
            let fields = haystack(s, store);
            let all = words.iter().all(|w| fields.iter().any(|(_, t)| t.contains(w.as_str())));
            if !all {
                return None;
            }
            let via = fields.iter().find(|(via, t)| !via.is_empty() && words.iter().any(|w| t.contains(w.as_str()))).map(|(v, _)| v.clone()).unwrap_or_default();
            Some(Hit { id: s.id.clone(), via })
        })
        .collect()
}

fn words(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 4 && !STOPWORDS.contains(w))
        .map(str::to_string)
        .collect()
}

/// Best project for an unassigned session, if the evidence is strong enough (score >= 2):
/// same folder as a project's sessions (+3), same non-main branch (+2), shared words (+1 each, max 3).
pub fn suggest_project(session: &Session, sessions: &[Session], store: &Store) -> Option<String> {
    if session.entry.project.is_some() {
        return None;
    }
    let mine = words(&format!("{} {} {}", session.display_name(), session.facts.title, session.facts.first_ask));
    let branch = session.facts.branch.as_str();
    store
        .projects
        .iter()
        .filter(|(_, p)| p.status != ProjectStatus::Done)
        .map(|(id, p)| {
            let members: Vec<&Session> = sessions.iter().filter(|s| s.entry.project.as_deref() == Some(id.as_str())).collect();
            let mut score = 0;
            if !session.cwd().is_empty() && members.iter().any(|m| m.cwd() == session.cwd()) {
                score += 3;
            }
            if !branch.is_empty() && !["main", "master"].contains(&branch) && members.iter().any(|m| m.facts.branch == branch) {
                score += 2;
            }
            let theirs = words(&format!("{} {}", p.name, p.goal));
            score += mine.intersection(&theirs).count().min(3);
            (score, id.clone())
        })
        .filter(|(score, _)| *score >= 2)
        .max_by_key(|(score, _)| *score)
        .map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Artifact, ArtifactKind, Facts};
    use crate::store::Entry;

    fn sess(id: &str, title: &str, cwd: &str, branch: &str, project: Option<&str>) -> Session {
        Session {
            id: id.into(),
            name: String::new(),
            live: None,
            facts: Facts { title: title.into(), cwd: cwd.into(), branch: branch.into(), ..Facts::default() },
            entry: Entry { project: project.map(str::to_string), ..Entry::default() },
            last_active: 0,
            is_self: false,
        }
    }

    #[test]
    fn search_matches_all_words_and_reports_artifact() {
        let mut a = sess("a1", "Invoice PR exports", "/w/inv", "", Some("invoice-automation"));
        a.facts.artifacts.push(Artifact { kind: ArtifactKind::PullRequest, target: "https://github.com/o/invoice/pull/135".into(), label: "PR #135 created · invoice".into() });
        a.entry.note = "waiting on Robin".into();
        let b = sess("b2", "Dashboard rollout", "/w/dash", "", None);
        let (store, _) = Store::default().add_project("Invoice automation", "ship export batching", 0);
        let all = vec![a, b];
        assert_eq!(search(&all, &store, "135"), vec![Hit { id: "a1".into(), via: "PR #135 created · invoice".into() }]);
        assert_eq!(search(&all, &store, "robin invoice")[0].via, "PR #135 created · invoice");
        assert_eq!(search(&all, &store, "SHIP export")[0].id, "a1");
        assert_eq!(search(&all, &store, "dashboard")[0], Hit { id: "b2".into(), via: String::new() });
        assert!(search(&all, &store, "dashboard invoice").is_empty());
        assert!(search(&all, &store, "   ").is_empty());
    }

    #[test]
    fn suggestions_use_folder_branch_and_words() {
        let (store, _) = Store::default().add_project("Dashboard theme rollout", "move the old charts", 0);
        let (store, _) = store.add_project("Invoice exports", "", 0);
        let store = store.with_project("invoice-exports", |p| p.status = ProjectStatus::Done);
        let member = sess("m", "x", "/w/dash", "feat/dash", Some("dashboard-theme-rollout"));
        let by_folder = sess("f", "unrelated words", "/w/dash", "", None);
        let by_branch = sess("b", "zzz", "/other", "feat/dash", None);
        let by_words = sess("w", "Dashboard rollout batch two", "/elsewhere", "main", None);
        let weak = sess("k", "Dashboard", "/elsewhere", "main", None);
        let done_only = sess("d", "Invoice exports again", "/q", "", None);
        let all = vec![member.clone(), by_folder.clone(), by_branch.clone(), by_words.clone(), weak.clone(), done_only.clone()];
        let want = Some("dashboard-theme-rollout".to_string());
        assert_eq!(suggest_project(&by_folder, &all, &store), want);
        assert_eq!(suggest_project(&by_branch, &all, &store), want);
        assert_eq!(suggest_project(&by_words, &all, &store), want);
        assert_eq!(suggest_project(&weak, &all, &store), None, "one shared word is not enough");
        assert_eq!(suggest_project(&done_only, &all, &store), None, "done projects are not suggested");
        assert_eq!(suggest_project(&member, &all, &store), None, "already assigned");
    }
}
