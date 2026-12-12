//! `ccrumbs watch`: tell you when an open session starts waiting for you, or one of
//! your PRs starts needing you, with a desktop notification.

use crate::config::Config;
use crate::db::Db;
use crate::live::Activity;
use crate::model::SessionRow;
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub struct Opts {
    pub interval: u64,
    pub prs: bool,
    pub notify: bool,
    pub bell: bool,
}

/// Something worth telling you about.
#[derive(Debug, PartialEq, Eq)]
pub struct Event {
    pub id: String,
    pub title: String,
    pub body: String,
    /// About a PR (`ccrumbs fix` it), not an open session.
    pub pr: bool,
}

/// What's waiting for you now that wasn't the last time.
fn waiting_changes(
    before: &HashMap<String, Activity>,
    sessions: &[SessionRow],
) -> (HashMap<String, Activity>, Vec<Event>) {
    let mut now = HashMap::new();
    let mut events = Vec::new();
    for s in sessions {
        let Some(l) = &s.live else { continue };
        now.insert(s.id.clone(), l.activity);
        let was = before.get(&s.id).copied().unwrap_or(Activity::Working);
        if l.activity.needs_you() && l.activity != was {
            events.push(Event {
                id: s.id.clone(),
                title: match l.activity {
                    Activity::Blocked => "Claude may need your OK".into(),
                    _ => "Claude is waiting for you".into(),
                },
                body: format!(
                    "{} · {}",
                    crate::text::truncate(&s.title(), 60),
                    s.project_name()
                ),
                pr: false,
            });
        }
    }
    (now, events)
}

/// Reasons a PR needs you that weren't there before.
fn needs_changes(seen: &mut HashSet<(String, String)>, sessions: &[SessionRow]) -> Vec<Event> {
    let mut events = Vec::new();
    for s in sessions {
        for n in &s.needs {
            if seen.insert((s.id.clone(), n.clone())) {
                events.push(Event {
                    id: s.id.clone(),
                    title: "A PR needs you".into(),
                    body: format!("{n} · {}", crate::text::truncate(&s.title(), 50)),
                    pr: true,
                });
            }
        }
    }
    events
}

/// A desktop notification: `osascript` on macOS, `notify-send` on Linux.
fn notify(title: &str, body: &str) {
    use std::process::{Command, Stdio};
    let quiet = |c: &mut Command| {
        let _ = c.stdout(Stdio::null()).stderr(Stdio::null()).status();
    };
    if cfg!(target_os = "macos") {
        let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        quiet(Command::new("osascript").args([
            "-e",
            &format!(
                "display notification \"{}\" with title \"ccrumbs\" subtitle \"{}\"",
                q(body),
                q(title)
            ),
        ]));
    } else if cfg!(unix) && crate::launch::which("notify-send") {
        quiet(Command::new("notify-send").args(["-a", "ccrumbs", title, body]));
    }
}

fn load(db: &mut Db, cfg: &Config) -> Result<Vec<SessionRow>> {
    crate::index::run(db, cfg, false)?;
    let mut sessions = db.load_sessions()?;
    crate::live::annotate(&mut sessions);
    Ok(sessions)
}

pub fn run(db: &mut Db, cfg: &Config, o: Opts) -> Result<()> {
    if !cfg!(unix) {
        anyhow::bail!("`ccrumbs watch` needs macOS or Linux (it finds open sessions with ps)");
    }
    let prs = o.prs && crate::github::available();
    let mut sessions = load(db, cfg)?;
    let (mut activity, _) = waiting_changes(&HashMap::new(), &sessions);
    let mut seen: HashSet<(String, String)> = HashSet::new();
    needs_changes(&mut seen, &sessions);
    let waiting = sessions.iter().filter(|s| s.waiting()).count();
    let open = sessions.iter().filter(|s| s.live.is_some()).count();
    let needing = sessions.iter().filter(|s| !s.needs.is_empty()).count();
    println!(
        "Watching {open} open session{} ({waiting} waiting for you){}. Ctrl-C stops.",
        if open == 1 { "" } else { "s" },
        if prs {
            format!(" and your PRs ({needing} need you)")
        } else {
            String::new()
        }
    );
    let mut last_pr_check: Option<Instant> = None;
    loop {
        if prs && last_pr_check.is_none_or(|t| t.elapsed() >= Duration::from_secs(600)) {
            last_pr_check = Some(Instant::now());
            if let Ok(meta) = db.load_prs() {
                let stale = crate::needs::stale(&sessions, &meta, chrono::Duration::minutes(10));
                if !stale.is_empty() {
                    let (_, err) = crate::needs::refresh(db, &stale);
                    if let Some(e) = err {
                        eprintln!("ccrumbs: couldn't check PR status: {e}");
                    }
                }
            }
        }
        sessions = load(db, cfg)?;
        let (now, mut events) = waiting_changes(&activity, &sessions);
        activity = now;
        events.extend(needs_changes(&mut seen, &sessions));
        for e in &events {
            println!(
                "{}  {}: {}   ccrumbs {} {}",
                chrono::Local::now().format("%H:%M"),
                e.title,
                if e.pr { "fix" } else { "go" },
                e.body,
                &e.id[..e.id.len().min(8)]
            );
            if o.notify {
                notify(&e.title, &e.body);
            }
        }
        if o.bell && !events.is_empty() {
            eprint!("\x07");
        }
        std::thread::sleep(Duration::from_secs(o.interval.max(2)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::Live;

    fn open(id: &str, a: Activity) -> SessionRow {
        SessionRow {
            id: id.into(),
            first_prompt: Some(format!("task {id}")),
            cwd: Some("/w/app".into()),
            live: Some(Live {
                pid: 1,
                tty: "pts/1".into(),
                exact: false,
                activity: a,
                since: None,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn tells_once_per_change() {
        let s = vec![open("a", Activity::Working), open("b", Activity::Waiting)];
        let (st, ev) = waiting_changes(&HashMap::new(), &s);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].id, "b");
        // Nothing new.
        let (st, ev) = waiting_changes(&st, &s);
        assert!(ev.is_empty());
        // a finishes; b stays waiting.
        let s = vec![open("a", Activity::Waiting), open("b", Activity::Waiting)];
        let (_, ev) = waiting_changes(&st, &s);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].id, "a");
        assert!(ev[0].body.contains("app"));

        let mut seen = HashSet::new();
        let mut n = open("c", Activity::Working);
        n.needs = vec!["CI failing on #7".into()];
        assert_eq!(needs_changes(&mut seen, std::slice::from_ref(&n)).len(), 1);
        assert!(needs_changes(&mut seen, &[n]).is_empty());
    }
}
