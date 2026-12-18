//! Cache of parsed transcripts, keyed by file. An unchanged file is not read at all; a file that
//! only grew is read from where parsing stopped; anything else is read again from the start.

use crate::model::Facts;
use crate::transcript::{Call, Parser};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Format of the cache file. A file written in any other format is ignored and rebuilt.
const VERSION: u32 = 2;
const READ_BUFFER: usize = 128 * 1024;
/// Bytes at each end of the parsed part of a file that are fingerprinted.
const MARK_BYTES: u64 = 512;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Cached {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
    pub facts: Facts,
    /// How far the file has been parsed: the end of its last complete line.
    pub offset: u64,
    /// Fingerprint of the parsed part, to notice a file that was rewritten instead of appended to.
    pub mark: u64,
    /// Tool calls still waiting for their result at `offset`.
    pub calls: Vec<Call>,
}

#[derive(Debug, Clone, Default)]
pub struct Index {
    /// session id -> parsed transcript
    pub sessions: BTreeMap<String, Cached>,
}

fn mtime_of(meta: &fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Every `projects/*/<id>.jsonl` under the Claude home (subagent transcripts live deeper and are skipped).
pub fn transcript_files(claude_home: &Path) -> Vec<PathBuf> {
    let Ok(dirs) = fs::read_dir(claude_home.join("projects")) else { return Vec::new() };
    dirs.flatten()
        .filter_map(|d| fs::read_dir(d.path()).ok())
        .flat_map(|files| files.flatten().map(|f| f.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect()
}

/// A cheap fingerprint (FNV-1a) of the first `offset` bytes: their count plus the first and last
/// few. Transcripts are only ever appended to, so this is enough to tell "grew" from "rewritten".
fn mark(file: &mut fs::File, offset: u64) -> io::Result<u64> {
    let len = offset.min(MARK_BYTES);
    let mut bytes = vec![0u8; len as usize];
    let mut hash = 0xcbf2_9ce4_8422_2325 ^ offset;
    for start in [0, offset - len] {
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut bytes)?;
        hash = bytes.iter().fold(hash, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    }
    Ok(hash)
}

/// Parse a new or changed transcript. If what was parsed before is still there, only the lines
/// after it are read; if the file shrank or was rewritten, all of it is.
fn read(known: Option<&Cached>, path: &Path, size: u64, mtime: i64) -> io::Result<Cached> {
    let mut file = fs::File::open(path)?;
    let resumed = known.filter(|c| c.offset > 0 && c.offset <= size && mark(&mut file, c.offset).ok() == Some(c.mark));
    let (mut parser, start) = match resumed {
        Some(c) => (Parser { facts: c.facts.clone(), calls: c.calls.clone() }, c.offset),
        None => (Parser::default(), 0),
    };
    file.seek(SeekFrom::Start(start))?;
    let offset = start + parser.feed(&mut BufReader::with_capacity(READ_BUFFER, &mut file))?;
    let mark = mark(&mut file, offset)?;
    Ok(Cached { path: path.to_path_buf(), size, mtime, facts: parser.facts, offset, mark, calls: parser.calls })
}

impl Index {
    pub fn load(path: &Path) -> Index {
        // A cache: anything unreadable, or written in an older format, is simply rebuilt.
        let stored = fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<(u32, BTreeMap<String, Cached>)>(&bytes).ok());
        match stored {
            Some((VERSION, sessions)) => Index { sessions },
            _ => Index::default(),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        // Unique temp name: two focal windows may refresh at the same moment.
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let mut file = crate::store::private_file(&tmp)?;
        io::Write::write_all(&mut file, &serde_json::to_vec(&(VERSION, &self.sessions)).map_err(io::Error::other)?)?;
        fs::rename(tmp, path)
    }

    /// Bring the index up to date with the files on disk. Returns the new index and how many files were read.
    pub fn refreshed(&self, files: &[PathBuf]) -> (Index, usize) {
        self.refreshed_with(files, |_, _| {})
    }

    /// The same, calling `on_read` with each transcript as soon as it has been read, so a long
    /// first run can show its results as they arrive.
    pub fn refreshed_with(&self, files: &[PathBuf], mut on_read: impl FnMut(&str, &Cached)) -> (Index, usize) {
        // Two folders can hold the same id (a moved project): only the newest file counts, and
        // the other is not read at all.
        let mut newest: BTreeMap<String, (&PathBuf, u64, i64)> = BTreeMap::new();
        for path in files {
            let Ok(meta) = fs::metadata(path) else { continue };
            let id = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let mtime = mtime_of(&meta);
            if newest.get(&id).is_none_or(|(_, _, seen)| *seen < mtime) {
                newest.insert(id, (path, meta.len(), mtime));
            }
        }
        let mut next = Index::default();
        let mut read_count = 0;
        for (id, (path, size, mtime)) in newest {
            let known = self.sessions.get(&id).filter(|c| c.path == *path);
            let entry = match known.filter(|c| c.size == size && c.mtime == mtime) {
                Some(c) => c.clone(),
                None => {
                    let Ok(fresh) = read(known, path, size, mtime) else { continue };
                    read_count += 1;
                    on_read(&id, &fresh);
                    fresh
                }
            };
            next.sessions.insert(id, entry);
        }
        (next, read_count)
    }
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
