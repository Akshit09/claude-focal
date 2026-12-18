//! Transcript indexing on its own thread, so the screen never waits for a long first run or a
//! huge file. The plain commands do not use this: they index before they act (see `App::refresh`).

use crate::index::{self, Cached, Index};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

pub enum Update {
    /// One transcript was read (new or changed).
    Read(String, Box<Cached>),
    /// A pass over every transcript finished: the ids that exist now.
    Done(Vec<String>),
}

pub struct Indexer {
    claude_home: PathBuf,
    cache: PathBuf,
    ask: Sender<()>,
    pub updates: Receiver<Update>,
    /// A pass has been asked for and has not finished.
    pub running: bool,
    /// No pass has finished yet.
    pub first: bool,
    /// The worker thread is gone; the next request starts another.
    pub stopped: bool,
}

/// The worker thread: one pass over every transcript each time it is asked.
fn worker(known: Index, claude_home: PathBuf, cache: PathBuf) -> (Sender<()>, Receiver<Update>) {
    let (ask, asked) = channel::<()>();
    let (tx, updates) = channel();
    std::thread::spawn(move || {
        let mut index = known;
        // Ends when the screen closes or replaces this worker (its ends of the channels are dropped).
        while asked.recv().is_ok() {
            let (next, read) = index.refreshed_with(&index::transcript_files(&claude_home), |id, entry| {
                let _ = tx.send(Update::Read(id.to_string(), Box::new(entry.clone())));
            });
            if read > 0 {
                // Only a cache: if it cannot be written, the next start indexes again.
                let _ = next.save(&cache);
            }
            index = next;
            if tx.send(Update::Done(index.sessions.keys().cloned().collect())).is_err() {
                break;
            }
        }
    });
    (ask, updates)
}

impl Indexer {
    /// Start the thread with what is already known, and ask for a first pass.
    pub fn start(known: &Index, claude_home: PathBuf, cache: PathBuf) -> Indexer {
        let (ask, updates) = worker(known.clone(), claude_home.clone(), cache.clone());
        let mut indexer = Indexer { claude_home, cache, ask, updates, running: false, first: true, stopped: false };
        indexer.request(known);
        indexer
    }

    /// Ask for another pass, unless one is still running. If the worker has stopped, a new one
    /// is started from what the screen knows.
    pub fn request(&mut self, known: &Index) {
        if self.running {
            return;
        }
        if self.stopped || self.ask.send(()).is_err() {
            (self.ask, self.updates) = worker(known.clone(), self.claude_home.clone(), self.cache.clone());
            self.stopped = false;
            let _ = self.ask.send(());
        }
        self.running = true;
    }
}

#[cfg(test)]
mod tests {
    use super::Update;
    use crate::app::{App, Row};
    use crate::index::Index;
    use crate::store::Store;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, UNIX_EPOCH};

    /// An App indexing its own empty Claude home in the background, as the screen does.
    fn screen(name: &str) -> (App, PathBuf) {
        let root = crate::test_support::env();
        let home = root.join(format!("indexer-{name}"));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(home.join("projects/-a")).unwrap();
        fs::create_dir_all(home.join("projects/-b")).unwrap();
        let mut a = App::new(Store::default(), Index::default());
        a.store_path = root.join(format!("store-indexer-{name}.json"));
        let _ = fs::remove_file(&a.store_path);
        a.store_stamp = None;
        a.index_in_background(home.clone(), home.join("index.json"));
        pass(&mut a); // the first pass, over the still empty home, ends before a test adds files
        (a, home)
    }

    fn transcript(file: &Path, ask: &str, modified_secs: u64) {
        let rec = serde_json::json!({"type":"user","origin":{"kind":"human"},"message":{"content":ask},"timestamp":"2025-01-10T10:00:00Z"});
        fs::write(file, format!("{rec}\n")).unwrap();
        fs::File::options().write(true).open(file).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(modified_secs)).unwrap();
    }

    /// Ask for a pass and take in its results, as the screen's loop does.
    fn pass(a: &mut App) {
        a.refresh();
        let start = Instant::now();
        while a.indexing() && start.elapsed() < Duration::from_secs(20) {
            a.poll_index();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!a.indexing(), "the pass finished");
    }

    #[test]
    fn the_screen_indexes_in_the_background() {
        crate::test_support::env();
        let mut a = App::new(Store::default(), Index::default());
        a.store_path = crate::test_support::env().join("store-indexer.json");
        a.store_stamp = None;
        a.index_in_background(crate::paths::claude_home(), crate::paths::index_file());
        assert!(a.message.starts_with("indexing"), "{}", a.message);
        a.refresh();
        assert!(a.index.sessions.is_empty(), "refresh no longer waits for transcripts once the indexer runs");
        a.index.sessions.insert("deleted".into(), Default::default());
        let start = Instant::now();
        while a.message.starts_with("indexing") && start.elapsed() < Duration::from_secs(20) {
            a.poll_index();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(a.message.contains("sessions indexed"), "{}", a.message);
        assert_eq!(a.session("fixture").map(|s| s.facts.first_ask.as_str()), Some("Fixture storage work"), "results reach the list");
        assert!(!a.index.sessions.contains_key("deleted"), "a transcript that no longer exists leaves the list");
        assert!(!a.poll_index(), "nothing new");
        // A later refresh asks for another pass, which finds nothing new.
        pass(&mut a);
        assert!(a.index.sessions.contains_key("fixture"));
    }

    #[test]
    fn the_screen_shows_the_newest_of_two_files_on_every_pass() {
        let (mut a, home) = screen("twins");
        transcript(&home.join("projects/-a/t1.jsonl"), "older", 1_000);
        transcript(&home.join("projects/-b/t1.jsonl"), "newer", 2_000);
        for n in 1..=3 {
            pass(&mut a);
            assert_eq!(a.index.sessions["t1"].facts.first_ask, "newer", "pass {n}");
        }
        // The other folder's file becomes the newest: the screen follows.
        transcript(&home.join("projects/-a/t1.jsonl"), "older, now the newest", 3_000);
        for n in 1..=2 {
            pass(&mut a);
            assert_eq!(a.index.sessions["t1"].facts.first_ask, "older, now the newest", "pass {n}");
        }
    }

    #[test]
    fn a_stopped_worker_is_noticed_and_replaced() {
        let (mut a, home) = screen("stopped");
        transcript(&home.join("projects/-a/d1.jsonl"), "before", 1_000);
        pass(&mut a);
        assert!(a.index.sessions.contains_key("d1"));
        // The worker is gone: its end of the channel is closed.
        a.indexer_mut().unwrap().updates = std::sync::mpsc::channel::<Update>().1;
        a.refresh();
        assert!(a.indexing(), "a pass was asked for");
        assert!(!a.poll_index());
        assert_eq!(a.message, "✗ indexing stopped; press g to retry");
        assert!(!a.indexing(), "the screen does not wait for a worker that is gone");
        a.message.clear();
        a.poll_index();
        assert!(a.message.is_empty(), "said once, not on every tick");
        // The next refresh (the g key, or the timer) starts a new worker.
        transcript(&home.join("projects/-a/d2.jsonl"), "after", 2_000);
        pass(&mut a);
        assert!(a.index.sessions.contains_key("d1") && a.index.sessions.contains_key("d2"), "{:?}", a.index.sessions.keys());
        assert!(!a.message.starts_with('✗'), "{}", a.message);
    }

    #[test]
    fn the_selection_stays_on_its_row_while_results_arrive() {
        let (mut a, home) = screen("select");
        pass(&mut a);
        for (id, at) in [("s1", 100), ("s2", 200)] {
            assert!(a.update(|st| st.with_entry(id, |e| {
                e.parked = true;
                e.parked_at = at;
            })));
        }
        let row_of = |a: &App, id: &str| a.rows().iter().position(|r| *r == Row::Session(id.into())).unwrap();
        assert!(row_of(&a, "s2") < row_of(&a, "s1"), "the later one is listed first: {:?}", a.rows());
        a.sel = row_of(&a, "s1");
        // s1's transcript arrives with newer activity: it moves above s2.
        transcript(&home.join("projects/-a/s1.jsonl"), "work on s1", 5_000);
        pass(&mut a);
        assert!(row_of(&a, "s1") < row_of(&a, "s2"), "the rows were reordered: {:?}", a.rows());
        assert_eq!(a.rows()[a.sel], Row::Session("s1".into()), "the cursor followed its session");
        // A selected row that disappears: the cursor stays in range.
        a.sel = a.rows().len() - 1;
        assert!(a.update(|st| st.with_entry("s1", |e| e.parked = false)));
        fs::remove_file(home.join("projects/-a/s1.jsonl")).unwrap();
        pass(&mut a);
        assert!(a.sel < a.rows().len());
    }
}
