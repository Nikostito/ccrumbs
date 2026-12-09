//! Keep every transcript, even after Claude Code deletes it.
//!
//! Claude Code removes transcripts older than `cleanupPeriodDays` (30 days by
//! default). While indexing, ccrumbs keeps a second link to each transcript in
//! `~/.ccrumbs/transcripts/<project>/<id>.jsonl`. A hard link costs no disk space
//! while the original exists and sees every line Claude appends; when Claude Code
//! deletes the original, the data stays. Where hard links aren't possible (another
//! disk), it's a copy, refreshed when the transcript changes.
//!
//! A kept session can be read as usual, and resuming it first puts the transcript
//! back where Claude Code looks for it.

use crate::model::SessionRow;
use anyhow::{Context as _, Result};
use rayon::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};

pub fn dir() -> PathBuf {
    crate::config::data_dir().join("transcripts")
}

/// Where the kept copy of `id` from `project_dir` lives, under `root`.
fn kept_in(root: &Path, project_dir: &str, id: &str) -> PathBuf {
    root.join(project_dir).join(format!("{id}.jsonl"))
}

pub fn kept_of(s: &SessionRow) -> PathBuf {
    kept_in(&dir(), &s.project_dir, &s.id)
}

/// Is `b` the same file as `a` (a hard link), or an up-to-date copy of it?
fn up_to_date(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if a.dev() == b.dev() && a.ino() == b.ino() {
            return true;
        }
    }
    a.len() == b.len()
        && match (a.modified(), b.modified()) {
            (Ok(x), Ok(y)) => y >= x,
            _ => false,
        }
}

/// Make `to` a hard link to `from`, or else a copy. Replaces what was at `to`.
fn link_or_copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    // Link to a temporary name first, so a failure never loses the old copy.
    let tmp = to.with_extension("jsonl.tmp");
    let _ = fs::remove_file(&tmp);
    if fs::hard_link(from, &tmp).is_err() {
        fs::copy(from, &tmp).with_context(|| format!("copying {}", from.display()))?;
    }
    fs::rename(&tmp, to)?;
    Ok(())
}

/// Keep `path` (a transcript under the projects folder, relative name
/// `<project_dir>/<file>`) and its subagent transcripts. Returns whether anything
/// was linked or copied.
fn keep_one(root: &Path, path: &Path, project_dir: &str, subagents: &[PathBuf]) -> bool {
    let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
        return false;
    };
    let base = root.join(project_dir);
    let mut pairs = vec![(path.to_path_buf(), base.join(format!("{stem}.jsonl")))];
    for sp in subagents {
        if let Some(name) = sp.file_name() {
            pairs.push((sp.clone(), base.join(&stem).join("subagents").join(name)));
        }
    }
    let mut changed = false;
    for (from, to) in pairs {
        let Ok(a) = fs::metadata(&from) else { continue };
        if fs::metadata(&to).is_ok_and(|b| up_to_date(&a, &b)) {
            continue;
        }
        changed |= link_or_copy(&from, &to).is_ok();
    }
    changed
}

/// Bring the kept copies up to date with the transcripts on disk. Returns how
/// many were linked or copied.
pub fn sync(found: &[crate::index::Found]) -> usize {
    let root = dir();
    found
        .par_iter()
        .filter(|f| keep_one(&root, &f.path, &f.project_dir, &f.subagents))
        .count()
}

/// The transcript to read: the original, or the kept copy once it's gone.
pub fn readable(s: &SessionRow) -> String {
    readable_in(&dir(), s)
}

fn readable_in(root: &Path, s: &SessionRow) -> String {
    if s.missing || !Path::new(&s.path).exists() {
        let k = kept_in(root, &s.project_dir, &s.id);
        if k.exists() {
            return k.to_string_lossy().into_owned();
        }
    }
    s.path.clone()
}

/// Put a deleted transcript back where Claude Code looks for it, so it can be
/// resumed. Returns true when it was restored; does nothing when it's still there.
pub fn restore(s: &SessionRow) -> Result<bool> {
    restore_in(&dir(), s)
}

fn restore_in(root: &Path, s: &SessionRow) -> Result<bool> {
    let orig = Path::new(&s.path);
    if orig.exists() || s.path.is_empty() {
        return Ok(false);
    }
    let kept = kept_in(root, &s.project_dir, &s.id);
    if !kept.exists() {
        anyhow::bail!("the transcript was deleted by Claude Code and no copy was kept");
    }
    link_or_copy(&kept, orig)
        .with_context(|| format!("putting the transcript back at {}", orig.display()))?;
    let subs = kept.with_extension("").join("subagents");
    if let Ok(entries) = fs::read_dir(&subs) {
        for e in entries.flatten() {
            let to = orig
                .with_extension("")
                .join("subagents")
                .join(e.file_name());
            if !to.exists() {
                let _ = link_or_copy(&e.path(), &to);
            }
        }
    }
    Ok(true)
}

/// Total size of the kept copies whose original is gone, in bytes.
pub fn orphan_bytes(sessions: &[SessionRow]) -> u64 {
    sessions
        .iter()
        .filter(|s| s.missing && s.kept)
        .filter_map(|s| fs::metadata(kept_of(s)).ok())
        .map(|m| m.len())
        .sum()
}

/// Claude Code's `cleanupPeriodDays` from `~/.claude/settings.json` (30 when unset).
pub fn claude_cleanup_days() -> u64 {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".claude")));
    base.and_then(|b| fs::read_to_string(b.join("settings.json")).ok())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("cleanupPeriodDays").and_then(|d| d.as_u64()))
        .unwrap_or(30)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_and_restores_a_deleted_transcript() {
        let root = std::env::temp_dir().join(format!("ccrumbs-keep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let projects = root.join("projects/-w-app");
        fs::create_dir_all(&projects).unwrap();
        let t = projects.join("abcd.jsonl");
        fs::write(&t, "{\"a\":1}\n").unwrap();
        let keep = root.join("kept");
        assert!(keep_one(&keep, &t, "-w-app", &[]));
        assert!(!keep_one(&keep, &t, "-w-app", &[]), "already kept");
        // Claude appends: a hard link sees it, a copy is refreshed.
        let mut f = fs::OpenOptions::new().append(true).open(&t).unwrap();
        std::io::Write::write_all(&mut f, b"{\"b\":2}\n").unwrap();
        drop(f);
        keep_one(&keep, &t, "-w-app", &[]);
        let kept = kept_in(&keep, "-w-app", "abcd");
        assert_eq!(fs::read_to_string(&kept).unwrap().lines().count(), 2);
        // Claude Code deletes it; ccrumbs reads and restores the kept copy.
        fs::remove_file(&t).unwrap();
        let s = SessionRow {
            id: "abcd".into(),
            path: t.to_string_lossy().into(),
            project_dir: "-w-app".into(),
            missing: true,
            kept: true,
            ..Default::default()
        };
        assert_eq!(readable_in(&keep, &s), kept.to_string_lossy());
        assert!(restore_in(&keep, &s).unwrap());
        assert_eq!(fs::read_to_string(&t).unwrap().lines().count(), 2);
        assert!(!restore_in(&keep, &s).unwrap());
        let _ = fs::remove_dir_all(&root);
    }
}
