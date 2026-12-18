//! Where things live. focal only reads `~/.claude`; its own files go under ~/.config and ~/.cache.

use std::env;
use std::path::PathBuf;

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// Claude Code's config directory (respects CLAUDE_CONFIG_DIR).
pub fn claude_home() -> PathBuf {
    env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home().join(".claude"))
}

/// The lookup table: projects, aims, notes, summaries, parked sessions.
pub fn store_file() -> PathBuf {
    env::var_os("FOCAL_STORE").map(PathBuf::from).unwrap_or_else(|| home().join(".config/focal/store.json"))
}

/// Settings file (optional).
pub fn config_file() -> PathBuf {
    env::var_os("FOCAL_CONFIG").map(PathBuf::from).unwrap_or_else(|| home().join(".config/focal/config.toml"))
}

/// Parsed-transcript cache, rebuilt incrementally; safe to delete.
pub fn index_file() -> PathBuf {
    env::var_os("FOCAL_INDEX").map(PathBuf::from).unwrap_or_else(|| home().join(".cache/focal/index.json"))
}

/// Working files of the notes editor; one that could not be saved is kept here.
pub fn notes_dir() -> PathBuf {
    index_file().parent().map(|d| d.join("notes")).unwrap_or_else(|| PathBuf::from("notes"))
}

pub fn tilde(path: &str) -> String {
    let h = home();
    let h = h.to_string_lossy();
    match path.strip_prefix(h.as_ref()) {
        Some(rest) if !h.is_empty() && h != "/" => format!("~{rest}"),
        _ => path.to_string(),
    }
}
