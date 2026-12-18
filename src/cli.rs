//! Plain commands: `focal ls|search|config` and the scriptable twins of the screen's actions
//! (`park`, `close`, `resume`, `open`, `card`). Each verb calls the same App method the screen calls, so
//! scripts and the end-to-end checks exercise the real behaviour.

use crate::app::App;
use crate::discover::{Session, State};
use crate::{config, index, paths, store, ui};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};

pub const USAGE: &str = "focal — a focused Claude Code session manager

usage:
  focal                    open the interactive screen (press ? for keys)
  focal ls [--json]        running and parked sessions (--json: every known session, for scripts)
  focal search WORDS       search every session (titles, prompts, notes, cards, projects, artifacts)
  focal park SESSION       stop an idle session and its child processes; it stays resumable
  focal close SESSION      work is done: stop it, mark it closed, and close its pane if that
                           pane was just Claude (a shell's pane stays open)
  focal resume SESSION     reopen a session: in a new tmux or Rex window; in any other
                           terminal the command to run is printed
  focal open SESSION       jump to its pane if it is running (tmux, Rex), otherwise resume it
  focal card SESSION       write its AI handoff card now (about 11,000 input tokens with Claude)
  focal doctor             check that focal can do its job here: Claude Code, terminal, files
  focal config [--init]    show the settings in effect, or write a commented settings file
  focal --version

SESSION is a session id (or its first characters), or words from its name if they match only one.

files:
  ~/.config/focal/config.toml   settings (optional): AI cards on/off, model or custom command, park idle time
  ~/.config/focal/store.json    your table: projects, aims, notes, cards, parked and closed sessions
  ~/.cache/focal/index.json     parse cache, safe to delete

environment:
  FOCAL_PARK_AFTER=4h   idle time before a session is suggested for parking (overrides the settings file)
  FOCAL_CONFIG, FOCAL_STORE, FOCAL_INDEX   file locations
  FOCAL_CLAUDE, FOCAL_REX, FOCAL_TMUX      paths of the claude, rex and tmux commands";

/// How long a scripted verb waits for its background work beyond the card timeout.
const JOB_GRACE: Duration = Duration::from_secs(60);

/// Settings and table are read first, so a mistake in either stops focal with a clear message
/// before anything is shown or changed.
pub fn new_app() -> Result<App, String> {
    let config = config::Config::load(&paths::config_file())?;
    let store = store::Store::load(&paths::store_file()).map_err(|e| e.0)?;
    Ok(App::with_config(store, index::Index::load(&paths::index_file()), config))
}

fn load_app() -> Result<App, String> {
    let mut app = new_app()?;
    app.refresh();
    Ok(app)
}

/// `focal config`: show what is in effect; `--init` writes the commented defaults (never overwrites).
pub fn config_command(args: &[String], path: &Path) -> Result<(), String> {
    match args.get(1).map(String::as_str) {
        Some("--init") => {
            if path.exists() {
                return Err(format!("{} already exists; edit it, or delete it first", path.display()));
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            }
            std::fs::write(path, config::TEMPLATE).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            println!("wrote {}", path.display());
        }
        Some(other) => return Err(format!("unknown option '{other}' (use: focal config [--init])")),
        None => {
            let config = config::Config::load(path)?;
            let source = if path.exists() { path.display().to_string() } else { format!("defaults (no file at {}; create one with: focal config --init)", path.display()) };
            println!("settings from: {source}\n\n{}", config.describe());
        }
    }
    Ok(())
}

pub fn print_rows(app: &App, ids: &[(String, String)]) {
    for (id, via) in ids {
        let Some(s) = app.session(id) else { continue };
        let project = s.entry.project.as_ref().and_then(|p| app.store.projects.get(p)).map(|p| p.name.as_str()).unwrap_or("-");
        println!("{:<9} {:<46} {:>5} {:>6}  {:<20} {}", s.status(), ui::clipw(&s.display_name(), 46), ui::ago(s.idle_secs(app.now)), ui::mb(s.footprint()), ui::clipw(project, 20), &s.id[..8.min(s.id.len())]);
        if !via.is_empty() {
            println!("          ↳ {via}");
        }
    }
}

/// Every known session as JSON, for scripts and the end-to-end checks.
pub fn sessions_json(app: &App) -> Value {
    let rows: Vec<Value> = app
        .sessions
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "name": s.display_name(),
                "state": s.state().name(),
                "status": s.status(),
                "pid": s.live.as_ref().map(|l| l.pid),
                "children": s.live.as_ref().map(|l| l.children),
                "footprint_bytes": s.footprint(),
                "idle_secs": s.idle_secs(app.now),
                "cwd": s.cwd(),
                "project": s.entry.project,
                "has_card": !s.entry.summary.is_empty(),
                "suggest_park": s.should_park(app.now, app.park_after),
                "artifacts": s.facts.artifacts.len(),
                "turns": s.facts.turns,
            })
        })
        .collect();
    json!({ "sessions": rows, "park_after_secs": app.park_after })
}

/// Resolve SESSION. A full id always wins. Otherwise every session whose id starts with the text
/// *or* whose name contains all its words is a candidate, and exactly one candidate is required:
/// "add" must never quietly pick a session whose id happens to start with `add` over one named "Add…".
pub fn pick(app: &App, query: &str) -> Result<String, String> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Err("which session? give an id (or its first characters) or words from its name".into());
    }
    if let Some(exact) = app.sessions.iter().find(|s| s.id.to_lowercase() == q) {
        return Ok(exact.id.clone());
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    let found: Vec<&Session> = app
        .sessions
        .iter()
        .filter(|s| s.id.to_lowercase().starts_with(&q) || words.iter().all(|w| s.display_name().to_lowercase().contains(w)))
        .collect();
    match found.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => Err(format!("no session matches '{query}'")),
        many => {
            let names: Vec<String> = many.iter().take(5).map(|s| format!("{} ({})", ui::clipw(&s.display_name(), 30), &s.id[..8.min(s.id.len())])).collect();
            Err(format!("'{query}' matches {} sessions: {}; use the full id", many.len(), names.join(", ")))
        }
    }
}

/// Let the background work a verb started (stopping processes, writing a card) finish.
fn wait_jobs(app: &mut App) -> Result<(), String> {
    // A card may legitimately take up to its configured timeout; stopping a tree takes seconds.
    let limit = Duration::from_secs(app.config.cards.timeout_secs) + JOB_GRACE;
    let start = Instant::now();
    loop {
        app.poll_jobs();
        if app.busy.is_empty() {
            return Ok(());
        }
        if start.elapsed() > limit {
            return Err(format!("still working after {}s: {:?}", limit.as_secs(), app.busy.values().collect::<Vec<_>>()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Run one scripted verb on an App. Ok carries the message to print; Err is a refusal or failure.
/// The refusal checks are the same ones the screen uses, so a script can never do more than a key.
pub fn act(app: &mut App, verb: &str, query: &str) -> Result<String, String> {
    let id = pick(app, query)?;
    let session = app.session(&id).cloned().ok_or("session disappeared")?;
    // The process this verb is about to stop, by identity, so success can be checked afterwards.
    let target = session.live.as_ref().and_then(|l| app.table.get(&l.pid).map(|p| (p.pid, p.start)));
    app.message.clear();
    match verb {
        "park" => {
            crate::actions::check_parkable(&session).map_err(|e| e.0)?;
            app.park(std::slice::from_ref(&id));
        }
        "close" => {
            crate::actions::check_closable(&session).map_err(|e| e.0)?;
            app.close(std::slice::from_ref(&id));
        }
        "resume" => app.resume(&id),
        "open" => app.open(&id),
        "card" => app.summarize(&id),
        other => return Err(format!("unknown action '{other}'")),
    }
    let first = app.message.clone();
    wait_jobs(app)?;
    // A plain terminal: nothing was started; the answer is the command itself, ready to paste.
    if let Some(line) = first.strip_prefix(crate::app::RUN_THIS) {
        return Ok(line.to_string());
    }
    let entry = app.store.sessions.get(&id).cloned().unwrap_or_default();
    let done = match verb {
        "park" => entry.parked,
        "close" => entry.closed,
        "resume" => first.starts_with("resumed") && !entry.parked && !entry.closed,
        "open" => true, // jumped, resumed, or told where it is; a failure starts with ✗
        _ => app.message.contains("card written") && !entry.summary.is_empty(),
    };
    let message = if app.message.is_empty() { first } else { app.message.clone() };
    // "Recorded" is not "stopped": never report success while the process is still running.
    if let (true, "park" | "close", Some((pid, start))) = (done, verb, target) {
        if crate::procs::same(pid, start) {
            return Err(format!("recorded as {verb}ed, but process {pid} is still running"));
        }
    }
    if done && !message.starts_with('✗') {
        Ok(message)
    } else {
        Err(message.trim_start_matches("✗ ").to_string())
    }
}

/// Flags each command accepts; anything else is a mistake worth stopping for, not ignoring.
fn check_flags(verb: &str, args: &[String]) -> Result<(), String> {
    let allowed: &[&str] = match verb {
        "ls" => &["--json"],
        "config" => &["--init"],
        _ => &[],
    };
    match args.iter().skip(1).find(|a| a.starts_with("--") && !allowed.contains(&a.as_str())) {
        Some(bad) => Err(format!("unknown option '{bad}' for `focal {verb}`")),
        None => Ok(()),
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let verb = args[0].as_str();
    check_flags(verb, args)?;
    if verb == "config" {
        return config_command(args, &paths::config_file());
    }
    if verb == "doctor" {
        return crate::doctor::run();
    }
    match verb {
        "ls" => {
            let app = load_app()?;
            if let Some(warning) = app.health.warning() {
                eprintln!("focal: warning: {warning}");
            }
            if args.get(1).map(String::as_str) == Some("--json") {
                println!("{}", sessions_json(&app));
                return Ok(());
            }
            let ids: Vec<(String, String)> = app.sessions.iter().filter(|s| matches!(s.state(), State::Running | State::Parked)).map(|s| (s.id.clone(), String::new())).collect();
            print_rows(&app, &ids);
            let running: Vec<_> = app.sessions.iter().filter(|s| s.live.is_some()).collect();
            println!("\n{} running using {}, {} suggested for parking (idle ≥ {})", running.len(), ui::mb(running.iter().map(|s| s.footprint()).sum()), app.recommended().len(), ui::ago(app.park_after));
        }
        "search" => {
            let mut app = load_app()?;
            app.query = args[1..].join(" ");
            let hits: Vec<(String, String)> = app.search_hits().into_iter().map(|h| (h.id, h.via)).collect();
            print_rows(&app, &hits);
            println!("\n{} match(es)", hits.len());
        }
        "park" | "close" | "resume" | "open" | "card" => {
            let mut app = load_app()?;
            println!("{}", act(&mut app, verb, &args[1..].join(" "))?);
        }
        other => return Err(format!("unknown command '{other}'\n\n{USAGE}")),
    }
    Ok(())
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
