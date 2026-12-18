//! Shared data types.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
pub enum ArtifactKind {
    FileCreated,
    FileModified,
    Commit,
    PullRequest,
    Page,
}

impl ArtifactKind {
    pub fn group(self) -> &'static str {
        match self {
            Self::FileCreated | Self::FileModified => "Files",
            Self::Commit | Self::PullRequest => "Git & PRs",
            Self::Page => "Published pages",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::FileCreated => "+",
            Self::FileModified => "~",
            Self::Commit => "●",
            Self::PullRequest => "⇄",
            Self::Page => "↗",
        }
    }
}

/// Something a session produced: a file, a commit, a PR or a published page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub kind: ArtifactKind,
    /// Path or URL: what opening the artifact opens.
    pub target: String,
    /// Human label, e.g. "PR #18 created" or "Notion page: Plan — Export Sync".
    pub label: String,
}

/// Facts pulled from one transcript (no model call). Cached in the index.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub branch: String,
    pub first_ask: String,
    pub recent_asks: Vec<String>,
    pub last_reply: String,
    pub turns: usize,
    /// Epoch seconds of the last user/assistant message: real activity. (The file's mtime is not:
    /// Claude touches transcripts periodically even when a session is idle.)
    pub last_ts: i64,
    /// All typed prompts joined (clipped), for search.
    pub search_text: String,
    pub artifacts: Vec<Artifact>,
}

/// One line of text cut to `max` characters with an ellipsis; whitespace collapsed.
pub fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// How often each item occurs, in order of first appearance.
pub fn count_each<T: PartialEq>(items: impl Iterator<Item = T>) -> Vec<(T, usize)> {
    let mut counts: Vec<(T, usize)> = Vec::new();
    for item in items {
        match counts.iter_mut().find(|(seen, _)| *seen == item) {
            Some(c) => c.1 += 1,
            None => counts.push((item, 1)),
        }
    }
    counts
}

pub fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_and_first_line() {
        assert_eq!(clip("a   b\nc", 10), "a b c");
        assert_eq!(clip("abcdefgh", 4), "abc…");
        assert_eq!(first_line("\n  \n hello \nworld"), "hello");
        assert_eq!(first_line(""), "");
    }
}
