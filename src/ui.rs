//! Drawing. Returns the clickable regions so mouse clicks can be mapped back to actions.

use crate::app::{App, Popup, Row, View};
use crate::discover::{Session, State};
use crate::model::{clip, count_each, first_line, ArtifactKind};
use crate::paths::tilde;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

#[derive(Debug, Clone, PartialEq)]
pub enum Click {
    Select(usize),
    Park(String),
    Close(String),
    Open(String),
    Resume(String),
    Details(String),
    OpenProject(String),
    ToggleGroup(String),
    ParkRecommended,
    Artifact(usize),
}

pub type Hits = Vec<(Rect, Click)>;

pub fn mb(bytes: u64) -> String {
    let m = bytes as f64 / 1_048_576.0;
    if bytes == 0 {
        "-".into()
    } else if m >= 1024.0 {
        format!("{:.1}G", m / 1024.0)
    } else {
        format!("{m:.0}M")
    }
}

pub fn ago(secs: i64) -> String {
    match secs {
        s if s <= 0 => "-".into(),
        s if s >= 86400 => format!("{}d", s / 86400),
        s if s >= 3600 => format!("{}h", s / 3600),
        s if s >= 60 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// Clip to a display width (terminal columns), not a char count.
pub fn clipw(text: &str, width: usize) -> String {
    let flat = clip(text, 10_000);
    if Span::raw(flat.as_str()).width() <= width {
        return flat;
    }
    let mut out = String::new();
    for ch in flat.chars() {
        if Span::raw(format!("{out}{ch}…")).width() > width {
            break;
        }
        out.push(ch);
    }
    out + "…"
}

fn pad(text: &str, width: usize) -> String {
    let t = clipw(text, width);
    let w = Span::raw(t.as_str()).width();
    t + &" ".repeat(width.saturating_sub(w))
}

const DIM: Style = Style::new().fg(Color::DarkGray);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
const SEL: Style = Style::new().add_modifier(Modifier::REVERSED);

fn status_style(s: &Session) -> Style {
    match s.status() {
        "busy" => Style::new().fg(Color::Green),
        "waiting" => Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        "parked" => Style::new().fg(Color::Cyan),
        "past" | "closed" => DIM,
        _ => Style::new(),
    }
}

pub fn draw(f: &mut Frame, app: &App) -> Hits {
    let mut hits = Hits::new();
    // A changed session-file format gets a row of its own, which no status message replaces.
    let warning = app.health.warning();
    let [head, warn, body, msg, help] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(u16::from(warning.is_some())), Constraint::Min(3), Constraint::Length(1), Constraint::Length(1)]).areas(f.area());
    header(f, app, head, &mut hits);
    if let Some(w) = warning {
        f.render_widget(Paragraph::new(format!("⚠ {w}")).style(BOLD.fg(Color::White).bg(Color::Indexed(124))), warn);
    }
    match &app.view {
        View::List => list(f, app, body, &mut hits),
        View::Search => search(f, app, body, &mut hits),
        View::Detail(id) => detail(f, app, id, body, &mut hits),
        View::Project(p) => project(f, app, p, body, &mut hits),
    }
    f.render_widget(Paragraph::new(app.message.as_str()).style(BOLD), msg);
    f.render_widget(Paragraph::new(help_line(&app.view)).style(DIM), help);
    if let Some(p) = &app.popup {
        popup(f, p);
    }
    hits
}

/// The keys that matter most in each view, short enough for 100 columns; `?` lists them all.
fn help_line(view: &View) -> &'static str {
    match view {
        View::List => "↑↓ move  ⏎ info  o open  p park  c close  r resume  a assign  n notes  s summary  / search  ? help",
        View::Detail(_) => "↑↓ ⏎ artifact  PgUp/PgDn scroll  o open  p park  c close  r resume  s summary  esc back  ? help",
        View::Project(_) => "↑↓ move  ⏎ info  c close  g goal  R rename  t done/active  n notes  Z park idle  X delete  esc back",
        View::Search => "type to search titles, prompts, notes, summaries, projects, artifacts  ↑↓ move  ⏎ open  esc back",
    }
}

/// One coloured block of the top bar.
#[derive(Debug, Clone, PartialEq)]
pub struct Seg {
    pub text: String,
    pub style: Style,
    pub click: Option<Click>,
}

fn seg(text: String, fg: Color, bg: Color) -> Seg {
    Seg { text, style: Style::new().fg(fg).bg(bg).add_modifier(Modifier::BOLD), click: None }
}

fn seg_width(segs: &[Seg]) -> usize {
    segs.iter().map(|s| Span::raw(s.text.as_str()).width()).sum::<usize>() + segs.len().saturating_sub(1)
}

/// Memory pressure colour: red when the Mac is short on memory, yellow when tight, green otherwise.
pub fn pressure(free: Option<u8>, swap_mb: Option<u64>) -> Color {
    match (free.unwrap_or(100), swap_mb.unwrap_or(0)) {
        (f, s) if f < 20 || s > 6144 => Color::Indexed(124),
        (f, s) if f < 35 || s > 2048 => Color::Indexed(136),
        _ => Color::Indexed(28),
    }
}

/// How many of these sessions are in `state`. Closed ones count only while the list shows them.
fn in_state<'a>(app: &App, sessions: impl Iterator<Item = &'a Session>, state: State) -> usize {
    sessions.filter(|s| s.state() == state && (state != State::Closed || app.listed(s))).count()
}

/// The top bar, laid out to fit `width`: brand · session counts · park suggestion on the left,
/// memory on the right. Longer forms are tried first; segments shorten, then drop, as space runs out.
pub fn header_segments(app: &App, width: usize) -> (Vec<Seg>, Vec<Seg>) {
    let count = |st: State| in_state(app, app.sessions.iter(), st);
    let (running, parked, closed) = (count(State::Running), count(State::Parked), count(State::Closed));
    let claude: u64 = app.sessions.iter().map(Session::footprint).sum();
    let (free, swap) = app.memory;
    let rec = app.recommended();
    let freed: u64 = rec.iter().map(|s| s.footprint()).sum();

    let brand = seg(" focal ".into(), Color::Black, Color::Magenta);
    let counts = |short: bool| {
        let parts: Vec<String> = [("●", running, "running"), ("⏸", parked, "parked"), ("✓", closed, "closed")]
            .iter()
            .filter(|(_, n, label)| *n > 0 || *label == "running") // zero parked/closed are noise
            .map(|(icon, n, label)| if short { format!("{icon}{n}") } else { format!("{icon} {n} {label}") })
            .collect();
        seg(format!(" {} ", parts.join(if short { " " } else { "  " })), Color::White, Color::Indexed(238))
    };
    let chip = |short: bool| {
        (!rec.is_empty()).then(|| {
            let text = if short {
                format!(" 💤{} · Z frees {} ", rec.len(), mb(freed))
            } else {
                format!(" 💤 {} idle ≥{} · Z to park · frees {} ", rec.len(), ago(app.park_after), mb(freed))
            };
            Seg { click: Some(Click::ParkRecommended), ..seg(text, Color::Black, Color::Yellow) }
        })
    };
    // Memory forms, longest first: 0 full, 1 short, 2 tiny (the Mac's own state is kept longest).
    let memory = |level: u8| {
        let free = free.map_or("?".into(), |v| format!("{v}%"));
        let swap = swap.map_or("?".into(), |v| mb(v * 1_048_576));
        let text = match level {
            0 => format!(" Claude {} │ Mac free {free} │ swap {swap} ", mb(claude)),
            1 => format!(" {} │ {free} free │ swap {swap} ", mb(claude)),
            _ => format!(" free {free} · swap {swap} "),
        };
        seg(text, Color::White, pressure(app.memory.0, app.memory.1))
    };
    // (short counts, short chip, memory level (3 = hidden), show chip)
    let plans = [(false, false, 0, true), (false, true, 0, true), (true, true, 0, true), (true, true, 1, true), (true, true, 2, true), (true, true, 2, false), (true, true, 3, false)];
    let mut last = (Vec::new(), Vec::new());
    for (short_counts, short_chip, mem, show_chip) in plans {
        let mut left = vec![brand.clone(), counts(short_counts)];
        if show_chip {
            left.extend(chip(short_chip));
        }
        let right = if mem < 3 { vec![memory(mem)] } else { vec![] };
        let gap = usize::from(!right.is_empty());
        if seg_width(&left) + gap + seg_width(&right) <= width {
            return (left, right);
        }
        last = (left, right);
    }
    last
}

fn header(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let (left, right) = header_segments(app, area.width as usize);
    let mut spans = Vec::new();
    let mut x = area.x;
    for (i, s) in left.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
            x += 1;
        }
        let w = Span::raw(s.text.as_str()).width() as u16;
        if let Some(c) = &s.click {
            hits.push((Rect::new(x, area.y, w, 1), c.clone()));
        }
        spans.push(Span::styled(s.text.clone(), s.style));
        x += w;
    }
    let right_w = seg_width(&right) as u16;
    let pad = area.width.saturating_sub(x - area.x + right_w);
    if !right.is_empty() {
        spans.push(Span::raw(" ".repeat(pad as usize)));
        spans.extend(right.iter().map(|s| Span::styled(s.text.clone(), s.style)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    Status,
    Name,
    Idle,
    Ram,
    Folder,
    Note,
}

impl Field {
    fn title(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Name => "session / aim",
            Self::Idle => "idle",
            Self::Ram => "RAM",
            Self::Folder => "folder",
            Self::Note => "note / summary",
        }
    }
}

const GAP: usize = 2;
const BUTTONS_W: usize = 29; // "[open] [park] [close] [info] "

/// Columns that fit the width: the session name always gets the most room; the folder and note
/// columns appear only when there is space for them.
pub fn columns(width: u16) -> Vec<(Field, usize)> {
    let w = width as usize;
    let mut cols = vec![(Field::Status, 9), (Field::Name, 0), (Field::Idle, 4), (Field::Ram, 5)];
    if w >= 100 {
        cols.push((Field::Folder, 16));
    }
    if w >= 125 {
        cols.push((Field::Note, 0));
    }
    let fixed: usize = cols.iter().map(|c| c.1).sum::<usize>() + GAP * cols.len() + BUTTONS_W;
    let flex = w.saturating_sub(fixed).max(16);
    let has_note = cols.iter().any(|c| c.0 == Field::Note);
    let name = if has_note { flex * 55 / 100 } else { flex };
    cols.into_iter()
        .map(|(f, n)| match f {
            Field::Name => (f, name),
            Field::Note => (f, flex - name),
            _ => (f, n),
        })
        .collect()
}

fn folder_name(cwd: &str) -> String {
    let t = tilde(cwd);
    t.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(&t).to_string()
}

fn session_cells(app: &App, s: &Session, cols: &[(Field, usize)], indent: &str) -> Vec<String> {
    let status = app.busy.get(&s.id).cloned().unwrap_or_else(|| {
        let icon = match s.status() {
            "busy" => "●",
            "waiting" => "◐",
            "parked" => "⏸",
            "closed" => "✓",
            "past" => "·",
            _ if s.should_park(app.now, app.park_after) => "💤",
            _ => "○",
        };
        format!("{icon} {}{}", s.status(), if s.is_self { "*" } else { "" })
    });
    let note = [first_line(&s.entry.note), first_line(&s.entry.summary)].into_iter().find(|t| !t.is_empty()).unwrap_or("").to_string();
    cols.iter()
        .map(|(field, w)| {
            let text = match field {
                Field::Status => status.clone(),
                Field::Name => format!("{indent}{}", s.display_name()),
                Field::Idle => ago(s.idle_secs(app.now)),
                Field::Ram => mb(s.footprint()),
                Field::Folder => folder_name(s.cwd()),
                Field::Note => note.clone(),
            };
            pad(&text, *w)
        })
        .collect()
}

fn buttons(s: &Session) -> Vec<(&'static str, Click)> {
    let id = || s.id.clone();
    match s.state() {
        State::Running => vec![("[open]", Click::Open(id())), ("[park]", Click::Park(id())), ("[close]", Click::Close(id())), ("[info]", Click::Details(id()))],
        State::Parked => vec![("[resume]", Click::Resume(id())), ("[close]", Click::Close(id())), ("[info]", Click::Details(id()))],
        State::Closed | State::Past => vec![("[resume]", Click::Resume(id())), ("[info]", Click::Details(id()))],
    }
}

fn session_line(app: &App, s: &Session, cols: &[(Field, usize)], indent: &str, selected: bool, (x0, y): (u16, u16), hits: &mut Hits) -> Line<'static> {
    let cells = session_cells(app, s, cols, indent);
    let mut spans: Vec<Span> = cells.iter().enumerate().map(|(i, c)| {
        let st = if i == 0 { status_style(s) } else { Style::new() };
        Span::styled(format!("{c}  "), st)
    }).collect();
    let mut x = x0 + cells.iter().map(|c| Span::raw(c.as_str()).width() as u16 + 2).sum::<u16>();
    for (label, click) in buttons(s) {
        let w = label.len() as u16;
        hits.push((Rect::new(x, y, w, 1), click));
        spans.push(Span::styled(label, Style::new().fg(Color::Blue)));
        spans.push(Span::raw(" "));
        x += w + 1;
    }
    let line = Line::from(spans);
    match (selected, s.state()) {
        (true, _) => line.style(SEL),
        (false, State::Closed) => line.style(DIM),
        _ => line,
    }
}

fn project_line(app: &App, key: &str, selected: bool, width: u16) -> Line<'static> {
    let members: Vec<&Session> = app.sessions.iter().filter(|s| app.group_of(s) == key).collect();
    let count = |st: State| in_state(app, members.iter().copied(), st);
    let ram: u64 = members.iter().map(|s| s.footprint()).sum();
    let arrow = if app.collapsed.contains(key) { "▸" } else { "▾" };
    // An empty goal leaves no separator dangling at the end of the row.
    let goal = |g: &str| Some(first_line(g)).filter(|g| !g.is_empty()).map(|g| format!(" · {g}")).unwrap_or_default();
    let (name, extra) = match app.store.projects.get(key) {
        // A done project is only listed while it still has sessions: say so right after its name.
        Some(p) if p.status == crate::store::ProjectStatus::Done => (format!("{} (done)", p.name), goal(&p.goal)),
        Some(p) => (p.name.clone(), format!(" · {}{}", p.status.label(), goal(&p.goal))),
        None => ("Unassigned".to_string(), String::new()),
    };
    let closed = match count(State::Closed) {
        0 => String::new(),
        n => format!(", {n} closed"),
    };
    let text = format!("{arrow} {name}  ({} running, {} parked{closed}, {} past · {}){extra}", count(State::Running), count(State::Parked), count(State::Past), mb(ram));
    let line = Line::styled(clipw(&text, width as usize), Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD));
    if selected { line.style(SEL) } else { line }
}

fn scrolled(sel: usize, height: usize) -> usize {
    sel.saturating_sub(height.saturating_sub(1))
}

fn list(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let cols = columns(area.width);
    let head: String = cols.iter().map(|(f, w)| pad(f.title(), *w) + "  ").collect();
    f.render_widget(Paragraph::new(head).style(BOLD), Rect { height: 1, ..area });
    let rows = app.rows();
    let height = area.height.saturating_sub(1) as usize;
    let top = scrolled(app.sel, height);
    let mut lines = Vec::new();
    for (i, row) in rows.iter().enumerate().skip(top).take(height) {
        let y = area.y + 1 + (i - top) as u16;
        hits.push((Rect::new(area.x, y, area.width, 1), Click::Select(i)));
        let selected = i == app.sel;
        match row {
            Row::Project(key) => {
                let click = if key.is_empty() { Click::ToggleGroup(key.clone()) } else { Click::OpenProject(key.clone()) };
                hits.push((Rect::new(area.x, y, 2, 1), Click::ToggleGroup(key.clone())));
                hits.push((Rect::new(area.x + 2, y, area.width.saturating_sub(2), 1), click));
                lines.push(project_line(app, key, selected, area.width));
            }
            Row::Session(id) => {
                if let Some(s) = app.session(id) {
                    lines.push(session_line(app, s, &cols, "  ", selected, (area.x, y), hits));
                }
            }
        }
    }
    if rows.is_empty() {
        lines.push(Line::styled("No running or parked Claude sessions. Press / to search past ones.", DIM));
    }
    f.render_widget(Paragraph::new(lines), Rect { y: area.y + 1, height: area.height.saturating_sub(1), ..area });
}

fn search(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let [bar, rest] = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(area);
    let found = app.search_hits();
    f.render_widget(Paragraph::new(vec![Line::from(vec![Span::styled("/ ", BOLD), Span::raw(app.query.clone()), Span::styled("▏", BOLD)]), Line::styled(format!("{} match(es) across all {} sessions", found.len(), app.sessions.len()), DIM)]), bar);
    let cols = columns(rest.width);
    let top = scrolled(app.sel, rest.height as usize / 2);
    let mut lines = Vec::new();
    for (i, hit) in found.iter().enumerate().skip(top).take(rest.height as usize / 2) {
        let Some(s) = app.session(&hit.id) else { continue };
        let y = rest.y + ((i - top) * 2) as u16;
        hits.push((Rect::new(rest.x, y, rest.width, 2), Click::Select(i)));
        lines.push(session_line(app, s, &cols, "", i == app.sel, (rest.x, y), hits));
        let project = s.entry.project.as_ref().and_then(|p| app.store.projects.get(p)).map(|p| format!("[{}] ", p.name)).unwrap_or_default();
        let via = if hit.via.is_empty() { clip(&s.facts.first_ask, 200) } else { format!("matched {}", hit.via) };
        lines.push(Line::styled(clipw(&format!("    {project}{via}"), rest.width as usize), DIM));
    }
    f.render_widget(Paragraph::new(lines), rest);
}

/// A logical line before wrapping: text, style, and the artifact it shows (if any).
type Logical = (String, Style, Option<usize>);

fn section(lines: &mut Vec<Logical>, title: &str, body: &str) {
    if body.trim().is_empty() {
        return;
    }
    lines.push((String::new(), Style::new(), None));
    lines.push((format!("▌ {title}"), Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD), None));
    lines.extend(body.lines().map(|l| (format!("  {l}"), Style::new(), None)));
}

/// Wrap one line to `width` display columns (word-aware, hard-splits long words).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let w = |t: &str| Span::raw(t.to_string()).width();
    let mut rows = vec![String::new()];
    for word in text.split_inclusive(' ') {
        let cur = rows.last_mut().expect("rows is never empty");
        if w(&format!("{cur}{word}")) <= width {
            cur.push_str(word);
        } else if w(word) <= width {
            rows.push(word.to_string());
        } else {
            // A word longer than the line: hard-split it, indenting the continuation rows.
            if cur.trim().is_empty() {
                rows.pop();
            }
            let mut piece = String::new();
            for ch in word.chars() {
                if w(&format!("{piece}{ch}")) > width {
                    rows.push(std::mem::replace(&mut piece, String::from("  ")));
                }
                piece.push(ch);
            }
            rows.push(piece);
        }
    }
    rows
}

/// Markdown noise removed, whitespace collapsed.
pub fn plain(text: &str) -> String {
    let t = text.replace("**", "").replace('`', "");
    clip(&t.split_whitespace().filter(|w| !w.chars().all(|c| c == '#')).collect::<Vec<_>>().join(" "), 100_000)
}

/// Where Claude left off, in at most two sentences: the text before its first heading.
pub fn left_off(reply: &str) -> String {
    let body = reply.split(" ## ").next().unwrap_or("").split("\n## ").next().unwrap_or("");
    let text = plain(body);
    let mut out = String::new();
    for (n, sentence) in text.split_inclusive(". ").enumerate() {
        if n == 2 || out.len() + sentence.len() > 320 {
            break;
        }
        out.push_str(sentence);
    }
    let out = if out.is_empty() { clip(&text, 320) } else { out };
    out.trim().to_string()
}

/// "1 PR · 2 files created · 3 Slack messages"
pub fn produced(artifacts: &[crate::model::Artifact]) -> String {
    // (singular, plural) per kind of thing produced.
    let counts = count_each(artifacts.iter().map(|a| match a.kind {
        ArtifactKind::FileCreated => ("file created".to_string(), "files created".to_string()),
        ArtifactKind::FileModified => ("file modified".to_string(), "files modified".to_string()),
        ArtifactKind::Commit => ("commit".to_string(), "commits".to_string()),
        ArtifactKind::PullRequest => ("PR".to_string(), "PRs".to_string()),
        ArtifactKind::Page => {
            let one = a.label.split([' ', ':']).take(2).collect::<Vec<_>>().join(" ");
            (one.clone(), format!("{one}s"))
        }
    }));
    if counts.is_empty() {
        return "nothing recorded yet".into();
    }
    counts.iter().map(|((one, many), n)| if *n == 1 { format!("1 {one}") } else { format!("{n} {many}") }).collect::<Vec<_>>().join(" · ")
}

fn glance(s: &Session) -> String {
    let mut out = vec![format!("Asked:    {}", clip(&plain(&s.facts.first_ask), 240))];
    if let Some(latest) = s.facts.recent_asks.last() {
        out.push(format!("Latest:   {}", clip(&plain(latest), 240)));
    }
    out.push(format!("Produced: {}", produced(&s.facts.artifacts)));
    if !s.facts.last_reply.is_empty() {
        out.push(format!("Left off: {}", left_off(&s.facts.last_reply)));
    }
    out.join("\n")
}

fn detail(f: &mut Frame, app: &App, id: &str, area: Rect, hits: &mut Hits) {
    let Some(s) = app.session(id) else {
        f.render_widget(Paragraph::new("Session not found."), area);
        return;
    };
    let mut lines: Vec<Logical> = vec![(s.display_name(), BOLD.fg(Color::White), None)];
    let done = |p: &crate::store::Project| if p.status == crate::store::ProjectStatus::Done { " (done)" } else { "" };
    let project = s.entry.project.as_ref().and_then(|p| app.store.projects.get(p)).map(|p| format!("{}{}", p.name, done(p)));
    let suggestion = crate::find::suggest_project(s, &app.sessions, &app.store).and_then(|p| app.store.projects.get(&p)).map(|p| format!("none (★ suggested: {}; press a, then ⏎)", p.name));
    let branch = if s.facts.branch.is_empty() { String::new() } else { format!(" · branch {}", s.facts.branch) };
    lines.push((format!("{} · {} · idle {} · {}{branch}", s.status(), s.id, ago(s.idle_secs(app.now)), mb(s.footprint())), DIM, None));
    lines.push((format!("folder {}   project: {}", tilde(s.cwd()), project.or(suggestion).unwrap_or_else(|| "none (press a)".into())), DIM, None));
    if !s.entry.aim.is_empty() && !s.facts.title.is_empty() {
        lines.push((format!("Claude's title: {}", s.facts.title), DIM, None));
    }
    let card = if let Some(b) = app.busy.get(id) {
        b.clone()
    } else if s.entry.summary.is_empty() {
        match (app.config.cards.enabled, app.config.cards.on_open) {
            (false, _) => "(cards are turned off in the settings file)".into(),
            (true, false) => "(none yet: press s to write one. Automatic cards: set on_open or on_park under [cards] in the settings file)".into(),
            (true, true) => "(none yet: one is being written, or press s)".into(),
        }
    } else {
        format!("{}{}", s.entry.summary, if s.summary_fresh() { "" } else { "\n(older than the latest activity: press s to refresh)" })
    };
    section(&mut lines, "At a glance", &glance(s));
    section(&mut lines, "AI handoff card", &card);
    section(&mut lines, "Your notes", if s.entry.note.is_empty() { "(none: press n)" } else { &s.entry.note });
    section(&mut lines, "Recent requests", &s.facts.recent_asks.iter().map(|a| format!("• {}", clip(&plain(a), 300))).collect::<Vec<_>>().join("\n"));
    section(&mut lines, "Claude's last reply", &clip(&plain(&s.facts.last_reply), 1200));
    lines.push((String::new(), Style::new(), None));
    let hint = if s.facts.artifacts.is_empty() { "" } else { "  (↓ to pick, ⏎ to open)" };
    lines.push((format!("▌ Artifacts ({}){hint}", s.facts.artifacts.len()), Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD), None));
    let mut group = "";
    for (i, a) in s.facts.artifacts.iter().enumerate() {
        if a.kind.group() != group {
            group = a.kind.group();
            lines.push((format!("  {group}"), BOLD, None));
        }
        let style = if app.detail_sel == i + 1 { SEL } else if matches!(a.kind, ArtifactKind::Page | ArtifactKind::PullRequest) { Style::new().fg(Color::Blue) } else { Style::new() };
        lines.push((format!("    {} {}", a.kind.icon(), tilde(&a.label)), style, Some(i)));
    }
    // Wrap ourselves so on-screen rows and tracked rows always agree (scrolling and clicks).
    let mut rows: Vec<(Line<'static>, Option<usize>)> = Vec::new();
    for (text, style, art) in lines {
        for row in wrap(&text, area.width as usize) {
            rows.push((Line::styled(row, style), art));
        }
    }
    let height = area.height as usize;
    let selected_row = rows.iter().position(|(_, a)| app.detail_sel > 0 && *a == Some(app.detail_sel - 1));
    let top = match selected_row {
        Some(r) => r.saturating_sub(height / 2),
        None => app.scroll as usize,
    }
    .min(rows.len().saturating_sub(1));
    let mut shown = Vec::new();
    for (y, (line, art)) in rows.into_iter().skip(top).take(height).enumerate() {
        if let Some(i) = art {
            hits.push((Rect::new(area.x, area.y + y as u16, area.width, 1), Click::Artifact(i)));
        }
        shown.push(line);
    }
    f.render_widget(Paragraph::new(shown), area);
}

fn project(f: &mut Frame, app: &App, pid: &str, area: Rect, hits: &mut Hits) {
    let Some(p) = app.store.projects.get(pid) else {
        f.render_widget(Paragraph::new("Project not found."), area);
        return;
    };
    let members = app.project_members(pid);
    let mut top = vec![Line::styled(format!("{}  · {}", p.name, p.status.label()), BOLD), Line::raw(format!("Goal: {}", if p.goal.is_empty() { "(press g)" } else { &p.goal }))];
    if !p.notes.is_empty() {
        top.push(Line::raw(format!("Notes: {}", first_line(&p.notes))));
    }
    let ram: u64 = members.iter().map(|s| s.footprint()).sum();
    top.push(Line::styled(format!("{} sessions · {} in use", members.len(), mb(ram)), DIM));
    let head_h = top.len() as u16 + 1;
    let [head, sessions, arts] = Layout::vertical([Constraint::Length(head_h), Constraint::Percentage(50), Constraint::Min(3)]).areas(area);
    f.render_widget(Paragraph::new(top), head);
    let cols = columns(sessions.width);
    let mut lines = Vec::new();
    let start = scrolled(app.sel, sessions.height as usize);
    for (i, s) in members.iter().enumerate().skip(start).take(sessions.height as usize) {
        let y = sessions.y + (i - start) as u16;
        hits.push((Rect::new(sessions.x, y, sessions.width, 1), Click::Select(i)));
        lines.push(session_line(app, s, &cols, "", i == app.sel, (sessions.x, y), hits));
    }
    if members.is_empty() {
        lines.push(Line::styled("No sessions yet. In the list, press a on a session to add it here.", DIM));
    }
    f.render_widget(Paragraph::new(lines), sessions);
    let mut art_lines = vec![Line::styled("▌ Artifacts across sessions", Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD))];
    for s in &members {
        for a in &s.facts.artifacts {
            art_lines.push(Line::raw(format!("  {} {}   ← {}", a.kind.icon(), tilde(&a.label), clipw(&s.display_name(), 30))));
        }
    }
    f.render_widget(Paragraph::new(art_lines).wrap(Wrap { trim: false }), arts);
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

fn popup(f: &mut Frame, p: &Popup) {
    let area = f.area();
    let (title, lines, h): (&str, Vec<Line>, u16) = match p {
        Popup::Confirm(_, msg) => ("Confirm", vec![Line::raw(msg.clone()), Line::raw(""), Line::styled("y = yes    any other key = cancel", DIM)], 6),
        Popup::Input(_, prompt, text) => ("Edit", vec![Line::from(vec![Span::styled(prompt.clone(), BOLD), Span::raw(text.clone()), Span::styled("▏", BOLD)]), Line::raw(""), Line::styled("⏎ save    esc cancel", DIM)], 5),
        Popup::Picker { items, sel, filter, .. } => {
            let shown = crate::app::App::filtered(items, filter);
            let mut l = vec![Line::from(vec![Span::styled("filter: ", DIM), Span::raw(filter.clone()), Span::styled("▏", BOLD)])];
            l.extend(shown.iter().enumerate().map(|(i, it)| if i == *sel { Line::styled(format!(" {} ", it.label), SEL) } else { Line::raw(format!(" {}", it.label)) }));
            ("Assign to project", l, shown.len() as u16 + 3)
        }
        Popup::Help => ("Help", HELP.lines().map(|l| Line::raw(l.to_string())).collect(), HELP.lines().count() as u16 + 2),
    };
    let rect = centered(area, 84, h.max(4));
    f.render_widget(Clear, rect);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(Block::default().borders(Borders::ALL).title(format!(" {title} "))), rect);
}

/// Every line fits the popup (82 columns inside its border).
const HELP: &str = "● busy  ◐ waiting  ○ idle  💤 idle long enough to park  ⏸ parked  ✓ closed  · past
⏎  details: at a glance, handoff card, notes, artifacts (on a project: open it)
o  open: jump to the session's pane if running (tmux, Rex), otherwise resume it
p  park: stop the session and its MCP servers (frees RAM); it stays resumable
c  close: the work is done. Stops it, and its pane if that was just Claude; it
   stays greyed in the list for 7 days, and search finds it after that
r  resume in a new window (tmux, Rex); elsewhere leave focal and print the command
s  write or refresh the AI handoff card (What / State / Next; uses the model)
n  notes in $EDITOR (multi-line)     e  edit the session's aim (one line)
a  assign to a project (the ★ suggested one is first)        N  new project
P  open the session's project        Z  park every 💤 session (asks first)
/  search everything: titles, prompts, notes, summaries, projects, artifacts
Project view: g goal  R rename  n notes  X delete  t done, or active again
   (a done project stays listed while a session of it is; after that: /, ⏎, P, t)
space  fold a group   PgUp/PgDn  scroll   g  refresh now   q / esc  back or quit
Mouse: click a row to select; buttons [open] [park] [close] [resume] [info]";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_help_fits_its_popup_and_the_hints_fit_100_columns() {
        let width = |t: &str| Span::raw(t).width();
        for view in [View::List, View::Detail(String::new()), View::Project(String::new()), View::Search] {
            assert!(width(help_line(&view)) <= 100, "{view:?}");
        }
        assert!(HELP.lines().all(|l| width(l) <= 82), "a help line would wrap in its popup");
    }

    #[test]
    fn formatting() {
        assert_eq!(mb(0), "-");
        assert_eq!(mb(300 * 1_048_576), "300M");
        assert_eq!(mb(2048 * 1_048_576), "2.0G");
        assert_eq!(ago(0), "-");
        assert_eq!(ago(59), "59s");
        assert_eq!(ago(3700), "1h");
        assert_eq!(ago(90000), "1d");
        assert_eq!(clipw("hello world", 5), "hell…");
        assert_eq!(clipw("hi", 5), "hi");
        assert_eq!(pad("ab", 4), "ab  ");
        assert_eq!(Span::raw(pad("💤 idle", 8)).width(), 8);
        let total = |c: &[(Field, usize)]| c.iter().map(|x| x.1 + GAP).sum::<usize>() + BUTTONS_W;
        let wide = columns(200);
        assert_eq!(wide.len(), 6);
        assert_eq!(total(&wide), 200);
        let narrow = columns(80);
        assert_eq!(narrow.iter().map(|c| c.0).collect::<Vec<_>>(), vec![Field::Status, Field::Name, Field::Idle, Field::Ram]);
        assert_eq!(total(&narrow), 80);
        assert!(narrow[1].1 >= 24, "name keeps the most room in a narrow pane");
        assert_eq!(columns(110).len(), 5);
        assert_eq!(folder_name("/home/x/Documents/My Notes/"), "My Notes");
        assert_eq!(folder_name(""), "");
        assert_eq!(wrap("aaa bbb ccc", 8), vec!["aaa bbb ", "ccc"]);
        assert_eq!(wrap("abcdefghijkl", 8), vec!["abcdefgh", "  ijkl"]);
        assert_eq!(wrap("go https://example.com/very/long/path", 12), vec!["go ", "https://exam", "  ple.com/ve", "  ry/long/pa", "  th"]);
        assert_eq!(wrap("", 10), vec![""]);
        assert_eq!(pressure(Some(50), Some(100)), Color::Indexed(28));
        assert_eq!(pressure(Some(30), Some(100)), Color::Indexed(136));
        assert_eq!(pressure(Some(50), Some(3000)), Color::Indexed(136));
        assert_eq!(pressure(Some(10), Some(0)), Color::Indexed(124));
        assert_eq!(pressure(None, None), Color::Indexed(28));
        assert_eq!(plain("## What **bold** `code`"), "What bold code");
        assert_eq!(left_off("I've read the thread. The PR backs it up. Third sentence. ## What I'd change"), "I've read the thread. The PR backs it up.");
        assert_eq!(left_off("Short reply"), "Short reply");
        use crate::model::Artifact;
        let a = |kind, label: &str| Artifact { kind, target: label.into(), label: label.into() };
        assert_eq!(produced(&[]), "nothing recorded yet");
        assert_eq!(
            produced(&[a(ArtifactKind::PullRequest, "PR #1"), a(ArtifactKind::Page, "Slack message in C1"), a(ArtifactKind::Page, "Slack message in C2"), a(ArtifactKind::FileCreated, "x")]),
            "1 PR · 2 Slack messages · 1 file created"
        );
        assert_eq!(produced(&[a(ArtifactKind::FileCreated, "x"), a(ArtifactKind::FileCreated, "y"), a(ArtifactKind::PullRequest, "p"), a(ArtifactKind::PullRequest, "q")]), "2 files created · 2 PRs");
    }
}
