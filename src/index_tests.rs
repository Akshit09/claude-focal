use super::*;
use crate::transcript::tests::{parse, varied_text};
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::Write;

/// Counts the bytes each thread holds, so a test can assert on the memory its own work needed
/// (a hard measure, unlike timing; other tests running at the same moment do not disturb it).
struct Counting;

thread_local! {
    static HELD: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

fn count(change: isize) {
    let _ = HELD.try_with(|held| {
        held.set(held.get() + change);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(held.get())));
    });
}

#[allow(unused_unsafe)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(-(layout.size() as isize));
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size as isize - layout.size() as isize);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Run `work` and return its result with the most extra bytes this thread held while it ran.
fn peak_during<T>(work: impl FnOnce() -> T) -> (T, usize) {
    let before = HELD.with(Cell::get);
    PEAK.with(|peak| peak.set(before));
    let out = work();
    (out, (PEAK.with(Cell::get) - before).max(0) as usize)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("focal-idx-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn ask(text: &str) -> String {
    format!("{}\n", json!({"type":"user","origin":{"kind":"human"},"message":{"content":text}}))
}

fn append(file: &Path, text: &str) {
    fs::OpenOptions::new().append(true).open(file).unwrap().write_all(text.as_bytes()).unwrap();
}

#[test]
fn incremental_refresh() {
    let home = scratch("home");
    let dir = home.join("projects/-w");
    fs::create_dir_all(dir.join("sub")).unwrap();
    let file = dir.join("s1.jsonl");
    fs::write(&file, "{\"type\":\"ai-title\",\"aiTitle\":\"First\",\"sessionId\":\"s1\"}\n").unwrap();
    fs::write(dir.join("notes.txt"), "x").unwrap();
    let files = transcript_files(&home);
    assert_eq!(files, vec![file.clone()]);
    let (idx, read) = Index::default().refreshed(&files);
    assert_eq!((read, idx.sessions["s1"].facts.title.as_str()), (1, "First"));
    let (same, read) = idx.refreshed(&files);
    assert_eq!(read, 0);
    fs::write(&file, "{\"type\":\"ai-title\",\"aiTitle\":\"Second title\",\"sessionId\":\"s1\"}\n").unwrap();
    let (changed, read) = same.refreshed(&files);
    assert_eq!((read, changed.sessions["s1"].facts.title.as_str()), (1, "Second title"));
    let cache = home.join("cache/index.json");
    changed.save(&cache).unwrap();
    let loaded = Index::load(&cache);
    assert_eq!(loaded.sessions.len(), 1);
    assert_eq!(loaded.refreshed(&files).1, 0, "a loaded cache is trusted for unchanged files");
    assert!(Index::load(&home.join("missing.json")).sessions.is_empty());
    // A file that cannot be read is left out, not fatal.
    let gone = dir.join("gone.jsonl");
    assert_eq!(loaded.refreshed(&[gone, dir.join("sub")]).0.sessions.len(), 0);
    fs::remove_dir_all(home).ok();
}

#[test]
fn a_cache_in_an_old_format_is_rebuilt() {
    let dir = scratch("old");
    let file = dir.join("o1.jsonl");
    fs::write(&file, ask("still here")).unwrap();
    let meta = fs::metadata(&file).unwrap();
    let cache = dir.join("index.json");
    // What focal 0.3 wrote: no version, and facts from a parser that has since changed. Size and
    // time match the file, so trusting it would keep the stale facts forever.
    let old = json!({"sessions":{"o1":{"path":file,"size":meta.len(),"mtime":mtime_of(&meta),"facts":{"session_id":"o1","title":"stale","turns":99}}}});
    for stored in [old.to_string(), format!("[{},{}]", VERSION + 1, old["sessions"]), "[2,{\"o1\":7}]".to_string(), "not json".to_string(), String::new()] {
        fs::write(&cache, &stored).unwrap();
        let loaded = Index::load(&cache);
        assert!(loaded.sessions.is_empty(), "{stored}");
        let (rebuilt, read) = loaded.refreshed(std::slice::from_ref(&file));
        assert_eq!((read, rebuilt.sessions["o1"].facts.turns, rebuilt.sessions["o1"].facts.title.as_str()), (1, 1, ""));
        rebuilt.save(&cache).unwrap();
        assert_eq!(Index::load(&cache).sessions["o1"].facts.first_ask, "still here");
    }
    fs::remove_dir_all(dir).ok();
}

#[test]
fn a_growing_file_gives_the_same_facts_as_reading_it_whole() {
    let dir = scratch("grow");
    let file = dir.join("g1.jsonl");
    let files = vec![file.clone()];
    let text = varied_text();
    let bytes = text.as_bytes();
    let mut out = fs::File::create(&file).unwrap();
    let mut index = Index::default();
    let mut written = 0;
    // Grow the file a few hundred bytes at a time, stopping mid-line most of the time.
    for cut in (1..bytes.len()).step_by(331).chain([bytes.len()]) {
        out.write_all(&bytes[written..cut]).unwrap();
        written = cut;
        index = index.refreshed(&files).0;
        // Through the cache file, as a later run would see it.
        let cache = dir.join("index.json");
        index.save(&cache).unwrap();
        index = Index::load(&cache);
        let complete = bytes[..cut].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let entry = &index.sessions["g1"];
        assert_eq!(entry.offset, complete as u64, "only whole lines are taken (file is {cut} bytes)");
        assert_eq!(entry.facts, parse(&text[..complete]), "file is {cut} bytes");
    }
    assert_eq!(index.sessions["g1"].facts, parse(&text));
    assert_eq!(index.sessions["g1"].calls.len(), 2, "only the two unanswered calls are remembered");
    fs::remove_dir_all(dir).ok();
}

#[test]
fn appended_lines_are_resumed_and_rewrites_start_over() {
    let dir = scratch("resume");
    let file = dir.join("r1.jsonl");
    let files = vec![file.clone()];
    fs::write(&file, ask("one") + &ask("two")).unwrap();
    let (mut index, _) = Index::default().refreshed(&files);
    assert_eq!(index.sessions["r1"].facts.turns, 2);
    // Mark the cached facts: reading on from the offset keeps the mark, starting over cannot.
    let marked = |index: &Index| {
        let mut next = index.clone();
        next.sessions.get_mut("r1").unwrap().facts.branch = "kept".into();
        next
    };
    let state = |index: &Index| {
        let c = &index.sessions["r1"];
        (c.facts.turns, c.facts.branch.clone(), c.facts.recent_asks.last().cloned().unwrap_or_default())
    };
    // Appended: one complete line and the start of another.
    append(&file, &(ask("three") + "{\"type\":\"user\",\"origin\":{\"kind\":\"human\"},\"message\":{\"content\":\"fo"));
    let (grown, read) = marked(&index).refreshed(&files);
    assert_eq!((read, state(&grown)), (1, (3, "kept".to_string(), "three".to_string())), "only the new complete line was read");
    assert_eq!(grown.sessions["r1"].offset, (ask("one") + &ask("two") + &ask("three")).len() as u64);
    // The unfinished line is completed.
    append(&file, "ur\"}}\n");
    let (finished, read) = grown.refreshed(&files);
    assert_eq!((read, state(&finished)), (1, (4, "kept".to_string(), "four".to_string())));
    // Cut short (shorter than what was parsed): read again from the start.
    fs::write(&file, ask("only")).unwrap();
    let (cut, read) = finished.refreshed(&files);
    assert_eq!((read, state(&cut), cut.sessions["r1"].facts.first_ask.as_str()), (1, (1, String::new(), String::new()), "only"));
    // Replaced by something longer with a different beginning: read again from the start.
    index = marked(&cut);
    fs::write(&file, ask("a different beginning") + &ask("x") + &ask("y")).unwrap();
    let (replaced, read) = index.refreshed(&files);
    assert_eq!((read, state(&replaced), replaced.sessions["r1"].facts.first_ask.as_str()), (1, (3, String::new(), "y".to_string()), "a different beginning"));
    // Same beginning and longer, but the end of the parsed part changed: read again from the start.
    let long = "z".repeat(2000);
    fs::write(&file, ask("same start") + &ask(&long) + &ask("tail one")).unwrap();
    let (base, _) = replaced.refreshed(&files);
    fs::write(&file, ask("same start") + &ask(&long) + &ask("tail two") + &ask("more")).unwrap();
    let (changed, read) = marked(&base).refreshed(&files);
    assert_eq!((read, state(&changed)), (1, (4, String::new(), "more".to_string())));
    assert!(!changed.sessions["r1"].facts.search_text.contains("tail one"));
    fs::remove_dir_all(dir).ok();
}

fn twin(file: &Path, text: &str, secs: u64) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, ask(text)).unwrap();
    fs::File::options().write(true).open(file).unwrap().set_modified(UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
}

#[test]
fn the_newest_of_two_files_with_one_id_wins() {
    let dir = scratch("twins");
    let (old, new) = (dir.join("a/t1.jsonl"), dir.join("b/t1.jsonl"));
    twin(&old, "older", 1_000);
    twin(&new, "newer", 2_000);
    for order in [[old.clone(), new.clone()], [new.clone(), old.clone()]] {
        // What the screen holds: every transcript reported as read, applied in order (App::poll_index).
        let mut screen: BTreeMap<String, String> = BTreeMap::new();
        let mut index = Index::default();
        for pass in 1..=3 {
            let (next, read) = index.refreshed_with(&order, |id, entry| {
                screen.insert(id.to_string(), entry.facts.first_ask.clone());
            });
            assert_eq!(next.sessions["t1"].facts.first_ask, "newer", "pass {pass}");
            assert_eq!(screen["t1"], "newer", "the screen ends pass {pass} with the winner");
            assert_eq!(read, usize::from(pass == 1), "the older twin is never read (pass {pass})");
            index = next;
        }
        // The other file becomes the newest: it takes over, on the screen too.
        twin(&old, "older, now the newest", 3_000);
        let (next, read) = index.refreshed_with(&order, |id, entry| {
            screen.insert(id.to_string(), entry.facts.first_ask.clone());
        });
        assert_eq!((read, next.sessions["t1"].facts.first_ask.as_str(), screen["t1"].as_str()), (1, "older, now the newest", "older, now the newest"));
        twin(&old, "older", 1_000);
    }
    fs::remove_dir_all(dir).ok();
}

#[test]
fn memory_does_not_grow_with_the_transcript() {
    let dir = scratch("big");
    let file = dir.join("big.jsonl");
    // One exchange of about 100 KB: a prompt, a file written, its result, and a prompt with an image.
    let body = "fn f() { /* forty kilobytes of file */ }\n".repeat(1000);
    let exchange = [
        json!({"type":"user","origin":{"kind":"human"},"message":{"content":"write the next file"},"sessionId":"big","cwd":"/w","timestamp":"2025-01-10T10:00:00.000Z"}),
        json!({"type":"assistant","timestamp":"2025-01-10T10:00:05.000Z","message":{"content":[{"type":"text","text":"Writing it."},{"type":"tool_use","id":"w","name":"Write","input":{"file_path":"/w/big.rs","content":body}}]}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"w","content":"File created"}]},"toolUseResult":{"type":"create","filePath":"/w/big.rs","content":body}}),
        json!({"type":"user","origin":{"kind":"human"},"message":{"content":[{"type":"text","text":"like this"},{"type":"image","source":{"type":"base64","data":"QUJD".repeat(5000)}}]}}),
    ]
    .iter()
    .map(|r| format!("{r}\n"))
    .collect::<String>();
    let rounds = 320;
    let mut out = std::io::BufWriter::new(fs::File::create(&file).unwrap());
    for _ in 0..rounds {
        out.write_all(exchange.as_bytes()).unwrap();
    }
    drop(out);
    let size = fs::metadata(&file).unwrap().len() as usize;
    assert!(size > 30 * 1024 * 1024, "the fixture is big: {size}");
    let files = vec![file.clone()];
    let ((index, read), peak) = peak_during(|| Index::default().refreshed(&files));
    let facts = &index.sessions["big"].facts;
    assert_eq!((read, facts.turns, facts.artifacts.len(), index.sessions["big"].calls.len()), (1, rounds * 2, 1, 0));
    assert!(peak < 1024 * 1024, "reading {size} bytes held up to {peak} bytes at once");
    // One more exchange: only it is read, in even less memory.
    append(&file, &exchange);
    let ((grown, read), peak) = peak_during(|| index.refreshed(&files));
    assert_eq!((read, grown.sessions["big"].facts.turns, grown.sessions["big"].offset as usize), (1, rounds * 2 + 2, size + exchange.len()));
    assert!(peak < 1024 * 1024, "reading one more exchange held up to {peak} bytes");
    // The cache entry stays small however long the transcript is.
    let cache = dir.join("index.json");
    grown.save(&cache).unwrap();
    let cached = fs::metadata(&cache).unwrap().len();
    assert!(cached < 16 * 1024, "cache entry is {cached} bytes");
    fs::remove_dir_all(dir).ok();
}
