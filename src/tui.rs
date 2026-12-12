//! The picker: type to find a session, Enter to jump back into it.

use crate::config::Config;
use crate::context::Context;
use crate::db::Db;
use crate::launch;
use crate::model::{Role, SessionRow};
use crate::prview::{self, PrEntry};
use crate::search::{self, Corpus, Opts, Ranker};
use crate::tasks::{self, Task};
use crate::text::{age, duration, home_short, local_time, truncate};
use crate::theme as th;

mod line;
mod view;
use crate::transcript::{self, Entry, Kind};
use anyhow::Result;
use line::{Edit, LineEdit};
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, ListState, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

/// The TUI draws on stderr, so stdout stays free for `pick --print` / `--print-dir`
/// (shell helpers capture it with `$(...)`).
type Term = Terminal<CrosstermBackend<std::io::Stderr>>;

fn term_enter() -> Result<Term> {
    use ratatui::crossterm::{event::EnableBracketedPaste, execute, terminal};
    terminal::enable_raw_mode()?;
    // Bracketed paste: a pasted newline must not act as Enter (resume).
    if let Err(e) = execute!(
        std::io::stderr(),
        terminal::EnterAlternateScreen,
        EnableBracketedPaste
    ) {
        term_leave();
        return Err(e.into());
    }
    match Terminal::new(CrosstermBackend::new(std::io::stderr())) {
        Ok(t) => Ok(t),
        Err(e) => {
            term_leave();
            Err(e.into())
        }
    }
}

fn term_leave() {
    use ratatui::crossterm::{cursor, execute, terminal};
    let _ = terminal::disable_raw_mode();
    let _ = execute!(
        std::io::stderr(),
        ratatui::crossterm::event::DisableBracketedPaste,
        terminal::LeaveAlternateScreen,
        cursor::Show
    );
}

/// What a key press asks the event loop to do.
enum Step {
    Stay,
    Exit(Outcome),
    /// Leave the screen, run this (a terminal editor), come back.
    Suspend(std::process::Command),
}

/// Text being typed into the status bar.
#[derive(Clone)]
enum InputKind {
    Note {
        id: String,
    },
    /// Ask for the tracker address the first time a prefix's ticket is opened.
    TicketLink {
        prefix: String,
        key: String,
    },
    /// The first message to send when resuming.
    ResumePrompt {
        id: String,
    },
}

/// One row of the `^k` / `^b` list.
struct PickItem {
    key: String,
    detail: String,
    url: Option<String>,
}

/// Every ticket (`^k`) or PR (`^b`) of the selection, to see them all and open one.
struct Picker {
    tickets: bool,
    title: String,
    items: Vec<PickItem>,
    at: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    View,
    OpenPr,
    OpenTicket,
    OpenCloud,
    Editor,
    PickEditor,
    Export,
    Pin,
    Note,
    Hide,
    Describe,
    NewTab,
    CopyCmd,
    CopyId,
    ResumeWith,
    Handoff,
    OnlyProject,
    /// Enter (not in the menu).
    Resume,
}

const MENU: &[(char, Action, &str)] = &[
    (
        'r',
        Action::ResumeWith,
        "resume with a message (a fix, if its PR needs you)",
    ),
    ('f', Action::Handoff, "fresh session with a hand-off brief"),
    (
        'j',
        Action::OnlyProject,
        "show only this project (again: all)",
    ),
    ('v', Action::View, "view the conversation"),
    ('b', Action::OpenPr, "open its PR in the browser"),
    ('k', Action::OpenTicket, "open its Jira / Linear ticket"),
    ('w', Action::OpenCloud, "open the claude.ai session"),
    ('e', Action::Editor, "open the project in your editor"),
    ('i', Action::PickEditor, "choose which editor to use"),
    ('m', Action::Export, "export as Markdown"),
    ('p', Action::Pin, "pin / unpin"),
    ('n', Action::Note, "add / edit a note"),
    ('h', Action::Hide, "hide / unhide"),
    ('d', Action::Describe, "describe with Claude"),
    ('o', Action::NewTab, "resume in a new terminal tab"),
    ('y', Action::CopyCmd, "copy the resume command"),
    ('c', Action::CopyId, "copy the session id (^y)"),
];

/// Full-screen conversation reader.
struct Viewer {
    session: SessionRow,
    entries: Vec<Entry>,
    rows: Vec<(Style, String)>,
    width: u16,
    outputs: bool,
    scroll: usize,
    height: usize,
    input: Option<LineEdit>,
    find: String,
    /// Row of the current search match.
    found: Option<usize>,
}

fn wrap(s: &str, width: usize) -> Vec<String> {
    // Wrap by terminal columns (CJK and emoji are two wide), preferring spaces.
    use unicode_width::UnicodeWidthChar;
    let width = width.max(10);
    let mut out = Vec::new();
    for line in s.lines() {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut start = 0;
        while start < chars.len() {
            let mut end = start;
            let mut w = 0;
            while end < chars.len() {
                let cw = chars[end].width().unwrap_or(0);
                if w + cw > width {
                    break;
                }
                w += cw;
                end += 1;
            }
            if end == start {
                end = start + 1; // a single char wider than the line
            }
            if end < chars.len()
                && let Some(sp) = chars[start..end].iter().rposition(|c| *c == ' ')
                && sp > (end - start) / 3
            {
                end = start + sp + 1;
            }
            out.push(
                chars[start..end]
                    .iter()
                    .collect::<String>()
                    .trim_end()
                    .to_string(),
            );
            start = end;
        }
    }
    out
}

impl Viewer {
    fn new(session: SessionRow) -> Viewer {
        let entries = transcript::load(&crate::keep::readable(&session));
        Viewer {
            session,
            entries,
            rows: vec![],
            width: 0,
            outputs: false,
            scroll: 0,
            height: 20,
            input: None,
            find: String::new(),
            found: None,
        }
    }

    fn rebuild(&mut self, width: u16) {
        self.width = width;
        let w = width.saturating_sub(2) as usize;
        let mut rows: Vec<(Style, String)> = Vec::new();
        for e in &self.entries {
            let when = local_time(e.ts.as_deref());
            match e.kind {
                Kind::User => {
                    rows.push((Style::new(), String::new()));
                    rows.push((
                        Style::new().fg(th::accent()).add_modifier(Modifier::BOLD),
                        format!("► You · {when}"),
                    ));
                    rows.extend(
                        wrap(&e.text, w)
                            .into_iter()
                            .map(|l| (Style::new().fg(th::bright()), l)),
                    );
                }
                Kind::Assistant => {
                    rows.push((Style::new(), String::new()));
                    rows.push((
                        Style::new().fg(th::green()).add_modifier(Modifier::BOLD),
                        "◄ Claude".to_string(),
                    ));
                    rows.extend(wrap(&e.text, w).into_iter().map(|l| (Style::new(), l)));
                }
                Kind::Tool => rows.push((
                    Style::new().fg(th::amber()),
                    format!("  › {}", truncate(&e.text, w.saturating_sub(4))),
                )),
                Kind::Output | Kind::Error if self.outputs => {
                    let st = if e.kind == Kind::Error {
                        Style::new().fg(th::red())
                    } else {
                        dim()
                    };
                    for l in e.text.lines().take(12) {
                        rows.push((st, format!("    │ {}", truncate(l, w.saturating_sub(6)))));
                    }
                }
                Kind::Meta => rows.push((Style::new().fg(th::purple()), e.text.clone())),
                _ => {}
            }
        }
        if rows.is_empty() {
            rows.push((dim(), "(this transcript has no readable messages)".into()));
        }
        self.rows = rows;
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(1));
    }

    /// Jump to the next (or previous) row containing the search text. A new search
    /// starts at the top of the screen; `n`/`N` continue from the current match.
    fn find_next(&mut self, forward: bool) -> bool {
        let q = self.find.to_lowercase();
        if q.is_empty() || self.rows.is_empty() {
            return false;
        }
        let n = self.rows.len();
        let (start, first_k) = match self.found {
            Some(m) => (m, 1),
            None => (self.scroll, 0),
        };
        for k in first_k..n + first_k {
            let i = if forward {
                (start + k) % n
            } else {
                (start + n * 2 - k) % n
            };
            if self.rows[i].1.to_lowercase().contains(&q) {
                self.found = Some(i);
                self.scroll = i.saturating_sub(2);
                return true;
            }
        }
        false
    }
}
use std::collections::HashMap;

pub enum Outcome {
    Resume(Box<SessionRow>),
    /// Resume with a first message for Claude.
    ResumeWith(Box<SessionRow>, String),
    /// Start a new session in its directory with a hand-off brief.
    Fresh(Box<SessionRow>, String),
    /// Switched to the terminal where the session is already open.
    Switched(String),
    Quit,
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Sessions,
    Tasks,
    Prs,
    Projects,
}

struct App {
    sessions: Vec<SessionRow>,
    prs: Vec<PrEntry>,
    pr_by_key: HashMap<(String, u32), usize>,
    tasks: Vec<Task>,
    projects: Vec<crate::projects::Project>,
    /// Each session's project.
    project_of: Vec<usize>,
    /// The projects the lists are narrowed to (their roots); empty shows all.
    only: std::collections::BTreeSet<String>,
    /// Where ccrumbs was started, unless that's too generic (home, `/`).
    launch_dir: Option<String>,
    corpus: Corpus,
    ranker: Ranker,
    ctx: Option<Context>,
    here_first: bool,
    hide_quick: bool,
    query: LineEdit,
    tab: Tab,
    deep: bool,
    shown: Vec<usize>,
    pr_shown: Vec<usize>,
    task_shown: Vec<usize>,
    proj_shown: Vec<usize>,
    list: ListState,
    pr_list: ListState,
    task_list: ListState,
    proj_list: ListState,
    preview_scroll: u16,
    status: String,
    viewer: Option<Viewer>,
    menu: bool,
    /// Note being edited for the target session.
    input: Option<(InputKind, LineEdit)>,
    /// The `^k` / `^b` list of every ticket or PR of the selection.
    pick: Option<Picker>,
    /// First visible row of each list (Sessions, Tasks, PRs, Projects).
    offsets: [usize; 4],
    /// The `?` overlay.
    help: bool,
    /// Editor chooser: the editors found, and which one is highlighted.
    editor_pick: Option<(Vec<launch::Editor>, usize)>,
    /// Session that's already open elsewhere, and the key that opens a second copy
    /// when pressed again.
    confirm_again: Option<(String, Action)>,
    /// When running `claude` processes were last looked for.
    live_checked: std::time::Instant,
    /// Background PR status refresh: (PRs updated, first error).
    refresh: Option<std::sync::mpsc::Receiver<(usize, Option<String>)>>,
}

/// Heading a PR is listed under in the PRs view.
fn pr_group(p: &PrEntry) -> &'static str {
    match p.state() {
        Some("open") => "Open",
        Some("merged") => "Merged",
        Some("closed") => "Closed",
        _ => "Not synced",
    }
}

fn pr_group_rank(p: &PrEntry) -> usize {
    ["Open", "Merged", "Closed", "Not synced"]
        .iter()
        .position(|g| *g == pr_group(p))
        .unwrap_or(9)
}

pub fn role_color(r: Role) -> Color {
    match r {
        Role::Created => th::green(),
        Role::Reviewed => th::purple(),
        Role::Merged => th::blue(),
        Role::Commented => th::amber(),
        Role::WorkedOn => th::teal(),
        Role::Viewed | Role::Mentioned => th::dim(),
    }
}

pub fn ctx_color(pct: u32) -> Color {
    match pct {
        0..50 => th::green(),
        50..80 => th::amber(),
        _ => th::red(),
    }
}

fn dim() -> Style {
    Style::new().fg(th::dim())
}
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

impl App {
    fn new(db: &Db, initial: &str, ctx: Option<Context>) -> Result<App> {
        let launch_dir = std::env::current_dir()
            .ok()
            .map(|d| crate::text::norm_path(&d.to_string_lossy()))
            .filter(|d| {
                d.len() > 1
                    && dirs::home_dir()
                        .is_none_or(|h| crate::text::norm_path(&h.to_string_lossy()) != *d)
            });
        let only = launch_dir
            .as_deref()
            .map(crate::projects::chosen)
            .unwrap_or_default();
        let mut app = App {
            sessions: vec![],
            prs: vec![],
            pr_by_key: HashMap::new(),
            tasks: vec![],
            projects: vec![],
            project_of: vec![],
            only,
            launch_dir,
            corpus: Corpus::new(&[], None, vec![], &[]),
            ranker: Ranker::default(),
            here_first: ctx.is_some(),
            ctx,
            hide_quick: false,
            query: LineEdit::new(initial),
            tab: Tab::Sessions,
            deep: false,
            shown: vec![],
            pr_shown: vec![],
            task_shown: vec![],
            proj_shown: vec![],
            list: ListState::default(),
            pr_list: ListState::default(),
            task_list: ListState::default(),
            proj_list: ListState::default(),
            preview_scroll: 0,
            status: String::new(),
            viewer: None,
            menu: false,
            input: None,
            pick: None,
            offsets: [0; 4],
            help: false,
            editor_pick: None,
            confirm_again: None,
            live_checked: std::time::Instant::now(),
            refresh: None,
        };
        app.reload(db)?;
        Ok(app)
    }

    fn reload(&mut self, db: &Db) -> Result<()> {
        self.sessions = db.load_sessions()?;
        crate::live::annotate(&mut self.sessions);
        self.prs = prview::build(&self.sessions, &db.load_prs()?);
        self.pr_by_key = self
            .prs
            .iter()
            .enumerate()
            .map(|(i, p)| ((p.repo.clone(), p.number), i))
            .collect();
        let (tasks, task_of) = tasks::build(&self.sessions, &self.prs);
        self.tasks = tasks;
        let (projects, project_of) =
            crate::projects::build(&self.sessions, self.launch_dir.as_deref());
        self.projects = projects;
        self.project_of = project_of;
        // Forget chosen projects that have no sessions any more.
        let roots: std::collections::HashSet<&str> =
            self.projects.iter().map(|p| p.root.as_str()).collect();
        self.only.retain(|r| roots.contains(r.as_str()));
        self.corpus = Corpus::new(&self.sessions, self.ctx.as_ref(), task_of, &self.prs);
        self.refilter(db);
        Ok(())
    }

    fn refilter(&mut self, db: &Db) {
        let q = search::parse(self.query.as_str());
        self.shown = if self.deep && !q.text.is_empty() {
            let ids = db.fts(&q.text, 300).unwrap_or_default();
            let pos: HashMap<&str, usize> = self
                .sessions
                .iter()
                .enumerate()
                .map(|(i, s)| (s.id.as_str(), i))
                .collect();
            ids.iter()
                .filter_map(|id| pos.get(id.as_str()).copied())
                .filter(|&i| search::passes(&self.sessions[i], self.corpus.at(i), &q))
                .collect()
        } else {
            let opts = Opts {
                here_first: self.here_first,
                hide_quick: self.hide_quick,
            };
            self.ranker.rank(&self.sessions, &self.corpus, &q, opts)
        };
        if !self.only.is_empty() {
            let keep: Vec<bool> = (0..self.sessions.len()).map(|i| self.in_scope(i)).collect();
            self.shown.retain(|&i| keep[i]);
        }
        // Tasks follow the session ranking: a task shows up where its best session is.
        let mut seen = vec![false; self.tasks.len()];
        self.task_shown = self
            .shown
            .iter()
            .filter_map(|&i| self.corpus.task_of[i])
            .filter(|&t| !std::mem::replace(&mut seen[t], true))
            .collect();
        let text = q.text.to_lowercase();
        let scope_repos: Vec<&str> = self
            .projects
            .iter()
            .filter(|p| self.only.contains(&p.root))
            .filter_map(|p| p.repo.as_deref())
            .collect();
        self.pr_shown = (0..self.prs.len())
            .filter(|&i| {
                let p = &self.prs[i];
                if !self.only.is_empty()
                    && !p
                        .links
                        .iter()
                        .any(|l| l.session.is_some_and(|s| self.in_scope(s)))
                    && !scope_repos.iter().any(|r| r.eq_ignore_ascii_case(&p.repo))
                {
                    return false;
                }
                if !q.prs.is_empty() {
                    return !prview::lookup(std::slice::from_ref(p), &format_ref(&q.prs[0]))
                        .is_empty();
                }
                if text.is_empty() {
                    return p.has_significant();
                }
                let hay = format!(
                    "{} {} {}",
                    p.key(),
                    p.title().unwrap_or(""),
                    p.story(&self.sessions)
                )
                .to_lowercase();
                text.split_whitespace().all(|w| hay.contains(w))
            })
            .collect();
        // Grouped by state for display; the sort is stable, so recency holds within a group.
        self.pr_shown.sort_by_key(|&i| pr_group_rank(&self.prs[i]));
        let words: Vec<String> = text.split_whitespace().map(str::to_string).collect();
        self.proj_shown = (0..self.projects.len())
            .filter(|&i| {
                let p = &self.projects[i];
                let hay = format!("{} {}", p.root, p.repo.as_deref().unwrap_or("")).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .collect();
        // Keep the cursor on the same project while toggling.
        let keep = self
            .proj_list
            .selected()
            .and_then(|k| self.proj_shown.get(k).copied());
        self.list
            .select(if self.shown.is_empty() { None } else { Some(0) });
        self.task_list.select(if self.task_shown.is_empty() {
            None
        } else {
            Some(0)
        });
        self.pr_list.select(if self.pr_shown.is_empty() {
            None
        } else {
            Some(0)
        });
        self.proj_list.select(if self.proj_shown.is_empty() {
            None
        } else {
            Some(
                keep.and_then(|p| self.proj_shown.iter().position(|&x| x == p))
                    .unwrap_or(0),
            )
        });
        self.preview_scroll = 0;
    }

    /// Is session `i` in one of the chosen projects (or are none chosen)?
    fn in_scope(&self, i: usize) -> bool {
        self.only.is_empty()
            || self
                .project_of
                .get(i)
                .is_some_and(|&p| self.only.contains(&self.projects[p].root))
    }

    fn selected_project(&self) -> Option<&crate::projects::Project> {
        self.proj_list
            .selected()
            .and_then(|i| self.proj_shown.get(i))
            .map(|&i| &self.projects[i])
    }

    /// Add the project to the chosen ones, or take it out; with `alone`, show only it.
    fn toggle_project(&mut self, db: &Db, root: &str, alone: bool) {
        let name = crate::text::file_name(root).to_string();
        if alone {
            let was_alone = self.only.len() == 1 && self.only.contains(root);
            self.only.clear();
            if !was_alone {
                self.only.insert(root.to_string());
            }
        } else if !self.only.remove(root) {
            self.only.insert(root.to_string());
        }
        if let Some(h) = &self.launch_dir {
            crate::projects::remember(h, &self.only);
        }
        self.refilter(db);
        self.status = match self.only.len() {
            0 => "Showing every project".into(),
            1 if self.only.contains(root) => format!("Showing only {name}"),
            n if self.only.contains(root) => format!("Added {name}: showing {n} projects"),
            n => format!("Took out {name}: showing {n} projects"),
        };
    }

    fn selected(&self) -> Option<&SessionRow> {
        self.list
            .selected()
            .and_then(|i| self.shown.get(i))
            .map(|&i| &self.sessions[i])
    }

    fn selected_task(&self) -> Option<&Task> {
        self.task_list
            .selected()
            .and_then(|i| self.task_shown.get(i))
            .map(|&i| &self.tasks[i])
    }

    fn selected_pr(&self) -> Option<&PrEntry> {
        self.pr_list
            .selected()
            .and_then(|i| self.pr_shown.get(i))
            .map(|&i| &self.prs[i])
    }

    fn move_by(&mut self, d: i32) {
        let (state, len) = match self.tab {
            Tab::Sessions => (&mut self.list, self.shown.len()),
            Tab::Tasks => (&mut self.task_list, self.task_shown.len()),
            Tab::Prs => (&mut self.pr_list, self.pr_shown.len()),
            Tab::Projects => (&mut self.proj_list, self.proj_shown.len()),
        };
        if len == 0 {
            return;
        }
        let cur = state.selected().unwrap_or(0) as i32;
        state.select(Some((cur + d).clamp(0, len as i32 - 1) as usize));
        self.preview_scroll = 0;
    }
}

fn format_ref((repo, n): &(Option<String>, u32)) -> String {
    match repo {
        Some(r) => format!("{r}#{n}"),
        None => n.to_string(),
    }
}

pub fn run(db: &mut Db, cfg: &Config, initial: &str) -> Result<Outcome> {
    th::use_terminal_colors(cfg.theme == "terminal");
    let mut app = App::new(db, initial, Context::detect())?;
    if app.sessions.is_empty() {
        app.status = format!(
            "No sessions found under {} — run Claude Code first, or set claude_projects_dir",
            cfg.projects_dir().display()
        );
    }
    if cfg.refresh_prs && crate::github::available() {
        start_refresh(&mut app, db);
    }
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        term_leave();
        hook(info);
    }));
    let mut term = term_enter()?;
    let res = event_loop(&mut term, &mut app, db, cfg);
    term_leave();
    res
}

/// Check the status of your open PRs on GitHub in the background (at most every
/// 10 minutes); the list updates when it's done.
fn start_refresh(app: &mut App, db: &Db) {
    let Ok(prs) = db.load_prs() else { return };
    let stale = crate::needs::stale(&app.sessions, &prs, chrono::Duration::minutes(10));
    if stale.is_empty() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let res = match Db::open() {
            Ok(db) => crate::needs::refresh(&db, &stale),
            Err(e) => (0, Some(format!("{e:#}"))),
        };
        let _ = tx.send(res);
    });
    app.refresh = Some(rx);
}

fn refresh_done(app: &mut App, db: &Db) {
    let Some(rx) = &app.refresh else { return };
    let Ok((n, err)) = rx.try_recv() else { return };
    app.refresh = None;
    if n > 0 {
        let _ = app.reload_keep(db);
        let needs = app.sessions.iter().filter(|s| !s.needs.is_empty()).count();
        if needs > 0 && app.status.is_empty() {
            app.status = format!(
                "{needs} session{} need{} you: see the top of the list (is:needs)",
                if needs == 1 { "" } else { "s" },
                if needs == 1 { "s" } else { "" }
            );
        }
    } else if let Some(e) = err
        && app.status.is_empty()
    {
        app.status = format!("Couldn't check PR status: {}", truncate(&e, 80));
    }
}

fn event_loop(term: &mut Term, app: &mut App, db: &mut Db, cfg: &Config) -> Result<Outcome> {
    loop {
        refresh_done(app, db);
        term.draw(|f| draw(f, app))?;
        // Wake up now and then: to show the PR check's result while it runs, and to
        // notice sessions opened or closed in other terminals.
        let wait = if app.refresh.is_some() { 300 } else { 1000 };
        if !event::poll(std::time::Duration::from_millis(wait))? {
            let busy = app.viewer.is_some() || app.input.is_some() || app.menu;
            if !busy && app.live_checked.elapsed() >= std::time::Duration::from_secs(3) {
                app.refresh_live(db);
            }
            continue;
        }
        let k = match event::read()? {
            Event::Key(k) if k.kind == KeyEventKind::Press => k,
            Event::Paste(text) => {
                app.paste(&text, db);
                continue;
            }
            _ => continue,
        };
        // "Press again to open a second copy" lasts for one key press.
        let confirm = app.confirm_again.take();
        // A failing action (export, note, editor, re-index…) is shown, not fatal.
        let step = match on_key(app, k, db, cfg, confirm) {
            Ok(s) => s,
            Err(e) => {
                app.status = format!("{e:#}");
                Step::Stay
            }
        };
        match step {
            Step::Stay => {}
            Step::Exit(out) => return Ok(out),
            Step::Suspend(mut cmd) => {
                term_leave();
                let res = cmd.status();
                *term = term_enter()?;
                term.clear()?;
                app.status = match res {
                    Ok(st) if st.success() => "Back from the editor".into(),
                    Ok(st) => format!("Editor exited with {st}"),
                    Err(e) => format!("Could not start the editor: {e}"),
                };
            }
        }
    }
}

impl App {
    /// Pasted text goes into whatever is being typed, on one line.
    fn paste(&mut self, text: &str, db: &Db) {
        let t = crate::text::strip_controls(text).replace(['\r', '\n', '\t'], " ");
        if let Some((_, buf)) = self.input.as_mut() {
            buf.insert(&t);
        } else if let Some(v) = self.viewer.as_mut() {
            if let Some(buf) = v.input.as_mut() {
                buf.insert(&t);
            }
        } else if !self.menu && !self.help && self.editor_pick.is_none() && self.pick.is_none() {
            self.query.insert(t.trim());
            self.refilter(db);
        }
    }

    /// The session an action applies to: the selected one, a task's newest session,
    /// or the session that created the selected PR.
    fn target(&self) -> Option<&SessionRow> {
        self.target_idx().map(|i| &self.sessions[i])
    }

    fn target_idx(&self) -> Option<usize> {
        match self.tab {
            Tab::Sessions => self
                .list
                .selected()
                .and_then(|i| self.shown.get(i))
                .copied(),
            Tab::Tasks => self.selected_task().map(|t| t.sessions[0]),
            Tab::Prs => self
                .selected_pr()
                .and_then(|p| p.links.iter().find_map(|l| l.session)),
            // A project's newest session.
            Tab::Projects => self.selected_project().map(|p| p.sessions[0]),
        }
    }

    /// Every PR's stored GitHub metadata.
    fn pr_metas(&self) -> Vec<crate::model::PrMeta> {
        self.prs.iter().filter_map(|p| p.meta.clone()).collect()
    }

    /// PRs of session `i`: the ones in its transcript, then the ones the PRs view
    /// links to it (it worked on the branch, or the PR body links it).
    fn session_pr_indices(&self, i: usize) -> Vec<usize> {
        let s = &self.sessions[i];
        let mut out: Vec<usize> = Vec::new();
        let own = s
            .pr_summary()
            .into_iter()
            .map(|(l, _)| (l.repo.clone(), l.number));
        let more = self
            .corpus
            .links
            .get(i)
            .into_iter()
            .flat_map(|l| l.prs.iter())
            .filter(|(_, _, r)| *r != Role::Mentioned)
            .map(|(r, n, _)| (r.clone(), *n));
        for key in own.chain(more) {
            if let Some(&pi) = self.pr_by_key.get(&key)
                && !out.contains(&pi)
            {
                out.push(pi);
            }
        }
        out
    }

    /// Ticket keys of session `i`, including those named by the PRs it worked on.
    fn session_tickets(&self, i: usize) -> Vec<String> {
        let mut out = self.sessions[i].tickets.clone();
        for t in self
            .corpus
            .links
            .get(i)
            .into_iter()
            .flat_map(|l| &l.tickets)
        {
            if !out.contains(t) {
                out.push(t.clone());
            }
        }
        out
    }

    /// Every PR of the selection, for `^b`.
    fn target_prs(&self) -> Vec<usize> {
        match self.tab {
            Tab::Prs => self
                .pr_list
                .selected()
                .and_then(|i| self.pr_shown.get(i))
                .copied()
                .into_iter()
                .collect(),
            Tab::Tasks => self
                .selected_task()
                .map(|t| t.prs.clone())
                .unwrap_or_default(),
            Tab::Sessions | Tab::Projects => self
                .target_idx()
                .map(|i| self.session_pr_indices(i))
                .unwrap_or_default(),
        }
    }

    /// Every ticket of the selection, for `^k`.
    fn target_tickets(&self) -> Vec<String> {
        match self.tab {
            Tab::Tasks => self
                .selected_task()
                .map(|t| t.tickets.clone())
                .unwrap_or_default(),
            Tab::Prs => {
                let mut out: Vec<String> = Vec::new();
                if let Some(p) = self.selected_pr() {
                    if let Some(t) = p.title() {
                        out.extend(crate::tickets::from_text(t));
                    }
                    if let Some(h) = p.meta.as_ref().and_then(|m| m.head.as_deref()) {
                        out.extend(crate::tickets::from_branch(h));
                    }
                }
                for t in self
                    .target_idx()
                    .map(|i| self.session_tickets(i))
                    .unwrap_or_default()
                {
                    if !out.contains(&t) {
                        out.push(t);
                    }
                }
                out
            }
            Tab::Sessions | Tab::Projects => self
                .target_idx()
                .map(|i| self.session_tickets(i))
                .unwrap_or_default(),
        }
    }

    /// URL of the PR most relevant to the current selection.
    fn target_pr_url(&self) -> Option<String> {
        match self.tab {
            Tab::Prs => self.selected_pr().and_then(pr_url),
            Tab::Tasks => self
                .selected_task()
                .and_then(|t| t.prs.first())
                .and_then(|&pi| pr_url(&self.prs[pi])),
            Tab::Sessions | Tab::Projects => {
                let s = self.target()?;
                let (l, _) = s
                    .pr_summary()
                    .into_iter()
                    .find(|(l, _)| l.role.is_significant())?;
                match self.pr_by_key.get(&(l.repo.clone(), l.number)) {
                    Some(&pi) => pr_url(&self.prs[pi]),
                    None => (!l.repo.is_empty())
                        .then(|| format!("https://github.com/{}/pull/{}", l.repo, l.number)),
                }
                .or_else(|| {
                    self.target_prs()
                        .first()
                        .and_then(|&pi| pr_url(&self.prs[pi]))
                })
            }
        }
    }

    /// Reload after changing marks, keeping the selection where it was.
    /// Look for running `claude` processes again; re-sort the list if that changed
    /// which sessions are open, keeping the selection.
    fn refresh_live(&mut self, db: &Db) {
        // Re-sort when a session opens, closes, or starts or stops waiting for you.
        let snapshot = |sessions: &[SessionRow]| -> Vec<(usize, u32, crate::live::Activity)> {
            sessions
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s.live.as_ref().map(|l| (i, l.pid, l.activity)))
                .collect()
        };
        let before = snapshot(&self.sessions);
        crate::live::annotate(&mut self.sessions);
        self.live_checked = std::time::Instant::now();
        if snapshot(&self.sessions) != before {
            let id = self.selected().map(|s| s.id.clone());
            let (t, p, scroll) = (
                self.task_list.selected(),
                self.pr_list.selected(),
                self.preview_scroll,
            );
            self.refilter(db);
            if let Some(pos) =
                id.and_then(|id| self.shown.iter().position(|&i| self.sessions[i].id == id))
            {
                self.list.select(Some(pos));
                self.preview_scroll = scroll;
            }
            self.task_list
                .select(t.filter(|&i| i < self.task_shown.len()));
            self.pr_list.select(p.filter(|&i| i < self.pr_shown.len()));
        }
    }

    fn reload_keep(&mut self, db: &Db) -> Result<()> {
        let (a, b, c) = (
            self.list.selected(),
            self.task_list.selected(),
            self.pr_list.selected(),
        );
        self.reload(db)?;
        let clamp = |sel: Option<usize>, len: usize| {
            sel.map(|i| i.min(len.saturating_sub(1)))
                .filter(|_| len > 0)
        };
        self.list.select(clamp(a, self.shown.len()));
        self.task_list.select(clamp(b, self.task_shown.len()));
        self.pr_list.select(clamp(c, self.pr_shown.len()));
        Ok(())
    }
}

/// Open a ticket in the browser, asking for the tracker's address the first time.
fn open_ticket(app: &mut App, key: &str) {
    match crate::config::ticket_url(key) {
        Some(u) => open(app, Some(u), "ticket"),
        None => {
            let prefix = crate::tickets::prefix(key).to_string();
            app.input = Some((
                InputKind::TicketLink {
                    prefix,
                    key: key.to_string(),
                },
                LineEdit::default(),
            ));
        }
    }
}

fn pick_title(app: &App, what: &str, n: usize) -> String {
    let of = match app.tab {
        Tab::Tasks => app.selected_task().map(|t| t.title.clone()),
        _ => app.target().map(|s| s.title()),
    };
    match of {
        Some(t) => format!("{n} {what} · {}", truncate(&t, 40)),
        None => format!("{n} {what}"),
    }
}

fn open_ticket_picker(app: &mut App, keys: &[String]) {
    let items = keys
        .iter()
        .map(|k| {
            let url = crate::config::ticket_url(k);
            PickItem {
                key: k.clone(),
                detail: url
                    .clone()
                    .unwrap_or_else(|| "no link set yet: Enter asks for it".into()),
                url,
            }
        })
        .collect();
    app.pick = Some(Picker {
        tickets: true,
        title: pick_title(app, "tickets", keys.len()),
        items,
        at: 0,
    });
}

fn open_pr_picker(app: &mut App, prs: &[usize]) {
    let me = app.target_idx();
    let items = prs
        .iter()
        .map(|&pi| {
            let p = &app.prs[pi];
            // What the selected session did with it, then GitHub's title and state.
            let mut roles: Vec<&str> = Vec::new();
            for l in p
                .links
                .iter()
                .filter(|l| l.session.is_some() && l.session == me)
            {
                if l.role != Role::Mentioned && !roles.contains(&l.role.as_str()) {
                    roles.push(l.role.as_str());
                }
            }
            let mut detail = roles.join(", ");
            if let Some(t) = p.title() {
                detail = if detail.is_empty() {
                    t.to_string()
                } else {
                    format!("{detail} · {t}")
                };
            }
            if let Some(st) = p.state() {
                detail = if detail.is_empty() {
                    st.to_string()
                } else {
                    format!("{detail} · {st}")
                };
            }
            PickItem {
                key: p.key(),
                detail,
                url: pr_url(p),
            }
        })
        .collect();
    app.pick = Some(Picker {
        tickets: false,
        title: pick_title(app, "PRs", prs.len()),
        items,
        at: 0,
    });
}

fn pick_key(app: &mut App, k: KeyEvent) -> Step {
    let Some(p) = app.pick.as_mut() else {
        return Step::Stay;
    };
    let n = p.items.len();
    let chosen = match k.code {
        KeyCode::Up | KeyCode::Char('k') if !k.modifiers.contains(KeyModifiers::CONTROL) => {
            p.at = p.at.saturating_sub(1);
            None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            p.at = (p.at + 1).min(n.saturating_sub(1));
            None
        }
        KeyCode::Char('p') if k.modifiers.contains(KeyModifiers::CONTROL) => {
            p.at = p.at.saturating_sub(1);
            None
        }
        KeyCode::Char('n') if k.modifiers.contains(KeyModifiers::CONTROL) => {
            p.at = (p.at + 1).min(n.saturating_sub(1));
            None
        }
        KeyCode::Home => {
            p.at = 0;
            None
        }
        KeyCode::End => {
            p.at = n.saturating_sub(1);
            None
        }
        KeyCode::Enter | KeyCode::Char('o') => Some(p.at),
        KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => {
            let i = c as usize - '1' as usize;
            (i < n).then_some(i)
        }
        KeyCode::Char('y') | KeyCode::Char('c') => {
            let item = &p.items[p.at];
            let text = item.url.clone().unwrap_or_else(|| item.key.clone());
            launch::copy(&text);
            app.status = format!("Copied: {text}");
            app.pick = None;
            return Step::Stay;
        }
        _ => {
            app.pick = None;
            return Step::Stay;
        }
    };
    if let Some(i) = chosen {
        let Some(p) = app.pick.take() else {
            return Step::Stay;
        };
        let item = &p.items[i];
        if p.tickets {
            open_ticket(app, &item.key);
        } else {
            open(app, item.url.clone(), "PR");
        }
    }
    Step::Stay
}

fn open(app: &mut App, url: Option<String>, what: &str) {
    app.status = match url {
        Some(u) => match launch::open_url(&u) {
            Ok(()) => format!("Opened {u}"),
            Err(e) => format!("{e}"),
        },
        None => format!("No {what} for this selection"),
    };
}

/// Run an action; a new tab for a session that's already open switches to it instead.
fn act(
    app: &mut App,
    a: Action,
    db: &mut Db,
    cfg: &Config,
    confirm: &Option<(String, Action)>,
) -> Result<Step> {
    if a == Action::NewTab
        && let Some(s) = app.target().cloned()
        && let Some(step) = already_open(app, db, &s, a, confirm)
    {
        return Ok(step);
    }
    do_action(app, a, db, cfg)
}

fn do_action(app: &mut App, a: Action, db: &mut Db, cfg: &Config) -> Result<Step> {
    match a {
        Action::OpenPr => {
            let prs = app.target_prs();
            if prs.len() > 1 {
                open_pr_picker(app, &prs);
            } else {
                let url = app.target_pr_url();
                open(app, url, "PR");
            }
        }
        Action::OpenTicket => {
            let keys = app.target_tickets();
            match keys.as_slice() {
                [] => app.status = "No ticket key (like ABC-123) found for this selection".into(),
                [key] => open_ticket(app, key),
                _ => open_ticket_picker(app, &keys),
            }
        }
        Action::OpenCloud => {
            let url = app.target().and_then(|s| {
                s.cloud_id
                    .as_ref()
                    .map(|c| format!("https://claude.ai/code/{c}"))
            });
            open(app, url, "claude.ai session");
        }
        Action::View => {
            if let Some(s) = app.target().cloned() {
                if !std::path::Path::new(&crate::keep::readable(&s)).exists() {
                    app.status = "The transcript file is gone (Claude Code retention).".into();
                } else {
                    app.viewer = Some(Viewer::new(s));
                }
            }
        }
        Action::Editor => {
            if app.target().is_some() {
                match launch::chosen_editor(crate::config::Config::load().editor.as_deref()) {
                    Some(ed) => return Ok(open_in_editor(app, &ed)),
                    None => open_editor_picker(app),
                }
            }
        }
        Action::PickEditor => open_editor_picker(app),
        Action::Export => {
            if let Some(s) = app.target().cloned() {
                let dir = crate::config::data_dir().join("exports");
                std::fs::create_dir_all(&dir)?;
                let path = dir.join(transcript::file_name(&s));
                let md = transcript::to_markdown(
                    &s,
                    &transcript::load(&crate::keep::readable(&s)),
                    false,
                );
                std::fs::write(&path, md)?;
                launch::copy(&path.to_string_lossy());
                app.status = format!("Exported to {} (path copied)", path.display());
            }
        }
        Action::Pin => {
            if let Some((id, on)) = app.target().map(|s| (s.id.clone(), !s.pinned)) {
                db.set_pinned(&id, on)?;
                app.reload_keep(db)?;
                app.status = if on {
                    "Pinned: it stays on top of the list".into()
                } else {
                    "Unpinned".into()
                };
            }
        }
        Action::Hide => {
            if let Some((id, on)) = app.target().map(|s| (s.id.clone(), !s.hidden)) {
                db.set_hidden(&id, on)?;
                app.reload_keep(db)?;
                app.status = if on {
                    "Hidden. Type is:hidden to see hidden sessions.".into()
                } else {
                    "Unhidden".into()
                };
            }
        }
        Action::Note => {
            if let Some(s) = app.target() {
                app.input = Some((
                    InputKind::Note { id: s.id.clone() },
                    LineEdit::new(s.note.as_deref().unwrap_or_default()),
                ));
            }
        }
        Action::Describe => {
            if let Some(s) = app.target().cloned() {
                app.status = match crate::describe::describe_one(db, &s, &cfg.describe_model) {
                    Ok((t, _)) => {
                        app.reload_keep(db)?;
                        format!("Described: {t}")
                    }
                    Err(e) => format!("describe failed: {e}"),
                };
            }
        }
        Action::NewTab => {
            if let Some(s) = app.target() {
                app.status = match launch::open_tab(s) {
                    Ok(m) => m,
                    Err(e) => format!("{e} — use ^x y to copy the command"),
                };
            }
        }
        Action::CopyCmd => {
            if let Some(s) = app.target() {
                let cmd = launch::resume_command(s);
                launch::copy(&cmd);
                app.status = format!("Copied: {cmd}   (^y copies the session id)");
            }
        }
        Action::Resume => {}
        Action::CopyId => {
            if let Some(s) = app.target() {
                launch::copy(&s.id);
                app.status = format!(
                    "Copied the session id {}   (^x y copies the resume command)",
                    s.id
                );
            }
        }
        Action::ResumeWith => {
            if let Some(s) = app.target().cloned() {
                if s.missing && !s.kept {
                    app.status = "This transcript was deleted by Claude Code's retention; it can't be resumed.".into();
                } else {
                    let metas = app.pr_metas();
                    let prompt = crate::prompts::fix_prompt(&s, &metas).unwrap_or_default();
                    app.input = Some((
                        InputKind::ResumePrompt { id: s.id.clone() },
                        LineEdit::new(&prompt),
                    ));
                }
            }
        }
        Action::OnlyProject => {
            if let Some(&p) = app.target_idx().and_then(|i| app.project_of.get(i)) {
                let root = app.projects[p].root.clone();
                app.toggle_project(db, &root, true);
            }
        }
        Action::Handoff => {
            if let Some(s) = app.target().cloned() {
                let path = crate::keep::readable(&s);
                let brief = crate::prompts::handoff(&s, &path, &app.pr_metas());
                return Ok(Step::Exit(Outcome::Fresh(Box::new(s), brief)));
            }
        }
    }
    Ok(Step::Stay)
}

fn open_editor_picker(app: &mut App) {
    let found = launch::detect_editors();
    if found.is_empty() {
        app.status = "No editors found. Set one with: ccrumbs editor set <command>".into();
    } else {
        let current = crate::config::Config::load().editor;
        let at = current
            .and_then(|c| found.iter().position(|e| e.command == c))
            .unwrap_or(0);
        app.editor_pick = Some((found, at));
    }
}

/// Open the target session's project with `editor`.
fn open_in_editor(app: &mut App, editor: &str) -> Step {
    let Some(s) = app.target() else {
        return Step::Stay;
    };
    let dir = s.resume_dir();
    match launch::editor_command(editor, &dir) {
        Err(e) => app.status = format!("{e}"),
        Ok((mut cmd, true)) => {
            app.status = match cmd
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(_) => format!(
                    "Opened {} with {editor}  (^x i to choose another editor)",
                    home_short(&dir)
                ),
                Err(e) => format!("Could not start {editor}: {e}"),
            };
        }
        Ok((cmd, false)) => return Step::Suspend(cmd),
    }
    Step::Stay
}

fn editor_pick_key(app: &mut App, k: KeyEvent) -> Result<Step> {
    let Some((list, at)) = app.editor_pick.as_mut() else {
        return Ok(Step::Stay);
    };
    let chosen = match k.code {
        KeyCode::Esc => {
            app.editor_pick = None;
            return Ok(Step::Stay);
        }
        KeyCode::Up => {
            *at = at.saturating_sub(1);
            None
        }
        KeyCode::Down => {
            *at = (*at + 1).min(list.len() - 1);
            None
        }
        KeyCode::Enter => Some(*at),
        KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => {
            let i = c as usize - '1' as usize;
            (i < list.len()).then_some(i)
        }
        _ => None,
    };
    if let Some(i) = chosen {
        let ed = list[i].clone();
        app.editor_pick = None;
        crate::config::set_editor(Some(&ed.command))?;
        let step = open_in_editor(app, &ed.command);
        if matches!(step, Step::Stay) && !app.status.starts_with("Could not") {
            app.status = format!(
                "{} is now your editor (^x i to change).  {}",
                ed.label, app.status
            );
        }
        return Ok(step);
    }
    Ok(Step::Stay)
}

fn viewer_key(app: &mut App, k: KeyEvent) -> Step {
    let Some(v) = app.viewer.as_mut() else {
        return Step::Stay;
    };
    if let Some(input) = v.input.as_mut() {
        match k.code {
            KeyCode::Esc if input.has_selection() => input.deselect(),
            KeyCode::Esc => v.input = None,
            KeyCode::Enter => {
                v.find = input.as_str().to_string();
                v.input = None;
                v.found = None;
                if !v.find_next(true) {
                    app.status = format!("\"{}\" not found", v.find);
                }
            }
            _ => {
                input.key(&k);
            }
        }
        return Step::Stay;
    }
    let page = v.height.saturating_sub(2).max(1);
    let last = v.rows.len().saturating_sub(1);
    match k.code {
        KeyCode::Esc | KeyCode::Char('q') => app.viewer = None,
        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
            return Step::Exit(Outcome::Quit);
        }
        KeyCode::Enter => {
            let s = v.session.clone();
            if !s.missing || s.kept {
                return Step::Exit(Outcome::Resume(Box::new(s)));
            }
        }
        KeyCode::Up | KeyCode::Char('k') => v.scroll = v.scroll.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => v.scroll = (v.scroll + 1).min(last),
        KeyCode::PageUp | KeyCode::Char('b') => v.scroll = v.scroll.saturating_sub(page),
        KeyCode::PageDown | KeyCode::Char(' ') | KeyCode::Char('f') => {
            v.scroll = (v.scroll + page).min(last)
        }
        KeyCode::Home | KeyCode::Char('g') => v.scroll = 0,
        KeyCode::End | KeyCode::Char('G') => v.scroll = last.saturating_sub(page),
        KeyCode::Char('/') => v.input = Some(LineEdit::default()),
        KeyCode::Char('n') => {
            if !v.find_next(true) && !v.find.is_empty() {
                app.status = format!("\"{}\" not found", v.find);
            }
        }
        KeyCode::Char('N') => {
            v.find_next(false);
        }
        KeyCode::Char('o') => {
            v.outputs = !v.outputs;
            v.width = 0; // force rebuild
        }
        _ => {}
    }
    Step::Stay
}

fn input_key(app: &mut App, k: KeyEvent, db: &mut Db) -> Result<Step> {
    let Some((kind, text)) = app.input.as_mut() else {
        return Ok(Step::Stay);
    };
    match k.code {
        KeyCode::Esc if text.has_selection() => text.deselect(),
        KeyCode::Esc => app.input = None,
        KeyCode::Enter => {
            let (kind, text) = (kind.clone(), text.as_str().trim().to_string());
            app.input = None;
            match kind {
                InputKind::Note { id } => {
                    db.set_note(&id, Some(&text))?;
                    app.reload_keep(db)?;
                    app.status = if text.is_empty() {
                        "Note cleared".into()
                    } else {
                        "Note saved (it's searchable too)".into()
                    };
                }
                InputKind::ResumePrompt { id } => {
                    let Some(s) = app.sessions.iter().find(|s| s.id == id).cloned() else {
                        return Ok(Step::Stay);
                    };
                    if s.live.is_some() {
                        // It's open elsewhere: go there, with the message ready to paste.
                        if !text.is_empty() {
                            launch::copy(&text);
                        }
                        if let Some(l) = &s.live {
                            return Ok(match crate::live::focus(l) {
                                Ok(m) => Step::Exit(Outcome::Switched(format!(
                                    "\"{}\" is already open: {m}. The message is on your clipboard.",
                                    truncate(&s.title(), 50)
                                ))),
                                Err(e) => {
                                    app.status = format!(
                                        "{e}. The message is on your clipboard: paste it there."
                                    );
                                    Step::Stay
                                }
                            });
                        }
                    }
                    return Ok(Step::Exit(Outcome::ResumeWith(Box::new(s), text)));
                }
                InputKind::TicketLink { prefix, key } => {
                    if text.is_empty() {
                        app.status = "No link saved".into();
                        return Ok(Step::Stay);
                    }
                    match crate::config::ticket_template(&text).and_then(|tpl| {
                        crate::config::set_ticket_url(&prefix, &tpl)?;
                        Ok(tpl)
                    }) {
                        Err(e) => app.status = format!("Could not save the link: {e}"),
                        Ok(tpl) => {
                            app.reload_keep(db)?;
                            let url = tpl.replace("{key}", &key);
                            let _ = launch::open_url(&url);
                            app.status = format!(
                                "Saved {prefix} links as {tpl} and opened {key}. Change it with `ccrumbs tickets set`."
                            );
                        }
                    }
                }
            }
        }
        _ => {
            text.key(&k);
        }
    }
    Ok(Step::Stay)
}

/// Before resuming (Enter) or opening a tab (^o): if the session is already open in a
/// running claude, switch there instead. Returns the step to take, or None to go on.
fn already_open(
    app: &mut App,
    db: &Db,
    s: &SessionRow,
    action: Action,
    confirm: &Option<(String, Action)>,
) -> Option<Step> {
    s.live.as_ref()?;
    // The marks can be a few seconds old: check again before switching to it.
    app.refresh_live(db);
    let s = app.sessions.iter().find(|x| x.id == s.id)?.clone();
    let live = s.live.as_ref()?;
    if confirm
        .as_ref()
        .is_some_and(|(id, a)| *id == s.id && *a == action)
    {
        return None;
    }
    match crate::live::focus(live) {
        Ok(m) => Some(Step::Exit(Outcome::Switched(format!(
            "\"{}\" is already open: {m}",
            truncate(&s.title(), 50)
        )))),
        Err(e) => {
            let key = if action == Action::NewTab {
                "^o"
            } else {
                "Enter"
            };
            app.status = format!("{e} — {key} again opens a second copy");
            app.confirm_again = Some((s.id.clone(), action));
            Some(Step::Stay)
        }
    }
}

fn on_key(
    app: &mut App,
    k: KeyEvent,
    db: &mut Db,
    cfg: &Config,
    confirm: Option<(String, Action)>,
) -> Result<Step> {
    let m = k.modifiers;
    let shift = m.contains(KeyModifiers::SHIFT);
    // Alt+key works like Ctrl+key, for when tmux, zellij or an editor's terminal
    // takes the Ctrl shortcut. Except Alt-b / Alt-f / Alt-d: those are what macOS
    // terminals send for Option+← / Option+→ / Option+Delete, so they edit words.
    let alt_word = m.contains(KeyModifiers::ALT)
        && !m.contains(KeyModifiers::CONTROL)
        && matches!(k.code, KeyCode::Char('b' | 'f' | 'd' | 'B' | 'F' | 'D'));
    let ctrl = m.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) && !alt_word;
    if app.viewer.is_none()
        && app.input.is_none()
        && app.editor_pick.is_none()
        && app.pick.is_none()
    {
        match k.code {
            KeyCode::F(1) => {
                app.help = !app.help;
                return Ok(Step::Stay);
            }
            KeyCode::F(2) => {
                app.menu = !app.menu;
                return Ok(Step::Stay);
            }
            _ => {}
        }
    }
    app.status.clear();
    if app.help {
        app.help = false;
        return Ok(Step::Stay);
    }
    if app.viewer.is_some() {
        return Ok(viewer_key(app, k));
    }
    if app.input.is_some() {
        return input_key(app, k, db);
    }
    if app.editor_pick.is_some() {
        return editor_pick_key(app, k);
    }
    if app.pick.is_some() {
        return Ok(pick_key(app, k));
    }
    if app.menu {
        app.menu = false;
        if let KeyCode::Char(c) = k.code
            && let Some((_, a, _)) = MENU.iter().find(|(key, _, _)| *key == c)
        {
            return act(app, *a, db, cfg, &confirm);
        }
        return Ok(Step::Stay);
    }
    if app.tab == Tab::Projects && k.code == KeyCode::Enter && ctrl {
        // Alt-Enter on a project: show only it (again: show every project).
        if let Some(root) = app.selected_project().map(|p| p.root.clone()) {
            app.toggle_project(db, &root, true);
        }
        return Ok(Step::Stay);
    }
    let action = match (k.code, ctrl) {
        // Alt-Enter: resume with a message.
        (KeyCode::Enter, true) => Some(Action::ResumeWith),
        (KeyCode::Char('x'), true) => {
            app.menu = true;
            return Ok(Step::Stay);
        }
        (KeyCode::Char('b'), true) => Some(Action::OpenPr),
        (KeyCode::Char('k'), true) => Some(Action::OpenTicket),
        (KeyCode::Char('v'), true) => Some(Action::View),
        (KeyCode::Char('l'), true) => Some(Action::Editor),
        (KeyCode::Char('s'), true) => Some(Action::Pin),
        (KeyCode::Char('d'), true) => Some(Action::Describe),
        (KeyCode::Char('o'), true) => Some(Action::NewTab),
        (KeyCode::Char('y'), true) => Some(Action::CopyId),
        _ => None,
    };
    if let Some(a) = action {
        return act(app, a, db, cfg, &confirm);
    }
    let query_empty = app.query.is_empty();
    match (k.code, ctrl) {
        (KeyCode::Char('c'), true) => return Ok(Step::Exit(Outcome::Quit)),
        (KeyCode::Esc, _) => {
            if app.query.has_selection() {
                app.query.deselect();
            } else if query_empty && !app.only.is_empty() {
                // First Esc shows every project again; the next one quits.
                app.only.clear();
                if let Some(h) = &app.launch_dir {
                    crate::projects::remember(h, &app.only);
                }
                app.refilter(db);
                app.status = "Showing every project (Esc again quits)".into();
            } else if query_empty {
                return Ok(Step::Exit(Outcome::Quit));
            } else {
                app.query.clear();
                app.refilter(db);
            }
        }
        (KeyCode::Enter, _) => match app.tab {
            Tab::Sessions => {
                if let Some(s) = app.selected().cloned() {
                    if s.missing && !s.kept {
                        app.status = "This transcript was deleted by Claude Code's retention; it can't be resumed.".into();
                    } else if let Some(step) = already_open(app, db, &s, Action::Resume, &confirm) {
                        return Ok(step);
                    } else {
                        return Ok(Step::Exit(Outcome::Resume(Box::new(s))));
                    }
                }
            }
            Tab::Tasks => {
                if let Some(t) = app.selected_task() {
                    let (id, title) = (t.id, t.title.clone());
                    app.query.set(&format!("task:{id}"));
                    app.tab = Tab::Sessions;
                    app.refilter(db);
                    app.status = format!(
                        "Sessions of task \"{}\" — Enter to resume",
                        truncate(&title, 50)
                    );
                }
            }
            Tab::Projects => {
                if let Some(root) = app.selected_project().map(|p| p.root.clone()) {
                    app.toggle_project(db, &root, false);
                }
            }
            Tab::Prs => {
                if let Some(p) = app.selected_pr() {
                    let q = if p.repo.is_empty() {
                        format!("#{}", p.number)
                    } else {
                        p.key()
                    };
                    app.query.set(&q);
                    app.tab = Tab::Sessions;
                    app.refilter(db);
                    app.status = format!("Sessions linked to {q} — Enter to resume");
                }
            }
        },
        (KeyCode::Tab, _) => {
            app.tab = match app.tab {
                Tab::Sessions => Tab::Tasks,
                Tab::Tasks => Tab::Prs,
                Tab::Prs => Tab::Projects,
                Tab::Projects => Tab::Sessions,
            };
            app.preview_scroll = 0;
        }
        (KeyCode::BackTab, _) => {
            app.tab = match app.tab {
                Tab::Sessions => Tab::Projects,
                Tab::Tasks => Tab::Sessions,
                Tab::Prs => Tab::Tasks,
                Tab::Projects => Tab::Prs,
            };
            app.preview_scroll = 0;
        }
        (KeyCode::Char('g'), true) => match &app.ctx {
            None => {
                app.status =
                    "Not started inside a project, so there's no \"here\" to rank by.".into()
            }
            Some(c) => {
                app.here_first = !app.here_first;
                app.status = if app.here_first {
                    format!("Sessions from {} first", c.label())
                } else {
                    "Global ranking: newest first, wherever they ran".into()
                };
                app.refilter(db);
            }
        },
        (KeyCode::Char('t'), true) => {
            app.hide_quick = !app.hide_quick;
            app.status = if app.hide_quick {
                "Hiding one-off quick sessions (1 prompt, no edits, no PRs)".into()
            } else {
                "Showing all sessions".into()
            };
            app.refilter(db);
        }
        (KeyCode::Char('f'), true) => {
            app.deep = !app.deep;
            app.status = if app.deep {
                "Full-text search ON (prompts, replies, commands)".into()
            } else {
                "Full-text search OFF".into()
            };
            app.refilter(db);
        }
        (KeyCode::Char('r'), true) => {
            let rep = crate::index::run(db, cfg, false)?;
            app.reload(db)?;
            app.status = format!(
                "Reindexed: {} updated of {} in {}ms",
                rep.updated, rep.scanned, rep.millis
            );
        }
        // Shift+↑↓ scroll the card; ←→ do too while there's no text to move in.
        (KeyCode::Up, _) if shift => app.preview_scroll = app.preview_scroll.saturating_sub(3),
        (KeyCode::Down, _) if shift => app.preview_scroll = app.preview_scroll.saturating_add(3),
        (KeyCode::Right, false) if query_empty && !shift => {
            app.preview_scroll = app.preview_scroll.saturating_add(3)
        }
        (KeyCode::Left, false) if query_empty && !shift => {
            app.preview_scroll = app.preview_scroll.saturating_sub(3)
        }
        (KeyCode::Up, _) | (KeyCode::Char('p'), true) => app.move_by(-1),
        (KeyCode::Down, _) | (KeyCode::Char('n'), true) => app.move_by(1),
        (KeyCode::PageUp, _) => app.move_by(-10),
        (KeyCode::PageDown, _) => app.move_by(10),
        // Home / End go to the ends of the search text, or of the list when it's empty.
        (KeyCode::Home, _) if query_empty || m.contains(KeyModifiers::CONTROL) => {
            app.move_by(-100_000)
        }
        (KeyCode::End, _) if query_empty || m.contains(KeyModifiers::CONTROL) => {
            app.move_by(100_000)
        }
        (KeyCode::Char('?'), false) if query_empty => app.help = true,
        _ => {
            if app.query.key(&k) == Edit::Changed {
                app.refilter(db);
            }
        }
    }
    Ok(Step::Stay)
}

fn pr_url(p: &PrEntry) -> Option<String> {
    p.meta.as_ref().and_then(|m| m.url.clone()).or_else(|| {
        (!p.repo.is_empty()).then(|| format!("https://github.com/{}/pull/{}", p.repo, p.number))
    })
}

fn draw(f: &mut Frame, app: &mut App) {
    let [top, main, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(f.area());
    // Our own background, so the look doesn't depend on the terminal's palette.
    f.render_widget(
        Block::new().style(Style::new().bg(th::bg()).fg(th::fg())),
        f.area(),
    );
    f.render_widget(Block::new().style(Style::new().bg(th::bar())), top);
    f.render_widget(Block::new().style(Style::new().bg(th::bar())), bottom);

    let wide = main.width >= 100;
    let lw = if wide {
        (main.width * 40 / 100).clamp(38, 64)
    } else {
        main.width
    };
    view::header(f, app, top, if wide { lw } else { 0 });
    if app.viewer.is_some() {
        draw_viewer(f, app, main, bottom);
        return;
    }
    let (left, right) = if wide {
        let [l, d, r] = Layout::horizontal([
            Constraint::Length(lw),
            Constraint::Length(1),
            Constraint::Min(10),
        ])
        .areas(main);
        f.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "│",
                    Style::new().fg(th::faint())
                ));
                d.height as usize
            ]),
            d,
        );
        (l, r)
    } else {
        let [l, r] =
            Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(main);
        (l, r)
    };
    f.render_widget(Block::new().style(Style::new().bg(th::panel())), right);
    match app.tab {
        Tab::Sessions => {
            view::session_list(f, app, left);
            view::session_card(f, app, right);
        }
        Tab::Tasks => {
            view::task_list(f, app, left);
            view::task_card(f, app, right);
        }
        Tab::Prs => {
            view::pr_list(f, app, left);
            view::pr_card(f, app, right);
        }
        Tab::Projects => {
            view::project_list(f, app, left);
            view::project_card(f, app, right);
        }
    }
    if app.menu {
        draw_menu(f, app, main);
    }
    if app.editor_pick.is_some() {
        draw_editor_pick(f, app, main);
    }
    if app.pick.is_some() {
        draw_pick(f, app, main);
    }
    if app.help {
        view::help(f, main);
    }
    view::footer(f, app, bottom);
}

fn draw_menu(f: &mut Frame, app: &App, area: Rect) {
    let target = app
        .target()
        .map(|s| truncate(&s.title(), 44))
        .unwrap_or_else(|| "nothing selected".into());
    let items: Vec<Line<'static>> = MENU
        .iter()
        .map(|(key, _, what)| {
            Line::from(vec![
                Span::styled(
                    format!(" {key} "),
                    Style::new()
                        .fg(th::on_accent())
                        .bg(th::accent())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("  {what}")),
            ])
        })
        .collect();
    view::popup(
        f,
        area,
        "Actions",
        vec![Line::from(Span::styled(target, BOLD)), Line::raw("")],
        items,
        vec![
            Line::raw(""),
            Line::from(Span::styled("any other key closes", dim())),
        ],
        50,
    );
}

/// The `^k` / `^b` list: every ticket or PR of the selection, one per line.
fn draw_pick(f: &mut Frame, app: &App, area: Rect) {
    let Some(p) = &app.pick else { return };
    let w = 96.min(area.width);
    let inner_w = w.saturating_sub(2) as usize;
    let key_w = p
        .items
        .iter()
        .map(|i| crate::text::width(&i.key))
        .max()
        .unwrap_or(0)
        .min(inner_w / 2);
    // Room for the items: the screen minus border, title gap and the hint line.
    let max_rows = (area.height as usize).saturating_sub(5).max(1);
    let first = p.at.saturating_sub(max_rows.saturating_sub(1));
    let mut lines = vec![];
    for (i, item) in p.items.iter().enumerate().skip(first).take(max_rows) {
        let sel = i == p.at;
        let st = if sel {
            Style::new().bg(th::sel()).fg(th::bright())
        } else {
            Style::new()
        };
        let num = if i < 9 {
            format!(" {} ", i + 1)
        } else {
            "   ".into()
        };
        let key_color = if p.tickets { th::teal() } else { th::bright() };
        let key = truncate(&item.key, key_w);
        let pad = key_w.saturating_sub(crate::text::width(&key));
        let detail_w = inner_w.saturating_sub(key_w + 7);
        let detail = truncate(&item.detail, detail_w.max(4));
        let fill = detail_w.saturating_sub(crate::text::width(&detail));
        lines.push(Line::from(vec![
            Span::styled(num, Style::new().fg(th::accent())),
            Span::styled(
                format!(" {key}{} ", " ".repeat(pad)),
                st.fg(key_color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {detail}{}", " ".repeat(fill)),
                if sel { st.fg(th::fg()) } else { dim() },
            ),
        ]));
    }
    let more = p.items.len().saturating_sub(first + lines.len());
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        format!(
            "{}↑↓ / 1-9 choose · enter open · y copy link · esc close",
            if more > 0 || first > 0 {
                format!("{} of {} · ", p.at + 1, p.items.len())
            } else {
                String::new()
            }
        ),
        dim(),
    )));
    let h = (lines.len() as u16 + 2).min(area.height);
    let r = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    };
    f.render_widget(Clear, r);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(format!(
                    " {} ",
                    truncate(&p.title, inner_w.saturating_sub(2))
                ))
                .border_style(Style::new().fg(th::accent()))
                .style(Style::new().bg(th::panel())),
        ),
        r,
    );
}

fn draw_editor_pick(f: &mut Frame, app: &App, area: Rect) {
    let Some((list, at)) = &app.editor_pick else {
        return;
    };
    let mut lines = vec![
        Line::from(Span::styled("Open projects with…", BOLD)),
        Line::from(Span::styled("ccrumbs remembers your choice", dim())),
        Line::raw(""),
    ];
    for (i, e) in list.iter().enumerate() {
        let sel = i == *at;
        let st = if sel {
            Style::new().bg(th::sel()).fg(th::bright())
        } else {
            Style::new()
        };
        let num = if i < 9 {
            format!(" {} ", i + 1)
        } else {
            "   ".into()
        };
        lines.push(Line::from(vec![
            Span::styled(num, Style::new().fg(th::accent())),
            Span::styled(
                format!(" {:<16}", e.label),
                st.add_modifier(if sel {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            ),
            Span::styled(
                format!(
                    " {}{}",
                    truncate(&e.command, 24),
                    if e.gui { "" } else { " (terminal)" }
                ),
                if sel { st.fg(th::dim()) } else { dim() },
            ),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "↑↓ / 1-9 choose · enter open · esc cancel",
        dim(),
    )));
    let h = (lines.len() as u16 + 2).min(area.height);
    let w = 56.min(area.width);
    let r = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    };
    f.render_widget(Clear, r);
    f.render_widget(
        Paragraph::new(lines)
            .style(Style::new().bg(th::panel()))
            .block(
                Block::bordered()
                    .title(" Editor ")
                    .border_style(Style::new().fg(th::accent())),
            ),
        r,
    );
}

fn draw_viewer(f: &mut Frame, app: &mut App, main: Rect, bottom: Rect) {
    let Some(v) = app.viewer.as_mut() else { return };
    let inner_w = main.width.saturating_sub(2);
    if v.width != inner_w {
        v.rebuild(inner_w);
    }
    v.height = main.height.saturating_sub(2) as usize;
    let q = v.find.to_lowercase();
    let lines: Vec<Line> = v
        .rows
        .iter()
        .skip(v.scroll)
        .take(v.height)
        .map(|(st, t)| {
            if !q.is_empty() && t.to_lowercase().contains(&q) {
                Line::from(Span::styled(t.clone(), st.bg(th::find())))
            } else {
                Line::from(Span::styled(t.clone(), *st))
            }
        })
        .collect();
    let pct = if v.rows.len() <= v.height {
        100
    } else {
        (v.scroll + v.height).min(v.rows.len()) * 100 / v.rows.len()
    };
    let title = format!(
        " {} · {} · {pct}% ",
        truncate(&v.session.title(), 60),
        v.session.short_id()
    );
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(title)
                .border_style(Style::new().fg(th::accent())),
        ),
        main,
    );
    let help = if let Some(input) = &v.input {
        let mut v = vec![Span::styled("/", Style::new().fg(th::amber()))];
        v.extend(view::field_spans(
            input,
            (bottom.width as usize).saturating_sub(2),
            th::amber(),
        ));
        Line::from(v)
    } else if !app.status.is_empty() {
        Line::from(Span::styled(
            app.status.clone(),
            Style::new().fg(th::amber()),
        ))
    } else {
        let k = |key: &'static str, what: &'static str| {
            vec![
                Span::styled(key, Style::new().fg(th::accent())),
                Span::styled(format!(" {what}  "), dim()),
            ]
        };
        let mut x = Vec::new();
        x.extend(k("enter", "resume this session"));
        x.extend(k("↑↓ space b", "scroll"));
        x.extend(k("g G", "top/end"));
        x.extend(k("/", "find"));
        x.extend(k("n N", "next/prev"));
        x.extend(k(
            "o",
            if v.outputs {
                "hide tool output"
            } else {
                "show tool output"
            },
        ));
        x.extend(k("esc", "back"));
        Line::from(x)
    };
    f.render_widget(Paragraph::new(help), bottom);
}
