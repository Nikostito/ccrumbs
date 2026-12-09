//! Projects: sessions grouped by the repository (or directory) they ran in, for the
//! Projects view, where you pick which projects the other views show.

use crate::model::SessionRow;
use crate::text::norm_path;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

pub struct Project {
    /// Git top-level directory, or the session's directory outside a repo.
    pub root: String,
    pub repo: Option<String>,
    /// Indices into the sessions, newest first.
    pub sessions: Vec<usize>,
    pub last: Option<String>,
    pub open: usize,
    pub waiting: usize,
    pub needs: usize,
    pub cost_usd: f64,
    /// Inside the directory ccrumbs was started from.
    pub under_here: bool,
}

impl Project {
    pub fn name(&self) -> &str {
        crate::text::file_name(&self.root)
    }
}

/// The git top-level directory containing `dir`, or `dir` itself when there is
/// none (or it no longer exists).
pub fn root_of(dir: &str) -> String {
    let start = Path::new(dir);
    let home = dirs::home_dir();
    let mut p = Some(start);
    while let Some(d) = p {
        if home.as_deref() == Some(d) {
            break;
        }
        if d.join(".git").exists() {
            return norm_path(&d.to_string_lossy());
        }
        p = d.parent();
    }
    norm_path(dir)
}

/// Is `path` the directory `base` or inside it?
pub fn within(path: &str, base: &str) -> bool {
    let (p, b) = (norm_path(path), norm_path(base));
    p == b || p.starts_with(&format!("{b}/")) || b == "/" || b.is_empty()
}

/// Group the sessions (newest first) into projects: those under `here` first, then
/// by latest activity. Returns the projects and each session's project.
pub fn build(sessions: &[SessionRow], here: Option<&str>) -> (Vec<Project>, Vec<usize>) {
    let mut roots: HashMap<String, String> = HashMap::new();
    let mut by_root: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Project> = Vec::new();
    let mut of = Vec::with_capacity(sessions.len());
    for (i, s) in sessions.iter().enumerate() {
        let dir = s.resume_dir();
        let root = roots
            .entry(dir.clone())
            .or_insert_with(|| root_of(&dir))
            .clone();
        let k = *by_root.entry(root.clone()).or_insert_with(|| {
            out.push(Project {
                under_here: here.is_some_and(|h| within(&root, h)),
                root: root.clone(),
                repo: None,
                sessions: vec![],
                last: None,
                open: 0,
                waiting: 0,
                needs: 0,
                cost_usd: 0.0,
            });
            out.len() - 1
        });
        let p = &mut out[k];
        p.sessions.push(i);
        if p.repo.is_none() {
            p.repo = s.repo.clone();
        }
        let ts = s.ended.clone().or_else(|| s.started.clone());
        if ts > p.last {
            p.last = ts;
        }
        p.open += s.live.is_some() as usize;
        p.waiting += s.waiting() as usize;
        p.needs += !s.needs.is_empty() as usize;
        p.cost_usd += s.cost_usd;
        of.push(k);
    }
    let mut order: Vec<usize> = (0..out.len()).collect();
    order.sort_by(|&a, &b| {
        let (pa, pb) = (&out[a], &out[b]);
        pb.under_here
            .cmp(&pa.under_here)
            .then_with(|| pb.last.cmp(&pa.last))
            .then_with(|| pa.root.cmp(&pb.root))
    });
    let mut new_pos = vec![0; out.len()];
    for (n, &old) in order.iter().enumerate() {
        new_pos[old] = n;
    }
    let mut slots: Vec<Option<Project>> = out.into_iter().map(Some).collect();
    let projects = order.iter().map(|&o| slots[o].take().unwrap()).collect();
    let of = of.into_iter().map(|k| new_pos[k]).collect();
    (projects, of)
}

// ── The chosen projects, remembered per directory ccrumbs is started from ─────

fn file() -> std::path::PathBuf {
    crate::config::data_dir().join("projects.json")
}

fn load_all() -> BTreeMap<String, BTreeSet<String>> {
    std::fs::read_to_string(file())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// The projects chosen last time ccrumbs ran in `here`.
pub fn chosen(here: &str) -> BTreeSet<String> {
    load_all().remove(&norm_path(here)).unwrap_or_default()
}

pub fn remember(here: &str, roots: &BTreeSet<String>) {
    let mut all = load_all();
    if roots.is_empty() {
        all.remove(&norm_path(here));
    } else {
        all.insert(norm_path(here), roots.clone());
    }
    if let Ok(t) = serde_json::to_string_pretty(&all) {
        let _ = std::fs::create_dir_all(crate::config::data_dir());
        let _ = std::fs::write(file(), t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(cwd: &str, ended: &str) -> SessionRow {
        SessionRow {
            cwd: Some(cwd.into()),
            ended: Some(ended.into()),
            ..Default::default()
        }
    }

    #[test]
    fn groups_by_repository_and_puts_here_first() {
        let tmp = std::env::temp_dir().join(format!("ccrumbs-projects-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        for d in ["docs/p1/.git", "docs/p1/src", "docs/p2", "other/p3/.git"] {
            std::fs::create_dir_all(tmp.join(d)).unwrap();
        }
        let t = |p: &str| norm_path(&tmp.join(p).to_string_lossy());
        let sessions = vec![
            session(&t("other/p3"), "2026-03-05T00:00:00Z"),
            session(&t("docs/p1/src"), "2026-03-04T00:00:00Z"),
            session(&t("docs/p2"), "2026-03-03T00:00:00Z"),
            session(&t("docs/p1"), "2026-03-02T00:00:00Z"),
        ];
        let (projects, of) = build(&sessions, Some(&t("docs")));
        let names: Vec<&str> = projects.iter().map(|p| p.name()).collect();
        assert_eq!(names, ["p1", "p2", "p3"]);
        assert_eq!(
            projects[0].sessions,
            [1, 3],
            "a subdirectory belongs to its repo"
        );
        assert!(projects[0].under_here && !projects[2].under_here);
        assert_eq!(of, [2, 0, 1, 0]);
        assert!(within(&t("docs/p1"), &t("docs")));
        assert!(!within(&t("docs2"), &t("docs")));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
