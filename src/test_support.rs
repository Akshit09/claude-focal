//! One shared, isolated environment for tests: fake Claude home, fake `claude`, `rex`, `tmux` and editor,
//! temp store/index. Nothing touches the real ~/.claude, Rex, tmux, or the real Claude CLI.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::OnceLock;

static ROOT: OnceLock<PathBuf> = OnceLock::new();

fn script(path: &PathBuf, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

pub fn env() -> &'static PathBuf {
    ROOT.get_or_init(|| {
        let root = std::env::temp_dir().join(format!("focal-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let claude_home = root.join("claude");
        fs::create_dir_all(claude_home.join("projects/-w")).unwrap();
        fs::create_dir_all(claude_home.join("sessions")).unwrap();
        let rec = serde_json::json!({"type":"user","origin":{"kind":"human"},"message":{"content":"Fixture storage work"},"sessionId":"fixture","cwd":"/tmp","timestamp":"2025-01-10T10:00:00Z"});
        fs::write(claude_home.join("projects/-w/fixture.jsonl"), format!("{rec}\n")).unwrap();
        // Fake claude: `-p` prints a handoff card; anything else (e.g. --resume) just succeeds.
        let claude = root.join("fake-claude");
        script(&claude, r#"case "$1" in -p) cat >/dev/null; printf 'What: fixture\nState: done\nNext: ship\n';; --version) echo '0.0.0 (fake Claude Code)';; *) exit 0;; esac"#);
        // Fake rex and tmux. Each logs every call ("rex ..." / "tmux ...") to calls.log. The pane
        // "block:host" / "%7" launched the test process (its $PPID), so it hosts anything the test
        // spawns; "block:gone" / "%9" no longer exist; "block:cnf" / "%cnf" fail with a wrapper's
        // "command not found"; "%nc" has no client to switch; a window named FAILME fails.
        // A file panes/<pane id> holding a pid adds a pane that launched that pid (see `own_pane`).
        let rex = root.join("fake-rex");
        let tmux = root.join("fake-tmux");
        let log = root.join("calls.log");
        let panes = root.join("panes");
        fs::create_dir_all(&panes).unwrap();
        script(&rex, &format!(r#"echo "rex $*" >> '{log}'
case "$1 $2" in
  "block list") more=""; for f in '{panes}'/block:*; do [ -f "$f" ] && more="$more,{{\"block_id\":\"${{f##*/}}\",\"flavor\":\"com.superlogical.terminal.shell\"}}"; done
    echo '{{"blocks":[{{"block_id":"block:other","flavor":"com.superlogical.terminal.shell"}},{{"block_id":"block:host","flavor":"com.superlogical.terminal.shell"}},{{"block_id":"block:web","flavor":"com.example.browser"}}'"$more"']}}';;
  "block call") if [ -f '{panes}'/"$6" ]; then echo "{{\"child\":{{\"pid\":$(cat '{panes}'/"$6")}}}}"; else case "$*" in *block:host*) echo "{{\"child\":{{\"pid\":$PPID}}}}";; *) echo '{{"child":{{"pid":1}}}}';; esac; fi;;
  "block close") case "$3" in block:gone) echo "Error: block target \"block:gone\" not found" >&2; exit 1;; block:cnf) echo "sh: rex-helper: command not found" >&2; exit 127;; esac;;
esac
case "$*" in *FAILME*) echo "no window for you" >&2; exit 1;; esac"#, log = log.display(), panes = panes.display()));
        script(&tmux, &format!(r#"echo "tmux $*" >> '{log}'
case "$1" in
  list-panes) echo '%0 1'; echo "%7 $PPID"; for f in '{panes}'/%*; do [ -f "$f" ] && echo "${{f##*/}} $(cat "$f")"; done;;
  kill-pane) case "$3" in %9) echo "can't find pane: %9" >&2; exit 1;; %cnf) echo "sh: tmux-helper: command not found" >&2; exit 127;; esac;;
  switch-client) case "$3" in %nc) echo "no current client" >&2; exit 1;; esac;;
esac
case "$*" in *FAILME*) echo "no window for you" >&2; exit 1;; esac"#, log = log.display(), panes = panes.display()));
        let editor = root.join("fake-editor");
        // Writes above the marker line, as a person does (a file without the marker is not saved).
        script(&editor, r#"{ printf 'edited by test\n'; cat "$1"; } > "$1.new" && mv "$1.new" "$1""#);
        // SAFETY (edition 2021: set_var is safe): set once, before any test reads them.
        std::env::set_var("CLAUDE_CONFIG_DIR", &claude_home);
        std::env::set_var("FOCAL_STORE", root.join("store.json"));
        std::env::set_var("FOCAL_INDEX", root.join("index.json"));
        std::env::set_var("FOCAL_CLAUDE", &claude);
        std::env::set_var("VISUAL", &editor);
        std::env::set_var("FOCAL_REX", &rex);
        std::env::set_var("FOCAL_TMUX", &tmux);
        // The machine running the tests may itself be inside tmux or Rex.
        for var in ["REX_BLOCK", "TMUX", "TMUX_PANE"] {
            std::env::remove_var(var);
        }
        root
    })
}

/// Every call the fake rex and tmux received, as "rex block close block:host" / "tmux kill-pane -t %7".
pub fn calls() -> Vec<String> {
    std::fs::read_to_string(env().join("calls.log")).unwrap_or_default().lines().map(str::to_string).collect()
}

/// Tell the fake tmux and rex of a pane whose own program is `pid` (as when focal resumed a
/// session into a window of its own). Returns the pane's (tmux, Rex) ids.
pub fn own_pane(pid: i32) -> (String, String) {
    let ids = (format!("%own{pid}"), format!("block:own{pid}"));
    for id in [&ids.0, &ids.1] {
        fs::write(env().join("panes").join(id), pid.to_string()).unwrap();
    }
    ids
}
