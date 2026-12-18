//! focal — Claude Code session manager.

mod actions;
mod app;
mod cli;
mod config;
mod discover;
mod doctor;
mod find;
mod index;
mod indexer;
mod keys;
mod model;
mod paths;
mod procs;
mod store;
mod term;
mod transcript;
mod ui;

#[cfg(test)]
mod test_support;

use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use ratatui::crossterm::execute;
use std::time::{Duration, Instant};

const REFRESH_EVERY: Duration = Duration::from_secs(5);

fn tui() -> Result<(), String> {
    let mut app = cli::new_app()?;
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    // Shows what the cache already knows at once; transcripts are read on another thread.
    app.index_in_background(paths::claude_home(), paths::index_file());
    app.refresh();
    let mut last = Instant::now();
    let mut hits = ui::Hits::new();
    while !app.quit {
        app.poll_jobs();
        app.poll_index();
        terminal.draw(|f| hits = ui::draw(f, &app)).map_err(|e| e.to_string())?;
        if event::poll(Duration::from_millis(250)).map_err(|e| e.to_string())? {
            match event::read().map_err(|e| e.to_string())? {
                Event::Key(k) if k.kind == KeyEventKind::Press => keys::key(&mut app, k),
                Event::Mouse(m) => keys::mouse(&mut app, m, &hits),
                _ => {}
            }
        }
        if let Some(job) = app.external.take() {
            let _ = execute!(std::io::stdout(), DisableMouseCapture);
            ratatui::restore();
            app.finish_external(job);
            terminal = ratatui::init();
            let _ = execute!(std::io::stdout(), EnableMouseCapture);
            terminal.clear().map_err(|e| e.to_string())?;
        }
        if last.elapsed() >= REFRESH_EVERY && app.popup.is_none() {
            app.refresh();
            last = Instant::now();
        }
    }
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    // Resume in a plain terminal: the command is the last line printed, whole, ready to copy.
    if let Some(line) = app.run_this.take() {
        eprintln!("{}", app::RUN_THIS.trim_end());
        println!("{line}");
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        None => tui(),
        Some("-h" | "--help" | "help") => {
            println!("{}", cli::USAGE);
            Ok(())
        }
        Some("-V" | "--version") => {
            println!("focal {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(_) => cli::run(&args),
    };
    if let Err(e) = result {
        eprintln!("focal: {e}");
        std::process::exit(1);
    }
}
