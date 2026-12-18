//! Read a Claude Code transcript (JSONL) into Facts: what was asked, where it stopped, what it
//! produced. Lines are read one at a time and only the fields that are used are kept, so memory
//! does not grow with the file; a `Parser` can stop and later carry on where it left off.

use crate::model::{clip, Artifact, ArtifactKind, Facts};
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, BufRead, Read};

const RECENT_ASKS: usize = 5;
const SEARCH_CHARS: usize = 8000;
const REPLY_CHARS: usize = 2000;
const EDIT_TOOLS: [&str; 3] = ["Edit", "MultiEdit", "NotebookEdit"];
/// Words in an MCP tool's name that mean it changed something outside (so URLs in its result are artifacts).
const PUBLISH_WORDS: [&str; 9] = ["publish", "create", "update", "send", "post", "append", "reply", "upload", "copy"];
/// Tool calls remembered while waiting for their results. Calls that never get one are dropped, oldest first.
const MAX_CALLS: usize = 64;
/// A longer line is skipped without being held in memory (no real record comes close).
const MAX_LINE: u64 = 64 * 1024 * 1024;
/// Record fields that are used. Everything else (file contents, images, thinking) is skipped while
/// the line is read, so it is never copied into memory.
const KEEP: [&str; 19] = [
    "sessionId", "cwd", "timestamp", "gitBranch", "type", "aiTitle", "isMeta", "isSidechain", "origin", "kind", "message", "content", "text", "id", "name", "input", "tool_use_id",
    "is_error", "toolUseResult",
];

fn keep(parent: &str, key: &str) -> bool {
    match parent {
        "input" => matches!(key, "file_path" | "notebook_path" | "command"),
        "toolUseResult" => matches!(key, "filePath" | "type" | "gitOperation" | "stdout"),
        "gitOperation" | "pr" | "commit" => true,
        _ => KEEP.contains(&key),
    }
}

/// Reads one JSON value, keeping only the wanted keys. The field is the key this value sits under.
#[derive(Clone, Copy)]
struct Slim<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for Slim<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Slim<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_string()))
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(item) = seq.next_element_seed(self)? {
            out.push(item);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = serde_json::Map::new();
        while let Some(wanted) = map.next_key_seed(Key(self.0))? {
            match wanted {
                Some(key) => {
                    let value = map.next_value_seed(Slim(&key))?;
                    out.insert(key, value);
                }
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Value::Object(out))
    }
}

/// Reads an object key: Some(key) if its value is wanted under this parent, None to skip it.
struct Key<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for Key<'_> {
    type Value = Option<String>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Option<String>, D::Error> {
        d.deserialize_str(self)
    }
}

impl Visitor<'_> for Key<'_> {
    type Value = Option<String>;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an object key")
    }
    fn visit_str<E>(self, v: &str) -> Result<Option<String>, E> {
        Ok(keep(self.0, v).then(|| v.to_string()))
    }
}

/// One line as a record holding only the wanted fields; None if it is not JSON.
fn slim(line: &[u8]) -> Option<Value> {
    let mut de = serde_json::Deserializer::from_slice(line);
    let rec = Slim("").deserialize(&mut de).ok()?;
    de.end().ok()?;
    Some(rec)
}

/// Read one line, newline included, into `buf`. Returns the bytes consumed and whether the line
/// is complete (ends in a newline). An over-long line is consumed but left out of `buf`.
fn read_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> io::Result<(u64, bool)> {
    buf.clear();
    let mut consumed = reader.by_ref().take(MAX_LINE).read_until(b'\n', buf)? as u64;
    let mut complete = buf.last() == Some(&b'\n');
    if !complete && consumed == MAX_LINE {
        buf.clear();
        while !complete {
            let chunk = reader.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            let end = chunk.iter().position(|&b| b == b'\n');
            let take = end.map_or(chunk.len(), |i| i + 1);
            reader.consume(take);
            consumed += take as u64;
            complete = end.is_some();
        }
    }
    Ok((consumed, complete))
}

/// A tool call waiting for its result: only what finding its artifacts needs, never its input.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Call {
    id: String,
    name: String,
    /// File the tool writes or edits, if any.
    path: String,
    /// A shell command that commits / opens a pull request.
    commit: bool,
    pr: bool,
}

impl Call {
    fn new(id: &str, name: &str, input: &Value) -> Call {
        let path = input.get("file_path").or_else(|| input.get("notebook_path")).and_then(Value::as_str).unwrap_or("");
        let command = str_at(input, "command");
        Call { id: id.to_string(), name: name.to_string(), path: path.to_string(), commit: command.contains("git commit"), pr: command.contains("gh pr create") }
    }
}

/// The facts so far plus the tool calls still waiting for a result: all that is needed to carry
/// on from the middle of a transcript. Feeding a file in pieces gives the same facts as feeding
/// it whole.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Parser {
    pub facts: Facts,
    pub calls: Vec<Call>,
}

impl Parser {
    /// Take in every complete line. Returns the bytes consumed; an unfinished last line (Claude
    /// is still writing it) is left for the next call.
    pub fn feed(&mut self, reader: &mut impl BufRead) -> io::Result<u64> {
        let mut line = Vec::new();
        let mut consumed = 0;
        loop {
            let (bytes, complete) = read_line(reader, &mut line)?;
            if !complete {
                return Ok(consumed);
            }
            consumed += bytes;
            if let Some(rec) = slim(&line) {
                self.record(&rec);
            }
        }
    }

    fn record(&mut self, rec: &Value) {
        let f = &mut self.facts;
        if f.session_id.is_empty() {
            f.session_id = str_at(rec, "sessionId").to_string();
        }
        if f.cwd.is_empty() {
            f.cwd = str_at(rec, "cwd").to_string();
        }
        if let Some(b) = rec.get("gitBranch").and_then(Value::as_str).filter(|b| !b.is_empty() && *b != "HEAD") {
            f.branch = b.to_string();
        }
        let kind = str_at(rec, "type");
        if kind == "user" || kind == "assistant" {
            if let Some(ts) = parse_iso(str_at(rec, "timestamp")) {
                f.last_ts = f.last_ts.max(ts);
            }
        }
        match kind {
            "ai-title" => f.title = str_at(rec, "aiTitle").to_string(),
            "user" => self.user(rec),
            "assistant" => self.assistant(rec),
            _ => {}
        }
    }

    fn user(&mut self, rec: &Value) {
        if let Some(prompt) = human_prompt(rec) {
            self.ask(&prompt);
            return;
        }
        let Some(blocks) = rec.pointer("/message/content").and_then(Value::as_array) else { return };
        let tur = rec.get("toolUseResult").unwrap_or(&Value::Null);
        for block in blocks.iter().filter(|b| str_at(b, "type") == "tool_result") {
            // The result has arrived: the call is not needed again.
            let Some(at) = self.calls.iter().position(|c| c.id == str_at(block, "tool_use_id")) else { continue };
            let call = self.calls.remove(at);
            if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            for found in artifacts_from(&call, tur, &result_text(block)) {
                add_artifact(&mut self.facts.artifacts, found);
            }
        }
    }

    fn ask(&mut self, prompt: &str) {
        let f = &mut self.facts;
        f.turns += 1;
        if f.turns == 1 {
            f.first_ask = clip(prompt, 1200);
        } else {
            f.recent_asks.push(clip(prompt, 600));
            if f.recent_asks.len() > RECENT_ASKS {
                f.recent_asks.remove(0);
            }
        }
        // Once the search text has been cut at its limit, later prompts cannot change it.
        let full = f.search_text.len() >= SEARCH_CHARS && f.search_text.ends_with('…') && f.search_text.chars().count() == SEARCH_CHARS;
        if !full {
            let joined = if f.turns == 1 { prompt.to_string() } else { format!("{} | {prompt}", f.search_text) };
            f.search_text = clip(&joined, SEARCH_CHARS);
        }
    }

    fn assistant(&mut self, rec: &Value) {
        if rec.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let Some(blocks) = rec.pointer("/message/content").and_then(Value::as_array) else { return };
        let mut text = String::new();
        for block in blocks {
            match str_at(block, "type") {
                "text" => text.push_str(str_at(block, "text")),
                "tool_use" => {
                    let call = Call::new(str_at(block, "id"), str_at(block, "name"), block.get("input").unwrap_or(&Value::Null));
                    self.calls.retain(|c| c.id != call.id);
                    if self.calls.len() >= MAX_CALLS {
                        self.calls.remove(0);
                    }
                    self.calls.push(call);
                }
                _ => {}
            }
        }
        if !text.trim().is_empty() {
            self.facts.last_reply = clip(&text, REPLY_CHARS);
        }
    }
}

fn str_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The text of a prompt the user typed, or None for tool results and system messages.
pub fn human_prompt(rec: &Value) -> Option<String> {
    if str_at(rec, "type") != "user" || rec.get("isMeta").and_then(Value::as_bool) == Some(true) || rec.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let content = match rec.pointer("/message/content")? {
        Value::String(text) => text.trim().to_string(),
        Value::Array(blocks) => block_prompt(blocks)?,
        _ => return None,
    };
    let human = match rec.get("origin") {
        Some(Value::Object(o)) => o.get("kind").and_then(Value::as_str) == Some("human"),
        _ => !(content.starts_with('<') || content.starts_with("This session is being continued") || content.starts_with("[Request interrupted")),
    };
    (human && !content.is_empty()).then_some(content)
}

/// A prompt sent as blocks (text with pasted images): the text, with `[image]` where each image
/// was. Text blocks that start with `<` are context put there by the editor or the harness
/// (`<ide_opened_file>`, `<system-reminder>`), not something typed, and are left out. None for
/// tool results, which arrive as blocks too.
fn block_prompt(blocks: &[Value]) -> Option<String> {
    let mut parts = Vec::new();
    for block in blocks {
        match str_at(block, "type") {
            "tool_result" => return None,
            "text" => {
                let text = str_at(block, "text").trim();
                if !text.starts_with('<') {
                    parts.push(text.to_string());
                }
            }
            "" => {}
            other => parts.push(format!("[{other}]")),
        }
    }
    Some(parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" "))
}

fn result_text(block: &Value) -> String {
    match block.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts.iter().map(|p| str_at(p, "text")).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn artifacts_from(call: &Call, tur: &Value, text: &str) -> Vec<Artifact> {
    let mut out = Vec::new();
    let name = call.name.as_str();
    if name == "Write" {
        let path = tur.get("filePath").and_then(Value::as_str).unwrap_or(&call.path);
        let created = tur.get("type").and_then(Value::as_str) == Some("create");
        let kind = if created { ArtifactKind::FileCreated } else { ArtifactKind::FileModified };
        push_file(&mut out, kind, path);
    } else if EDIT_TOOLS.contains(&name) {
        push_file(&mut out, ArtifactKind::FileModified, &call.path);
    }
    if let Some(op) = tur.get("gitOperation") {
        out.extend(git_artifacts(op, tur.get("stdout").and_then(Value::as_str).unwrap_or(text)));
    } else if name == "Bash" {
        out.extend(bash_git_fallback(call, text));
    }
    if publishes(name) {
        out.extend(page_artifacts(name, text));
    }
    out
}

/// True when an MCP tool's own name (the part after the server) has a whole word that means it
/// changed something outside. Words are split at `_`, `-` and lower-to-upper case changes:
/// `notion-create-pages`, `slack_send_message` and `chat_postMessage` publish;
/// `mcp__postgres__query` and `getPostgresRows` do not ("post" is only part of a word there).
fn publishes(name: &str) -> bool {
    let Some(tool) = name.strip_prefix("mcp__").and_then(|rest| rest.rsplit("__").next()) else { return false };
    let mut words = vec![String::new()];
    let mut after_lower = false;
    for c in tool.chars() {
        let separator = c == '_' || c == '-';
        if separator || (c.is_uppercase() && after_lower) {
            words.push(String::new());
        }
        if let Some(word) = words.last_mut().filter(|_| !separator) {
            word.extend(c.to_lowercase());
        }
        after_lower = c.is_lowercase();
    }
    words.iter().any(|w| PUBLISH_WORDS.contains(&w.as_str())) || words.windows(2).any(|pair| pair[0] == "edit" && pair[1] == "version")
}

/// Temp/scratch files and Claude's own memory/plan/job files are not work products (out of scope).
pub fn is_noise_path(path: &str) -> bool {
    const TEMP: [&str; 4] = ["/tmp/", "/private/tmp/", "/var/folders/", "/private/var/folders/"];
    let claude = std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_else(|_| format!("{}/.claude", std::env::var("HOME").unwrap_or_default()));
    TEMP.iter().any(|t| path.starts_with(t)) || path.starts_with(&format!("{}/", claude.trim_end_matches('/')))
}

fn push_file(out: &mut Vec<Artifact>, kind: ArtifactKind, path: &str) {
    if !path.is_empty() && !is_noise_path(path) {
        let label = if kind == ArtifactKind::FileCreated { "created" } else { "modified" };
        out.push(Artifact { kind, target: path.to_string(), label: format!("{label} {path}") });
    }
}

fn git_artifacts(op: &Value, stdout: &str) -> Vec<Artifact> {
    let mut out = Vec::new();
    if let Some(pr) = op.get("pr") {
        let url = str_at(pr, "url");
        let num = pr.get("number").and_then(Value::as_u64).unwrap_or(0);
        if !url.is_empty() {
            out.push(Artifact { kind: ArtifactKind::PullRequest, target: url.to_string(), label: format!("PR #{num} {} · {}", str_at(pr, "action"), repo_of(url)) });
        }
    }
    if let Some(c) = op.get("commit") {
        let sha = str_at(c, "sha");
        if !sha.is_empty() {
            let msg = commit_message(stdout, sha).unwrap_or_default();
            let branch = str_at(c, "branch");
            let label = format!("{sha} {}{}", clip(&msg, 70), if branch.is_empty() { String::new() } else { format!(" ({branch})") });
            out.push(Artifact { kind: ArtifactKind::Commit, target: sha.to_string(), label: label.trim().to_string() });
        }
    }
    out
}

/// Older transcripts lack gitOperation: read `[branch sha] message` lines and PR URLs from output.
fn bash_git_fallback(call: &Call, text: &str) -> Vec<Artifact> {
    let mut out = Vec::new();
    if call.commit {
        for line in text.lines().map(str::trim) {
            if let Some((head, msg)) = line.strip_prefix('[').and_then(|l| l.split_once("] ")) {
                if let Some(sha) = head.split_whitespace().last().filter(|s| is_sha(s)) {
                    let branch = head.split_whitespace().next().unwrap_or("");
                    out.push(Artifact { kind: ArtifactKind::Commit, target: sha.to_string(), label: format!("{sha} {} ({branch})", clip(msg, 70)) });
                }
            }
        }
    }
    if call.pr {
        for url in urls(text).into_iter().filter(|u| u.contains("/pull/")) {
            let num = url.rsplit('/').next().unwrap_or("").to_string();
            out.push(Artifact { kind: ArtifactKind::PullRequest, label: format!("PR #{num} created · {}", repo_of(&url)), target: url });
        }
    }
    out
}

fn commit_message(stdout: &str, sha: &str) -> Option<String> {
    stdout.lines().find_map(|line| {
        let line = line.trim();
        let after = line.split_once(&format!("{sha}] ")).map(|(_, m)| m).or_else(|| line.strip_prefix(&format!("{sha} ")))?;
        Some(after.to_string())
    })
}

fn is_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn repo_of(url: &str) -> String {
    let parts: Vec<&str> = url.split('/').collect();
    parts.get(4).map(|r| r.to_string()).unwrap_or_default()
}

fn page_artifacts(tool: &str, text: &str) -> Vec<Artifact> {
    let title = notion_title(text);
    urls(text)
        .into_iter()
        .filter_map(|url| {
            let what = page_type(&url)?;
            let label = match (&title, slack_channel(&url)) {
                (Some(t), _) if what == "Notion page" => format!("{what}: {}", clip(t, 60)),
                (_, Some(ch)) => format!("{what} in {ch}"),
                _ => format!("{what} · {}", tool.rsplit("__").next().unwrap_or(tool)),
            };
            Some(Artifact { kind: ArtifactKind::Page, target: url, label })
        })
        .collect()
}

/// Channel id from a Slack archive link: https://x.slack.com/archives/<channel>/p<ts>
fn slack_channel(url: &str) -> Option<String> {
    let rest = url.split("/archives/").nth(1)?;
    rest.split('/').next().filter(|c| !c.is_empty()).map(str::to_string)
}

fn page_type(url: &str) -> Option<&'static str> {
    let types = [
        ("claude.ai/artifact/", "claude.ai artifact"),
        ("notion.so/", "Notion page"),
        ("notion.com/p/", "Notion page"),
        ("docs.google.com/document", "Google Doc"),
        ("docs.google.com/spreadsheets", "Google Sheet"),
        ("docs.google.com/presentation", "Google Slides"),
        ("slack.com/archives/", "Slack message"),
        ("slack.com/docs/", "Slack canvas"),
    ];
    types.iter().find(|(pat, _)| url.contains(pat)).map(|(_, name)| *name)
}

fn notion_title(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    v.pointer("/pages/0/properties/title").and_then(Value::as_str).map(str::to_string)
}

/// URLs in free text, JSON-escaped slashes undone, trailing punctuation trimmed.
pub fn urls(text: &str) -> Vec<String> {
    let text = text.replace("\\/", "/");
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("https://") {
        let tail = &rest[i..];
        let end = tail.find(|c: char| c.is_whitespace() || "\"'<>)]}`\\|".contains(c)).unwrap_or(tail.len());
        let url = tail[..end].trim_end_matches(['.', ',', ';', ':']);
        if url.len() > "https://".len() && !out.iter().any(|u| u == url) {
            out.push(url.to_string());
        }
        rest = &tail[end..];
    }
    out
}

/// Add an artifact, keeping one entry per target. A file both created and modified stays
/// "created". Order: first seen.
fn add_artifact(out: &mut Vec<Artifact>, item: Artifact) {
    match out.iter_mut().find(|a| a.target == item.target && a.kind.group() == item.kind.group()) {
        Some(existing) if existing.kind == ArtifactKind::FileCreated => {}
        Some(existing) => *existing = item,
        None => out.push(item),
    }
}

/// Parse "2025-01-10T10:41:45.123Z" into epoch seconds (UTC).
pub fn parse_iso(s: &str) -> Option<i64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.trim_end_matches('Z').split(':');
    let (h, min) = (t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?);
    let sec = t.next()?.split('.').next()?.parse::<i64>().ok()?;
    Some(days_from_civil(y, m, day) * 86400 + h * 3600 + min * 60 + sec)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg(test)]
#[path = "transcript_tests.rs"]
pub mod tests;
