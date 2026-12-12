//! `ccrumbs blame file:line`: which Claude Code session wrote this code?
//!
//! `git blame` gives the commit of each line. A session is matched to a commit by,
//! strongest first:
//! 1. the commit's SHA in the session's own `git commit` output;
//! 2. a claude.ai session link in the commit message (cloud sessions sign commits);
//! 3. the PR number in a squash or merge commit's subject (`… (#42)`) and the
//!    sessions that created or worked on that PR;
//! 4. a session that edited the file and was active when the commit was made.
//!
//! Lines that aren't committed yet, and commits nothing above explains, are looked
//! up in the transcripts of the sessions that edited the file: the session whose
//! edits contain the line wrote it.

use crate::model::{Role, SessionRow};
use anyhow::{Context as _, Result, bail};
use regex::Regex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

static PR_IN_SUBJECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\(#(\d+)\)\s*$|^Merge pull request #(\d+)\b)").unwrap());
static CLOUD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"claude\.ai/code/(session_[A-Za-z0-9]+)").unwrap());

const UNCOMMITTED: &str = "0000000000000000000000000000000000000000";

/// One run of lines from the same commit, and the sessions behind it.
#[derive(Debug)]
pub struct Chunk {
    pub first: u32,
    pub last: u32,
    pub sha: String,
    pub subject: String,
    pub author: String,
    pub time: Option<chrono::DateTime<chrono::Utc>>,
    /// The lines' text, for matching against transcripts.
    pub lines: Vec<String>,
    /// (session index, how it was matched), strongest first.
    pub hits: Vec<(usize, String)>,
}

impl Chunk {
    pub fn committed(&self) -> bool {
        self.sha != UNCOMMITTED
    }
}

/// `path[:line[-end]]` or `path#Lline` → (path, range).
pub fn parse_target(t: &str) -> (String, Option<(u32, u32)>) {
    let range = |r: &str| -> Option<(u32, u32)> {
        let r = r.trim_start_matches('L');
        let (a, b) = r.split_once(['-', ',']).unwrap_or((r, r));
        let a: u32 = a.trim_start_matches('L').parse().ok()?;
        let b: u32 = b.trim_start_matches('L').parse().ok()?;
        (a >= 1 && b >= a).then_some((a, b))
    };
    for sep in ['#', ':'] {
        if let Some((p, r)) = t.rsplit_once(sep)
            && let Some(rg) = range(r)
        {
            return (p.to_string(), Some(rg));
        }
    }
    (t.to_string(), None)
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Parse `git blame --porcelain` into runs of consecutive lines per commit.
fn parse_porcelain(text: &str) -> Vec<Chunk> {
    let mut info: HashMap<String, (String, String, Option<i64>)> = HashMap::new();
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut cur: Option<(String, u32)> = None;
    let header = |l: &str| -> Option<(String, u32)> {
        let mut it = l.split(' ');
        let sha = it.next()?;
        if sha.len() != 40 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        it.next()?;
        let line: u32 = it.next()?.parse().ok()?;
        Some((sha.to_string(), line))
    };
    for l in text.lines() {
        if let Some(content) = l.strip_prefix('\t') {
            let Some((sha, line)) = cur.take() else {
                continue;
            };
            let (subject, author, t) = info.get(&sha).cloned().unwrap_or_default();
            match chunks.last_mut() {
                Some(c) if c.sha == sha && c.last + 1 == line => {
                    c.last = line;
                    c.lines.push(content.to_string());
                }
                _ => chunks.push(Chunk {
                    first: line,
                    last: line,
                    sha,
                    subject,
                    author,
                    time: t.and_then(|t| chrono::DateTime::from_timestamp(t, 0)),
                    lines: vec![content.to_string()],
                    hits: vec![],
                }),
            }
        } else if let Some(h) = header(l) {
            info.entry(h.0.clone()).or_default();
            cur = Some(h);
        } else if let Some((sha, _)) = &cur {
            let e = info.entry(sha.clone()).or_default();
            if let Some(v) = l.strip_prefix("summary ") {
                e.0 = v.to_string();
            } else if let Some(v) = l.strip_prefix("author ") {
                e.1 = v.to_string();
            } else if let Some(v) = l.strip_prefix("author-time ") {
                e.2 = v.parse().ok();
            }
        }
    }
    chunks
}

fn norm(p: &str) -> String {
    crate::text::norm_path(p)
}

/// Did session `s` edit the file at absolute path `abs`?
fn edited(s: &SessionRow, abs: &str) -> bool {
    let base = norm(&s.resume_dir());
    s.files_edited.iter().any(|f| {
        let full = if Path::new(f).is_absolute() {
            norm(f)
        } else {
            format!("{base}/{}", norm(f))
        };
        full == abs
    })
}

/// The session's transcript contains `line` inside a tool call's input (as JSON text).
fn wrote(transcript: &str, line: &str) -> bool {
    let Ok(quoted) = serde_json::to_string(line) else {
        return false;
    };
    let needle = &quoted[1..quoted.len() - 1];
    transcript.contains(needle)
}

/// Which sessions wrote `file` (lines `range`, or all of it).
pub fn blame(
    sessions: &[SessionRow],
    file: &str,
    range: Option<(u32, u32)>,
) -> Result<(PathBuf, Vec<Chunk>)> {
    let path = crate::text::canonical(file).with_context(|| format!("can't find {file}"))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let root = PathBuf::from(
        git(dir, &["rev-parse", "--show-toplevel"])
            .context("not inside a git repository")?
            .trim(),
    );
    let rel = path
        .strip_prefix(crate::text::canonical(&root).unwrap_or(root.clone()))
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/");
    let mut args = vec!["blame".to_string(), "--porcelain".to_string()];
    if let Some((a, b)) = range {
        args.push(format!("-L{a},{b}"));
    }
    args.push("--".into());
    args.push(rel.clone());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut chunks = parse_porcelain(&git(&root, &arg_refs)?);
    let abs = norm(&path.to_string_lossy());
    let repo = crate::index::git_repo(&root.to_string_lossy());
    let same_repo = |s: &SessionRow| match (&repo, &s.repo) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => {
            let d = norm(&s.resume_dir());
            let r = norm(&root.to_string_lossy());
            d == r || d.starts_with(&format!("{r}/"))
        }
    };
    let editors: Vec<usize> = (0..sessions.len())
        .filter(|&i| edited(&sessions[i], &abs))
        .collect();
    let mut messages: HashMap<String, String> = HashMap::new();
    let mut transcripts: HashMap<usize, String> = HashMap::new();
    for c in &mut chunks {
        let mut hits: Vec<(usize, String)> = Vec::new();
        let add = |i: usize, how: String, hits: &mut Vec<(usize, String)>| {
            if !hits.iter().any(|(j, _)| *j == i) {
                hits.push((i, how));
            }
        };
        if c.committed() {
            // 1. The session that ran `git commit` for it.
            for (i, s) in sessions.iter().enumerate() {
                if s.commit_shas
                    .iter()
                    .any(|x| x.len() >= 7 && c.sha.starts_with(x.as_str()))
                {
                    add(i, "made this commit".into(), &mut hits);
                }
            }
            // 2. A claude.ai session linked from the commit message.
            let msg = messages
                .entry(c.sha.clone())
                .or_insert_with(|| {
                    git(&root, &["log", "-1", "--format=%B", &c.sha]).unwrap_or_default()
                })
                .clone();
            for cap in CLOUD.captures_iter(&msg) {
                for (i, s) in sessions.iter().enumerate() {
                    if s.cloud_id.as_deref() == Some(&cap[1]) {
                        add(
                            i,
                            "its claude.ai session signed the commit".into(),
                            &mut hits,
                        );
                    }
                }
            }
            // 3. Squash / merge commit of a PR: the sessions that made the PR.
            if let Some(n) = PR_IN_SUBJECT
                .captures(&c.subject)
                .and_then(|m| m.get(1).or(m.get(2)))
                .and_then(|m| m.as_str().parse::<u32>().ok())
            {
                for (i, s) in sessions.iter().enumerate() {
                    if let Some(l) = s.prs.iter().find(|l| {
                        l.number == n
                            && matches!(l.role, Role::Created | Role::WorkedOn)
                            && (l.repo.is_empty()
                                || repo
                                    .as_deref()
                                    .is_none_or(|r| l.repo.eq_ignore_ascii_case(r)))
                    }) && same_repo(s)
                    {
                        add(
                            i,
                            format!("{} PR #{n}, which this commit merged", l.role.as_str()),
                            &mut hits,
                        );
                    }
                }
            }
            // 4. Edited the file, and was active when it was committed.
            if hits.is_empty()
                && let Some(t) = c.time
            {
                for &i in &editors {
                    let s = &sessions[i];
                    let from = s.started.as_deref().and_then(crate::text::parse_ts);
                    let to = s.ended.as_deref().and_then(crate::text::parse_ts);
                    if let (Some(a), Some(b)) = (from, to)
                        && t >= a - chrono::Duration::minutes(5)
                        && t <= b + chrono::Duration::hours(1)
                    {
                        add(
                            i,
                            "edited this file around the time of the commit".into(),
                            &mut hits,
                        );
                    }
                }
            }
        }
        // 5. Look for the lines themselves in what the editing sessions wrote.
        if hits.is_empty() {
            let wanted: Vec<&str> = c
                .lines
                .iter()
                .map(|l| l.trim())
                .filter(|l| l.chars().filter(|c| c.is_alphanumeric()).count() >= 6)
                .collect();
            if !wanted.is_empty() {
                for &i in &editors {
                    let text = transcripts.entry(i).or_insert_with(|| {
                        std::fs::read_to_string(crate::keep::readable(&sessions[i]))
                            .unwrap_or_default()
                    });
                    let n = wanted.iter().filter(|l| wrote(text, l)).count();
                    if n * 2 >= wanted.len() && n > 0 {
                        add(
                            i,
                            if wanted.len() == 1 {
                                "wrote this line (it's in its edits)".into()
                            } else {
                                format!(
                                    "wrote {n} of these {} lines (they're in its edits)",
                                    wanted.len()
                                )
                            },
                            &mut hits,
                        );
                    }
                }
                // Newest first: the last session to touch the lines left them as they are.
                hits.sort_by(|(a, _), (b, _)| sessions[*b].ended.cmp(&sessions[*a].ended));
            }
        }
        c.hits = hits;
    }
    Ok((path, chunks))
}

/// Plain-text report, for the CLI and the MCP tool.
pub fn report(
    sessions: &[SessionRow],
    file: &Path,
    chunks: &[Chunk],
    color: &dyn Fn(&str, String) -> String,
) -> String {
    let mut out = String::new();
    let name = crate::text::home_short(&file.to_string_lossy());
    let mut any = false;
    for c in chunks {
        let lines = if c.first == c.last {
            format!("{name}:{}", c.first)
        } else {
            format!("{name}:{}-{}", c.first, c.last)
        };
        let commit = if c.committed() {
            format!(
                "{}  {}  {}  {}",
                &c.sha[..8],
                c.time
                    .map(|t| t
                        .with_timezone(&chrono::Local)
                        .format("%Y-%m-%d")
                        .to_string())
                    .unwrap_or_default(),
                c.author,
                crate::text::truncate(&c.subject, 60)
            )
        } else {
            "not committed yet".to_string()
        };
        out.push_str(&format!("{}  {}\n", color("1", lines), color("2", commit)));
        if c.hits.is_empty() {
            out.push_str(&format!(
                "  {}\n",
                color("2", "no Claude Code session found".into())
            ));
        }
        for (i, how) in &c.hits {
            any = true;
            let s = &sessions[*i];
            out.push_str(&format!(
                "  {}  {}  {}\n",
                color("34", s.short_id().to_string()),
                crate::text::truncate(&s.title(), 60),
                color(
                    "2",
                    format!("({how}, {})", crate::text::age(s.ended.as_deref()))
                ),
            ));
        }
    }
    if any {
        out.push_str(&color(
            "2",
            "\nRead why: ccrumbs view <id> (or ask Claude, via the ccrumbs MCP read_transcript tool). Resume: ccrumbs resume <id>\n".into(),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        assert_eq!(
            parse_target("src/a.rs:12"),
            ("src/a.rs".into(), Some((12, 12)))
        );
        assert_eq!(
            parse_target("src/a.rs:12-20"),
            ("src/a.rs".into(), Some((12, 20)))
        );
        assert_eq!(
            parse_target("src/a.rs#L3-L9"),
            ("src/a.rs".into(), Some((3, 9)))
        );
        assert_eq!(parse_target("src/a.rs"), ("src/a.rs".into(), None));
        assert_eq!(parse_target("C:\\x\\a.rs"), ("C:\\x\\a.rs".into(), None));
        assert_eq!(parse_target("a.rs:9-3").1, None);
    }

    #[test]
    fn porcelain() {
        let sha = "a".repeat(40);
        let text = format!(
            "{sha} 1 1 2\nauthor Ann\nauthor-time 1800000000\nsummary Add login (#42)\nfilename a.rs\n\tfn login() {{\n{sha} 2 2\n\t}}\n{UNCOMMITTED} 3 3 1\nauthor Not Committed Yet\nsummary Version of a.rs\n\tlet x = 1;\n"
        );
        let c = parse_porcelain(&text);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].first, c[0].last), (1, 2));
        assert_eq!(c[0].subject, "Add login (#42)");
        assert_eq!(c[0].author, "Ann");
        assert_eq!(c[0].lines, vec!["fn login() {", "}"]);
        assert!(!c[1].committed());
        let n = PR_IN_SUBJECT
            .captures(&c[0].subject)
            .and_then(|m| m.get(1).or(m.get(2)))
            .map(|m| m.as_str().to_string());
        assert_eq!(n.as_deref(), Some("42"));
    }

    #[test]
    fn finds_lines_in_json_transcripts() {
        let t = serde_json::json!({"input": {"new_string": "let s = \"quoted\\\\path\";\n"}})
            .to_string();
        assert!(wrote(&t, "let s = \"quoted\\\\path\";"));
        assert!(!wrote(&t, "let s = 2;"));
    }
}
