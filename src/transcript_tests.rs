use super::*;
use serde_json::json;
use std::io::BufReader;

/// One pass over the whole text, the way a first read of a file works.
pub fn parse(text: &str) -> Facts {
    let mut parser = Parser::default();
    let mut bytes = text.as_bytes();
    parser.feed(&mut bytes).unwrap();
    parser.facts
}

fn artifacts_from_result(name: &str, input: &Value, tur: &Value, text: &str) -> Vec<Artifact> {
    artifacts_from(&Call::new("t", name, input), tur, text)
}

fn lines(recs: &[Value]) -> String {
    recs.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\nnot json\n"
}

fn human(text: &str) -> Value {
    json!({"type":"user","origin":{"kind":"human"},"message":{"content":text},"cwd":"/w","sessionId":"s1","timestamp":"2025-01-10T10:00:00.000Z","gitBranch":"feat/x"})
}

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"type":"assistant","message":{"content":[{"type":"text","text":"working on it"},{"type":"tool_use","id":id,"name":name,"input":input}]}})
}

fn tool_result(id: &str, text: &str, tur: Value) -> Value {
    json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":text}]},"toolUseResult":tur})
}

fn image() -> Value {
    json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgoAAAANSUhEUg"}})
}

/// A transcript with a bit of everything: long prompts (past the search limit), image prompts,
/// tool calls whose results arrive later and out of order, a failed call, a call that never gets
/// a result, a result nobody asked for, titles, a subagent line and a line that is not JSON.
pub fn varied_text() -> String {
    let long = "tune the invoice payment thresholds — ".repeat(30);
    let notion = r#"{"pages":[{"id":"1","url":"https://app.notion.com/p/1a2b3c4d?pvs=204","properties":{"title":"Plan — Export Sync"}}]}"#;
    let mut recs = vec![
        json!({"type":"file-history-snapshot","messageId":"m0","snapshot":{"trackedFileBackups":{}}}),
        human("Fix the storage ingest quotas"),
        tool_use("a", "Write", json!({"file_path":"/w/new.rs","content":"fn main() {}"})),
        json!({"type":"ai-title","aiTitle":"Storage quotas"}),
        tool_result("a", "File created", json!({"type":"create","filePath":"/w/new.rs","content":"fn main() {}"})),
        json!({"type":"assistant","timestamp":"2025-01-10T10:05:00.000Z","message":{"content":[
            {"type":"thinking","thinking":"hmm","signature":"c2ln"},
            {"type":"tool_use","id":"b","name":"Edit","input":{"file_path":"/w/new.rs","old_string":"a","new_string":"b"}},
            {"type":"tool_use","id":"c","name":"Bash","input":{"command":"git commit -m x"}},
            {"type":"tool_use","id":"lost","name":"Read","input":{"file_path":"/w/x"}}]}}),
        json!({"type":"user","origin":{"kind":"human"},"message":{"content":[{"type":"text","text":"why is this chart flat?"}, image()]}}),
        tool_result("c", "", json!({"stdout":"[feat/y 653fee2] feat: publish basic ingest\n 2 files changed","gitOperation":{"commit":{"sha":"653fee2","kind":"committed","branch":"feat/y"}}})),
        tool_result("b", "ok", json!({})),
        tool_use("d", "mcp__claude_ai_Notion__notion-create-pages", json!({"pages":[{"content":"body"}]})),
        tool_result("d", notion, json!({})),
        tool_use("e", "mcp__postgres__query", json!({"sql":"select 1"})),
        tool_result("e", "see https://www.notion.so/not-mine", json!({})),
        tool_use("f", "Edit", json!({"file_path":"/w/failed.rs"})),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"f","is_error":true,"content":"nope"}]}}),
        tool_use("g", "Bash", json!({"command":"gh pr create --fill"})),
        tool_result("g", "https://github.com/Org/repo/pull/18", json!({})),
        tool_result("never-called", "https://github.com/Org/repo/pull/99", json!({})),
        json!({"type":"user","gitBranch":"feat/z","timestamp":"2025-01-10T11:00:00.000Z","message":{"content":[image(), {"type":"text","text":"and this screenshot"}]}}),
        json!({"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"subagent noise"}]}}),
        json!({"type":"ai-title","aiTitle":"Storage quotas, tested"}),
    ];
    for i in 0..9 {
        recs.push(human(&format!("{i} {long}")));
        recs.push(json!({"type":"assistant","message":{"content":[{"type":"text","text":format!("reply {i}")}]}}));
    }
    recs.push(tool_use("open", "Write", json!({"file_path":"/w/pending.rs"})));
    lines(&recs)
}

#[test]
fn feeding_in_pieces_equals_feeding_whole() {
    let text = varied_text();
    let whole = parse(&text);
    let got: Vec<(ArtifactKind, &str)> = whole.artifacts.iter().map(|a| (a.kind, a.target.as_str())).collect();
    let want = [
        (ArtifactKind::FileCreated, "/w/new.rs"),
        (ArtifactKind::Commit, "653fee2"),
        (ArtifactKind::Page, "https://app.notion.com/p/1a2b3c4d?pvs=204"),
        (ArtifactKind::PullRequest, "https://github.com/Org/repo/pull/18"),
    ];
    assert_eq!(got, want);
    assert_eq!((whole.turns, whole.title.as_str(), whole.branch.as_str(), whole.last_reply.as_str()), (12, "Storage quotas, tested", "feat/x", "working on it"));
    assert!(whole.search_text.ends_with('…') && whole.search_text.chars().count() == SEARCH_CHARS, "the fixture goes past the search limit");
    assert_eq!(whole.recent_asks.len(), RECENT_ASKS);
    // Stop after every line, put the state through the cache's JSON form, and carry on.
    let mut resumed = Parser::default();
    let mut done = 0;
    let mut most_waiting = 0;
    for (end, _) in text.match_indices('\n') {
        let stored = serde_json::to_string(&(&resumed.facts, &resumed.calls)).unwrap();
        let (facts, calls): (Facts, Vec<Call>) = serde_json::from_str(&stored).unwrap();
        resumed = Parser { facts, calls };
        let mut piece = &text.as_bytes()[done..=end];
        done += resumed.feed(&mut piece).unwrap() as usize;
        assert_eq!(done, end + 1);
        assert_eq!(resumed.facts, parse(&text[..=end]), "after {done} bytes");
        most_waiting = most_waiting.max(resumed.calls.len());
    }
    assert_eq!(resumed.facts, whole);
    assert_eq!(most_waiting, 3, "calls wait only until their result arrives");
    let waiting: Vec<&str> = resumed.calls.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(waiting, vec!["lost", "open"], "answered and failed calls are dropped");
}

#[test]
fn an_unfinished_last_line_waits_until_it_is_complete() {
    let text = varied_text();
    let bytes = text.as_bytes();
    // Cut anywhere, also in the middle of a line or a character: only whole lines are taken.
    let mut parser = Parser::default();
    let mut done = 0;
    for cut in (0..bytes.len()).step_by(61).chain([bytes.len()]) {
        let mut piece = &bytes[done..cut];
        done += parser.feed(&mut piece).unwrap() as usize;
        let complete = bytes[..cut].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        assert_eq!(done, complete, "cut at {cut}");
    }
    assert_eq!(parser.facts, parse(&text));
    // Even a complete record is not taken before its newline is written.
    let record = r#"{"type":"ai-title","aiTitle":"Done"}"#;
    let mut parser = Parser::default();
    assert_eq!(parser.feed(&mut record.as_bytes()).unwrap(), 0);
    assert_eq!(parser.facts, Facts::default());
    assert_eq!(parser.feed(&mut format!("{record}\n").as_bytes()).unwrap(), record.len() as u64 + 1);
    assert_eq!(parser.facts.title, "Done");
}

#[test]
fn many_unanswered_calls_do_not_pile_up() {
    let recs: Vec<Value> = (0..200).map(|i| tool_use(&format!("t{i}"), "Read", json!({"file_path":"/w/x"}))).collect();
    let mut parser = Parser::default();
    parser.feed(&mut lines(&recs).as_bytes()).unwrap();
    assert_eq!(parser.calls.len(), MAX_CALLS);
    assert_eq!(parser.calls.last().unwrap().id, "t199", "the newest are kept");
    // The same call written twice (a re-sent message) waits once.
    parser.feed(&mut lines(&[tool_use("t199", "Read", json!({}))]).as_bytes()).unwrap();
    assert_eq!(parser.calls.iter().filter(|c| c.id == "t199").count(), 1);
}

#[test]
fn only_used_fields_are_kept_from_a_line() {
    let rec = json!({"type":"assistant","uuid":"u1","message":{"model":"m","usage":{"input_tokens":1},"content":[
        {"type":"thinking","thinking":"long thoughts","signature":"c2ln"},
        {"type":"tool_use","id":"a","name":"Write","input":{"file_path":"/w/a","content":"FILE BODY"}}]},
        "toolUseResult":{"type":"create","filePath":"/w/a","content":"FILE BODY","originalFile":null,"stdout":"out","gitOperation":{"commit":{"sha":"abc1234","extra":true}}}});
    let want = json!({"type":"assistant","message":{"content":[
        {"type":"thinking"},
        {"type":"tool_use","id":"a","name":"Write","input":{"file_path":"/w/a"}}]},
        "toolUseResult":{"type":"create","filePath":"/w/a","stdout":"out","gitOperation":{"commit":{"sha":"abc1234","extra":true}}}});
    assert_eq!(slim(rec.to_string().as_bytes()), Some(want));
    let image_prompt = json!({"type":"user","message":{"role":"user","content":[image()]}});
    assert_eq!(slim(image_prompt.to_string().as_bytes()), Some(json!({"type":"user","message":{"content":[{"type":"image"}]}})), "image data is never copied");
    assert_eq!(slim(br#"{"id":[1,-2,1.5,true,null,"s"]}"#), Some(json!({"id":[1,-2,1.5,true,null,"s"]})), "every kind of value survives");
    assert_eq!(slim(b"not json"), None);
    assert_eq!(slim(br#"{"type":"user"} trailing"#), None);
    assert_eq!(slim(br#"{"type":"user","message":{"content":"cut of"#), None);
}

#[test]
fn an_over_long_line_is_skipped_not_held() {
    let title = "{\"type\":\"ai-title\",\"aiTitle\":\"after\"}\n";
    let mut parser = Parser::default();
    let mut reader = BufReader::new(io::repeat(b'x').take(MAX_LINE + 7).chain(io::Cursor::new(format!("\n{title}"))));
    assert_eq!(parser.feed(&mut reader).unwrap(), MAX_LINE + 8 + title.len() as u64);
    assert_eq!(parser.facts.title, "after");
    // Still being written: nothing is taken yet.
    let mut reader = BufReader::new(io::repeat(b'x').take(MAX_LINE + 7));
    assert_eq!(Parser::default().feed(&mut reader).unwrap(), 0);
}

#[test]
fn prompts_with_images_count() {
    let with_text = json!({"type":"user","origin":{"kind":"human"},"message":{"content":[{"type":"text","text":"why is this chart flat?"}, image()]}});
    let only_image = json!({"type":"user","message":{"role":"user","content":[image()]}});
    let as_blocks = json!({"type":"user","message":{"content":[{"type":"text","text":"  typed as blocks "},{"type":"text","text":""},{"no":"type"}]}});
    assert_eq!(human_prompt(&with_text).as_deref(), Some("why is this chart flat? [image]"));
    assert_eq!(human_prompt(&only_image).as_deref(), Some("[image]"));
    assert_eq!(human_prompt(&as_blocks).as_deref(), Some("typed as blocks"));
    // Blocks that are not something the user typed.
    let result_with_image = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"x","content":[image()]}, image()]}});
    let interrupted = json!({"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}});
    let notification = json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":[{"type":"text","text":"finished"}]}});
    let meta = json!({"type":"user","isMeta":true,"message":{"content":[image()]}});
    let empty = json!({"type":"user","message":{"content":[]}});
    let odd = json!({"type":"user","message":{"content":7}});
    for not_a_prompt in [tool_result("x", "out", json!({})), result_with_image, interrupted, notification, meta, empty, odd] {
        assert_eq!(human_prompt(&not_a_prompt), None, "{not_a_prompt}");
    }
    // Context the editor or harness puts in front of what was typed is not part of the prompt.
    let opened = json!({"type":"text","text":"<ide_opened_file>The user opened src/main.rs in the IDE.</ide_opened_file>"});
    let reminder = json!({"type":"text","text":"  <system-reminder>be brief</system-reminder>"});
    let blocks = |blocks: Value, origin: Value| json!({"type":"user","origin":origin,"message":{"content":blocks}});
    for origin in [Value::Null, json!({"kind":"human"})] {
        let typed = blocks(json!([opened, reminder, {"type":"text","text":"rename this function"}]), origin.clone());
        assert_eq!(human_prompt(&typed).as_deref(), Some("rename this function"), "{origin}");
        assert_eq!(human_prompt(&blocks(json!([opened, reminder]), origin.clone())), None, "only injected context: {origin}");
        assert_eq!(human_prompt(&blocks(json!([opened, image()]), origin.clone())).as_deref(), Some("[image]"), "{origin}");
    }
    let f = parse(&lines(&[human("first"), with_text, tool_result("x", "out", json!({})), only_image]));
    assert_eq!(f.turns, 3);
    assert_eq!(f.recent_asks, vec!["why is this chart flat? [image]", "[image]"]);
    assert_eq!(f.search_text, "first | why is this chart flat? [image] | [image]");
    assert!(!format!("{f:?}").contains("iVBOR"), "image data is not kept");
}

#[test]
fn only_whole_words_in_a_tool_name_mean_publishing() {
    let page = "created https://www.notion.so/Plan-1a2b";
    let pages = |tool: &str| artifacts_from_result(tool, &json!({}), &json!({}), page).len();
    for reads in ["mcp__postgres__query", "mcp__postgres__list_tables", "mcp__compost__status", "mcp__create-reports__search", "mcp__x__recreated", "mcp__x__Postgres", "mcp__x__getPostgresRows", "mcp__createThings__search", "notion-create-pages", "Bash"] {
        assert_eq!(pages(reads), 0, "{reads}");
    }
    let writes = [
        "mcp__claude_ai_Notion__notion-create-pages",
        "mcp__claude_ai_Notion__notion-update-page",
        "mcp__claude_ai_Slack__slack_send_message",
        "mcp__claude-artifacts__publish_version",
        "mcp__claude-artifacts__edit_version",
        "mcp__claude_ai_Google_Docs__update_doc",
        "mcp__claude_ai_Google_Drive__copy_file",
        "mcp__notion__API-post-page",
        "mcp__x__Create_Page",
        "mcp__slack__chat_postMessage",
        "mcp__gdrive__createDocument",
        "mcp__atlassian__createJiraIssue",
        "mcp__x__editVersion",
    ];
    for writes in writes {
        assert_eq!(pages(writes), 1, "{writes}");
    }
}

#[test]
fn facts_from_prompts_titles_and_replies() {
    let recs = vec![
        human("Fix the storage ingest quotas"),
        json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":"<task-notification>x"}}),
        json!({"type":"user","message":{"content":"This session is being continued from a previous conversation"}}),
        json!({"type":"ai-title","aiTitle":"Storage quotas"}),
        human("now add tests"),
        json!({"type":"assistant","message":{"content":[{"type":"text","text":"Done. Tests pass."}]}}),
        json!({"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"subagent noise"}]}}),
    ];
    let f = parse(&lines(&recs));
    assert_eq!(f.session_id, "s1");
    assert_eq!(f.cwd, "/w");
    assert_eq!(f.branch, "feat/x");
    assert_eq!(f.title, "Storage quotas");
    assert_eq!(f.first_ask, "Fix the storage ingest quotas");
    assert_eq!(f.recent_asks, vec!["now add tests"]);
    assert_eq!(f.last_reply, "Done. Tests pass.");
    assert_eq!(f.turns, 2);
    assert_eq!(f.last_ts, parse_iso("2025-01-10T10:00:00Z").unwrap(), "only the human records carry timestamps here");
    assert!(f.search_text.contains("storage") && f.search_text.contains("tests"));
}

#[test]
fn legacy_prompts_without_origin() {
    let ok = json!({"type":"user","message":{"content":"plain typed prompt"}});
    let cmd = json!({"type":"user","message":{"content":"<command-name>/model</command-name>"}});
    let meta = json!({"type":"user","isMeta":true,"message":{"content":"caveat"}});
    assert_eq!(human_prompt(&ok).as_deref(), Some("plain typed prompt"));
    assert_eq!(human_prompt(&cmd), None);
    assert_eq!(human_prompt(&meta), None);
}

#[test]
fn file_artifacts_created_wins_over_modified() {
    let recs = vec![
        tool_use("a", "Write", json!({"file_path":"/w/new.rs"})),
        tool_result("a", "File created", json!({"type":"create","filePath":"/w/new.rs"})),
        tool_use("b", "Edit", json!({"file_path":"/w/new.rs"})),
        tool_result("b", "ok", json!({})),
        tool_use("c", "Edit", json!({"file_path":"/w/old.rs"})),
        tool_result("c", "ok", json!({})),
        tool_use("d", "Write", json!({"file_path":"/w/upd.rs"})),
        tool_result("d", "ok", json!({"type":"update","filePath":"/w/upd.rs"})),
        tool_use("e", "Edit", json!({"file_path":"/w/failed.rs"})),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"e","is_error":true,"content":"nope"}]}}),
    ];
    let f = parse(&lines(&recs));
    let got: Vec<(ArtifactKind, &str)> = f.artifacts.iter().map(|a| (a.kind, a.target.as_str())).collect();
    assert_eq!(got, vec![(ArtifactKind::FileCreated, "/w/new.rs"), (ArtifactKind::FileModified, "/w/old.rs"), (ArtifactKind::FileModified, "/w/upd.rs")]);
}

#[test]
fn git_operation_pr_and_commit() {
    let recs = vec![
        tool_use("a", "Bash", json!({"command":"gh pr create --fill"})),
        tool_result("a", "https://github.com/Org/repo/pull/18", json!({"stdout":"https://github.com/Org/repo/pull/18","gitOperation":{"pr":{"number":18,"url":"https://github.com/Org/repo/pull/18","action":"created"}}})),
        tool_use("b", "Bash", json!({"command":"git commit -m x && git push"})),
        tool_result("b", "", json!({"stdout":"[feat/y 653fee2] feat: publish basic ingest\n 2 files changed","gitOperation":{"commit":{"sha":"653fee2","kind":"committed","branch":"feat/y"}}})),
        tool_use("c", "Bash", json!({"command":"gh pr edit 18"})),
        tool_result("c", "", json!({"gitOperation":{"pr":{"number":18,"url":"https://github.com/Org/repo/pull/18","action":"edited"}}})),
    ];
    let f = parse(&lines(&recs));
    assert_eq!(f.artifacts.len(), 2, "{:?}", f.artifacts);
    assert_eq!(f.artifacts[0].label, "PR #18 edited · repo");
    assert_eq!(f.artifacts[1].label, "653fee2 feat: publish basic ingest (feat/y)");
}

#[test]
fn bash_fallback_without_git_operation() {
    let a = artifacts_from_result("Bash", &json!({"command":"git commit -m 'x'"}), &json!({}), "[main abc1234] fix: thing\n 1 file changed");
    assert_eq!(a[0].kind, ArtifactKind::Commit);
    assert_eq!(a[0].label, "abc1234 fix: thing (main)");
    let p = artifacts_from_result("Bash", &json!({"command":"gh pr create"}), &json!({}), "https://github.com/O/r/pull/7\n");
    assert_eq!(p[0].label, "PR #7 created · r");
    assert!(artifacts_from_result("Bash", &json!({"command":"ls"}), &json!({}), "[main abc1234] x").is_empty());
}

#[test]
fn published_pages_only_from_mutating_tools() {
    let notion = r#"{"pages":[{"id":"1","url":"https://app.notion.com/p/1a2b3c4d?pvs=204","properties":{"title":"Plan — Export Sync"}}]}"#;
    let a = artifacts_from_result("mcp__claude_ai_Notion__notion-create-pages", &json!({}), &json!({}), notion);
    assert_eq!(a[0].label, "Notion page: Plan — Export Sync");
    let slack = r#"{"message_link":"https:\/\/acme.slack.com\/archives\/D0A\/p17","x":1}"#;
    let s = artifacts_from_result("mcp__claude_ai_Slack__slack_send_message", &json!({}), &json!({}), slack);
    assert_eq!(s[0].target, "https://acme.slack.com/archives/D0A/p17");
    assert_eq!(s[0].label, "Slack message in D0A");
    let art = artifacts_from_result("mcp__claude-artifacts__publish_version", &json!({}), &json!({}), "live at https://claude.ai/artifact/MKQ).");
    assert_eq!(art[0].target, "https://claude.ai/artifact/MKQ");
    let read = artifacts_from_result("mcp__claude_ai_Notion__notion-search", &json!({}), &json!({}), notion);
    assert!(read.is_empty(), "search results are not artifacts");
    let other = artifacts_from_result("mcp__x__create_thing", &json!({}), &json!({}), "https://example.com/a");
    assert!(other.is_empty(), "unknown hosts are not pages");
}

#[test]
fn temp_and_claude_internal_files_are_not_artifacts() {
    let home = std::env::var("HOME").unwrap();
    for noise in ["/tmp/x.py", "/private/tmp/claude-501/s/1/scratchpad/deck.html", "/var/folders/ab/T/f"] {
        assert!(is_noise_path(noise), "{noise}");
    }
    assert!(!is_noise_path(&format!("{home}/code/app/main.rs")));
    let w = artifacts_from_result("Write", &json!({}), &json!({"type":"create","filePath":"/private/tmp/claude-501/scratch.md"}), "");
    assert!(w.is_empty());
}

#[test]
fn url_scanning_and_dates() {
    assert_eq!(urls("see https://a.b/c, and (https://d.e/f). https://a.b/c"), vec!["https://a.b/c", "https://d.e/f"]);
    assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_iso("2025-01-02T03:04:05.285Z"), Some(1735787045));
    assert_eq!(parse_iso("garbage"), None);
}
