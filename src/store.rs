//! The lookup table the user maintains: projects, session aims/notes/summaries, parked sessions.
//! One JSON file, written atomically. Updates return a new Store (no in-place mutation).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    /// Older tables may still say "on_hold", a status that no longer exists: it reads as active.
    #[default]
    #[serde(alias = "on_hold")]
    Active,
    Done,
}

impl ProjectStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Done => "done",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Active => Self::Done,
            Self::Done => Self::Active,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Project {
    pub name: String,
    pub goal: String,
    pub status: ProjectStatus,
    pub notes: String,
    pub created: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub aim: String,
    pub project: Option<String>,
    pub note: String,
    pub summary: String,
    pub summary_at: i64,
    pub parked: bool,
    pub parked_at: i64,
    /// Work is done: the session was stopped (and its pane closed) on purpose.
    pub closed: bool,
    pub closed_at: i64,
    /// When a resume was last issued, so a second one cannot start a second Claude on the same
    /// transcript. Cleared when that resume fails, and by park and close.
    pub resumed_at: i64,
    /// Snapshot kept at park time so the session can be shown and resumed without its process.
    pub name: String,
    pub cwd: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub projects: BTreeMap<String, Project>,
    pub sessions: BTreeMap<String, Entry>,
}

/// Create a file only its owner can read: the store and cache hold prompts, replies and cards,
/// and Claude's own transcripts are private too.
pub fn private_file(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)
}

/// Identity of the file's current contents (mtime in nanoseconds, length): changes when another
/// focal window saves.
pub fn stamp(path: &Path) -> Option<(u128, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some((mtime, meta.len()))
}

/// A lock file held while one window reads, changes and writes the store, so two windows never
/// interleave. A lock left behind by a crash is taken over after `STALE`.
pub struct Lock(std::path::PathBuf);

impl Lock {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(3);
    const STALE: std::time::Duration = std::time::Duration::from_secs(15);

    pub fn acquire(store: &Path) -> Result<Lock, StoreError> {
        let path = store.with_extension("lock");
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| StoreError(format!("cannot create {}: {e}", dir.display())))?;
        }
        let start = std::time::Instant::now();
        loop {
            match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Lock(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let age = fs::metadata(&path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok());
                    if age.is_some_and(|a| a > Self::STALE) {
                        let _ = fs::remove_file(&path);
                    } else if start.elapsed() > Self::WAIT {
                        return Err(StoreError("another focal window is saving; try again".into()));
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                }
                Err(e) => return Err(StoreError(format!("cannot lock {}: {e}", path.display()))),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Store {
    /// Missing file = empty table. A corrupt file is an error: never silently reset the user's data.
    pub fn load(path: &Path) -> Result<Store, StoreError> {
        match fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| StoreError(format!("{} is not valid focal data ({e}); fix or move it aside", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
            Err(e) => Err(StoreError(format!("cannot read {}: {e}", path.display()))),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), StoreError> {
        let err = |e: std::io::Error| StoreError(format!("cannot write {}: {e}", path.display()));
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(err)?;
        }
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp{}-{n}", std::process::id()));
        let json = serde_json::to_string_pretty(self).map_err(|e| StoreError(e.to_string()))?;
        let mut file = private_file(&tmp).map_err(err)?;
        file.write_all(json.as_bytes()).and_then(|_| file.sync_all()).map_err(err)?;
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            err(e)
        })
    }

    #[cfg(test)]
    pub fn entry(&self, id: &str) -> Entry {
        self.sessions.get(id).cloned().unwrap_or_default()
    }

    pub fn with_entry(&self, id: &str, change: impl FnOnce(&mut Entry)) -> Store {
        let mut next = self.clone();
        change(next.sessions.entry(id.to_string()).or_default());
        next
    }

    pub fn with_project(&self, id: &str, change: impl FnOnce(&mut Project)) -> Store {
        let mut next = self.clone();
        if let Some(p) = next.projects.get_mut(id) {
            change(p);
        }
        next
    }

    /// Add a project; returns the new store and the project's id (a slug of its name).
    pub fn add_project(&self, name: &str, goal: &str, now: i64) -> (Store, String) {
        let base = slug(name);
        let id = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|id| !self.projects.contains_key(id)).unwrap_or(base);
        let mut next = self.clone();
        next.projects.insert(id.clone(), Project { name: name.trim().to_string(), goal: goal.trim().to_string(), created: now, ..Project::default() });
        (next, id)
    }

    /// Remove a project; its sessions become unassigned (they are never deleted).
    pub fn remove_project(&self, id: &str) -> Store {
        let mut next = self.clone();
        next.projects.remove(id);
        for e in next.sessions.values_mut().filter(|e| e.project.as_deref() == Some(id)) {
            e.project = None;
        }
        next
    }

    #[cfg(test)]
    pub fn project_sessions(&self, project: &str) -> Vec<String> {
        self.sessions.iter().filter(|(_, e)| e.project.as_deref() == Some(project)).map(|(id, _)| id.clone()).collect()
    }
}

pub fn slug(name: &str) -> String {
    let s: String = name.trim().to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { "project".into() } else { s.chars().take(40).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_immutability() {
        let dir = std::env::temp_dir().join(format!("focal-store-{}", std::process::id()));
        let path = dir.join("s.json");
        let empty = Store::load(&path).unwrap();
        assert_eq!(empty, Store::default());
        let (with_p, pid) = empty.add_project("Dashboard rollout!", " move theme ", 5);
        assert_eq!(pid, "dashboard-rollout");
        assert!(empty.projects.is_empty(), "add_project must not mutate");
        let (with_p2, pid2) = with_p.add_project("dashboard rollout", "", 6);
        assert_eq!(pid2, "dashboard-rollout-2");
        let s = with_p2.with_entry("abc", |e| {
            e.aim = "port the old charts".into();
            e.project = Some(pid.clone());
        });
        assert_eq!(with_p2.entry("abc"), Entry::default());
        s.save(&path).unwrap();
        let loaded = Store::load(&path).unwrap();
        assert_eq!(loaded, s);
        assert_eq!(loaded.project_sessions(&pid), vec!["abc"]);
        assert_eq!(loaded.projects[&pid].goal, "move theme");
        let removed = loaded.remove_project(&pid);
        assert_eq!(removed.entry("abc").project, None);
        assert_eq!(removed.entry("abc").aim, "port the old charts");
        let toggled = loaded.with_project(&pid, |p| p.status = p.status.toggled());
        assert_eq!((toggled.projects[&pid].status, loaded.projects[&pid].status), (ProjectStatus::Done, ProjectStatus::Active));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn corrupt_file_is_an_error() {
        let path = std::env::temp_dir().join(format!("focal-bad-{}.json", std::process::id()));
        fs::write(&path, "{nope").unwrap();
        assert!(Store::load(&path).unwrap_err().0.contains("not valid"));
        fs::remove_file(path).ok();
    }

    #[test]
    fn saved_file_is_private_and_lock_excludes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("focal-lock-{}", std::process::id()));
        let path = dir.join("s.json");
        assert_eq!(stamp(&path), None);
        Store::default().save(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let first = stamp(&path).unwrap();
        let lock = Lock::acquire(&path).unwrap();
        let lock_file = path.with_extension("lock");
        assert!(lock_file.exists());
        // A second taker waits, then gives up with a clear message while the lock is held.
        let t = std::time::Instant::now();
        assert!(Lock::acquire(&path).err().unwrap().0.contains("another focal window"));
        assert!(t.elapsed() >= std::time::Duration::from_secs(2));
        drop(lock);
        assert!(!lock_file.exists());
        drop(Lock::acquire(&path).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(20));
        Store::default().with_entry("x", |e| e.aim = "a".into()).save(&path).unwrap();
        assert_ne!(stamp(&path).unwrap(), first, "stamp changes when the file is rewritten");
        fs::remove_dir_all(dir).ok();
    }

    /// A table written before features were removed still loads; what was removed is dropped.
    #[test]
    fn a_table_from_before_the_pruning_still_loads() {
        let path = std::env::temp_dir().join(format!("focal-old-{}.json", std::process::id()));
        let old = r#"{"projects":{"held":{"name":"Held","goal":"g","status":"on_hold","links":["https://x/1"],"notes":"n","created":5},
            "fin":{"name":"Fin","status":"done","links":[]},"act":{"name":"Act","status":"active"}},
            "sessions":{"s1":{"project":"held","note":"keep me"}}}"#;
        fs::write(&path, old).unwrap();
        let loaded = Store::load(&path).unwrap();
        let status = |id: &str| loaded.projects[id].status;
        assert_eq!((status("held"), status("fin"), status("act")), (ProjectStatus::Active, ProjectStatus::Done, ProjectStatus::Active), "on hold reads as active");
        assert_eq!((loaded.projects["held"].goal.as_str(), loaded.projects["held"].notes.as_str(), loaded.projects["held"].created), ("g", "n", 5));
        assert_eq!(loaded.entry("s1").note, "keep me");
        // The next save writes today's format.
        loaded.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("links") && !text.contains("on_hold") && text.contains(r#""status": "active""#), "{text}");
        assert_eq!(Store::load(&path).unwrap(), loaded);
        fs::remove_file(path).ok();
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("  PR #135 — exports  "), "pr-135-exports");
        assert_eq!(slug("!!!"), "project");
        assert_eq!(ProjectStatus::Done.toggled(), ProjectStatus::Active);
    }
}
