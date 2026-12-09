//! Ready-made first prompts: resuming a session to fix what its PR needs, and
//! handing a session that ran out of context over to a fresh one.

use crate::model::{PrMeta, Role, SessionRow};

/// The open PRs this session created or worked on, with their stored status.
pub fn owned_prs<'a>(s: &SessionRow, prs: &'a [PrMeta]) -> Vec<&'a PrMeta> {
    let mut out: Vec<&PrMeta> = Vec::new();
    for l in s
        .prs
        .iter()
        .filter(|l| matches!(l.role, Role::Created | Role::WorkedOn))
    {
        let repo = if l.repo.is_empty() {
            s.repo.clone().unwrap_or_default().to_lowercase()
        } else {
            l.repo.clone()
        };
        if let Some(m) = prs
            .iter()
            .find(|m| m.number == l.number && m.repo == repo && m.state.as_deref() == Some("open"))
            && !out.iter().any(|o| std::ptr::eq(*o, m))
        {
            out.push(m);
        }
    }
    out
}

/// What to tell Claude when resuming a session whose PR needs you: failing CI, a
/// conflict, review feedback, or approved and ready. None when there's nothing.
pub fn fix_prompt(s: &SessionRow, prs: &[PrMeta]) -> Option<String> {
    let ended = s.ended.as_deref().and_then(crate::text::parse_ts);
    let mut parts: Vec<String> = Vec::new();
    for m in owned_prs(s, prs) {
        let Some(st) = &m.status else { continue };
        let pr = format!("{}#{}", m.repo, m.number);
        let n = m.number;
        let r = &m.repo;
        let mut todo: Vec<String> = Vec::new();
        if st.checks == "fail" {
            todo.push(format!(
                "CI is failing. Look at the failing checks (`gh pr checks {n} -R {r}`, then `gh run view <run-id> -R {r} --log-failed`), find the cause, fix it, run the tests locally and push."
            ));
        }
        if st.mergeable == "CONFLICTING" {
            todo.push(
                "It has a merge conflict with its base branch. Bring in the latest base branch, resolve the conflicts carefully, run the tests and push."
                    .to_string(),
            );
        }
        let feedback_after = st
            .feedback_at
            .as_deref()
            .and_then(crate::text::parse_ts)
            .zip(ended)
            .is_some_and(|(f, e)| f > e);
        if st.review_decision == "CHANGES_REQUESTED" || feedback_after {
            let who = st.feedback_by.as_deref().unwrap_or("A reviewer");
            let what = if st.review_decision == "CHANGES_REQUESTED" {
                "requested changes"
            } else {
                "left new feedback"
            };
            todo.push(format!(
                "{who} {what}. Read the review and comments (`gh pr view {n} -R {r} --comments` and `gh api repos/{r}/pulls/{n}/comments`), address each point (or tell me why one shouldn't be), and push."
            ));
        }
        if todo.is_empty()
            && st.review_decision == "APPROVED"
            && st.checks != "fail"
            && st.checks != "pending"
            && st.mergeable == "MERGEABLE"
        {
            todo.push(
                "It's approved and its checks pass. Check that nothing from this session is left undone and tell me whether it's ready to merge. Don't merge it yourself."
                    .to_string(),
            );
        }
        if todo.is_empty() {
            continue;
        }
        let title = m
            .title
            .as_deref()
            .map(|t| format!(" (\"{t}\")"))
            .unwrap_or_default();
        parts.push(format!(
            "Since we last worked on it, PR {pr}{title} needs attention. {}",
            todo.join(" ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn cap(s: &str, n: usize) -> String {
    crate::text::truncate(s.trim(), n)
}

/// A brief for a fresh session that carries on where `s` left off: the goal, what
/// happened, open to-dos, files, PRs and tickets, the end of Claude's last reply,
/// and where the full transcript is.
pub fn handoff(s: &SessionRow, transcript: &str, prs: &[PrMeta]) -> String {
    let mut b = String::new();
    b.push_str(&format!(
        "We're continuing work from an earlier Claude Code session (id {}, \"{}\") that had used up most of its context. Here is where it left off.\n",
        s.short_id(),
        cap(&s.title(), 80)
    ));
    let mut place = crate::text::home_short(&s.resume_dir());
    if let Some(br) = &s.branch {
        place.push_str(&format!(", branch {br}"));
    }
    b.push_str(&format!("\nWhere: {place}\n"));
    if let Some(p) = &s.first_prompt {
        b.push_str(&format!("\nThe original ask:\n{}\n", cap(p, 700)));
    }
    if let Some(p) = s
        .last_prompt
        .as_deref()
        .filter(|p| Some(*p) != s.first_prompt.as_deref())
    {
        b.push_str(&format!("\nThe latest ask:\n{}\n", cap(p, 500)));
    }
    let desc = s.description().trim();
    if !desc.is_empty() {
        b.push_str(&format!("\nWhat happened:\n{}\n", cap(desc, 900)));
    }
    if let Some(n) = &s.note {
        b.push_str(&format!("\nMy note on it: {}\n", cap(n, 300)));
    }
    let open = s.open_todos();
    if !open.is_empty() {
        b.push_str("\nOpen to-dos:\n");
        for t in open.iter().take(15) {
            let mark = if t.status == "in_progress" {
                "in progress"
            } else {
                "to do"
            };
            b.push_str(&format!("- [{mark}] {}\n", cap(&t.text, 200)));
        }
    }
    if !s.files_edited.is_empty() {
        let shown: Vec<&str> = s.files_edited.iter().take(25).map(String::as_str).collect();
        let more = s.files_edited.len().saturating_sub(shown.len());
        b.push_str(&format!(
            "\nFiles edited: {}{}\n",
            shown.join(", "),
            if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            }
        ));
    }
    let pr_lines: Vec<String> = s
        .pr_summary()
        .into_iter()
        .map(|(l, _)| {
            let repo = if l.repo.is_empty() {
                s.repo.clone().unwrap_or_default()
            } else {
                l.repo.clone()
            };
            let m = prs.iter().find(|m| m.number == l.number && m.repo == repo);
            let mut line = format!("- {repo}#{} ({})", l.number, l.role.as_str());
            if let Some(t) = m.and_then(|m| m.title.as_deref()) {
                line.push_str(&format!(": {t}"));
            }
            if let Some(st) = m.and_then(|m| m.state.as_deref()) {
                line.push_str(&format!(" [{st}]"));
            }
            line
        })
        .collect();
    if !pr_lines.is_empty() {
        b.push_str(&format!("\nPull requests:\n{}\n", pr_lines.join("\n")));
    }
    if !s.tickets.is_empty() {
        b.push_str(&format!("\nTickets: {}\n", s.tickets.join(", ")));
    }
    if let Some(r) = s.last_reply.as_deref().filter(|r| !r.trim().is_empty()) {
        b.push_str(&format!(
            "\nThe end of your last reply:\n{}\n",
            cap(r, 1200)
        ));
    }
    if let Some(fix) = fix_prompt(s, prs) {
        b.push_str(&format!("\nNews since then:\n{fix}\n"));
    }
    b.push_str(&format!(
        "\nThe whole earlier conversation is in {transcript} (JSON lines). Don't read it all; search it for details you need (`ccrumbs view {} | grep -n …` prints it as text).\n\nFirst check the current state (git status, recent commits{}), then tell me in a few lines what you think is next and carry on.",
        s.short_id(),
        if open.is_empty() { "" } else { ", the to-dos above" }
    ));
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{PrLink, PrStatus, Todo};

    fn session() -> SessionRow {
        SessionRow {
            id: "abcd1234-0000".into(),
            cwd: Some("/w/web".into()),
            branch: Some("feat/login".into()),
            repo: Some("acme/web".into()),
            first_prompt: Some("Add a login form".into()),
            last_prompt: Some("now the tests".into()),
            ended: Some("2026-12-01T10:00:00Z".into()),
            files_edited: vec!["src/login.rs".into()],
            todos: vec![
                Todo {
                    text: "write tests".into(),
                    status: "in_progress".into(),
                },
                Todo {
                    text: "done thing".into(),
                    status: "completed".into(),
                },
            ],
            last_reply: Some("I added the form.".into()),
            prs: vec![PrLink {
                repo: String::new(),
                number: 7,
                role: Role::Created,
                ts: None,
                evidence: String::new(),
            }],
            ..Default::default()
        }
    }

    fn meta(st: PrStatus) -> PrMeta {
        PrMeta {
            repo: "acme/web".into(),
            number: 7,
            title: Some("Login form".into()),
            state: Some("open".into()),
            status: Some(st),
            ..Default::default()
        }
    }

    #[test]
    fn fix_prompt_says_what_to_do() {
        let s = session();
        let p = fix_prompt(
            &s,
            &[meta(PrStatus {
                checks: "fail".into(),
                mergeable: "CONFLICTING".into(),
                feedback_at: Some("2026-12-02T10:00:00Z".into()),
                feedback_by: Some("bob".into()),
                ..Default::default()
            })],
        )
        .unwrap();
        assert!(p.contains("acme/web#7 (\"Login form\")"), "{p}");
        assert!(p.contains("gh pr checks 7 -R acme/web"));
        assert!(p.contains("merge conflict"));
        assert!(p.contains("bob left new feedback"));
        // Old feedback and a green, unreviewed PR: nothing to say.
        let quiet = meta(PrStatus {
            checks: "pass".into(),
            mergeable: "MERGEABLE".into(),
            feedback_at: Some("2026-11-30T10:00:00Z".into()),
            ..Default::default()
        });
        assert_eq!(fix_prompt(&s, &[quiet]), None);
        let ready = meta(PrStatus {
            review_decision: "APPROVED".into(),
            checks: "pass".into(),
            mergeable: "MERGEABLE".into(),
            ..Default::default()
        });
        assert!(
            fix_prompt(&s, &[ready])
                .unwrap()
                .contains("Don't merge it yourself")
        );
    }

    #[test]
    fn handoff_carries_the_state_over() {
        let s = session();
        let b = handoff(&s, "/t/abcd.jsonl", &[]);
        for want in [
            "abcd1234",
            "branch feat/login",
            "Add a login form",
            "now the tests",
            "[in progress] write tests",
            "src/login.rs",
            "acme/web#7 (created)",
            "I added the form.",
            "/t/abcd.jsonl",
        ] {
            assert!(b.contains(want), "missing {want:?} in:\n{b}");
        }
        assert!(!b.contains("done thing"));
    }
}
