# Changelog

All notable changes are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- **Waiting for you.** Open sessions where Claude finished its turn, asks a
  question or shows a plan (◆), or has had a tool call pending for 30 s,
  usually a permission prompt (◇), are listed first with how long they've
  been idle. `is:waiting` filters to them.
- `ccrumbs watch`: a line and a desktop notification when an open session
  starts waiting for you, or one of your PRs starts needing you.
- `ccrumbs fix [id | #PR]` and **Alt-Enter** / `^x r`: resume a session with a
  first message that says what its PR needs (failing CI, a conflict, review
  feedback) and how to look into it. `ccrumbs resume -m "…"` resumes with any
  message.
- `ccrumbs handoff <id>` and `^x f`: a fresh session in the same directory,
  started with a brief of where the old one left off (asks, to-dos, files,
  PRs, tickets, last reply, PR news, transcript path).
- `ccrumbs blame <file[:line[-end]]>` and the MCP `blame` tool: which session
  wrote those lines, from the commits each session made, the PRs it created,
  and its edits.
- **Projects view** (Tab): projects under the folder you started in first.
  Enter shows or hides a project in the other views, Alt-Enter shows only
  it, Esc shows all again, and `^x j` limits to the selection's project. The
  choice is remembered per starting folder.
- **Kept transcripts**: ccrumbs keeps a hard link (or copy) of every
  transcript, so the ones Claude Code's cleanup deletes can still be read,
  exported and resumed (it's put back first). `"keep_transcripts": false`
  turns it off; `ccrumbs config` shows what's kept.

### Changed
- The index is rebuilt once, to record the commits each session made.

## [0.4.0] - 2026-12-10

### Fixed
- Searching for a PR (`#12`, `acme/web#12` or a pasted PR link) missed
  sessions that the PRs view shows for it: those that worked on the PR's
  branch, or that the PR body links to. Enter on a PR in the PRs view had
  the same gap. Search now uses the same links as the PRs view, and the
  session card lists those PRs too.
- Searching for a ticket missed sessions linked to it only through a PR (the
  key in the PR's title or branch), and sessions that name a key in a prompt
  when its prefix isn't trusted yet. Both are now found. Pasting a Jira or
  Linear link (`…/browse/ABC-123`, `?selectedIssue=ABC-123`,
  `linear.app/…/issue/ENG-42/…`) searches for that ticket.
- PR links from GitHub Enterprise and other hosts are understood in search.
- A session with many tickets showed them cut off with `…` on the card. The
  card now lists them all.

### Added
- `^k` and `^b` list every ticket / PR of the selection when there's more
  than one: pick with ↑↓ or 1-9, Enter opens it in the browser, `y` copies
  its link.
- The search box is a real text field: a cursor you can move with ← →, by
  word with Option/Alt or Ctrl + ← → (and `Alt-b` / `Alt-f`), to the ends with
  Cmd + ← →, Home / End or `^a` / `^e`; Shift selects, typing or pasting
  replaces the selection; Option/Alt-Backspace and `^w` delete a word,
  `Alt-d` the next one, Cmd-Backspace and `^u` delete to the start. The note
  prompt and the viewer's `/` find work the same way.

- **Waiting for you.** Open sessions where Claude finished its turn, asks a
  question or shows a plan (◆), or has had a tool call pending for 30 s,
  usually a permission prompt (◇), are listed first with how long they've
  been idle. `is:waiting` filters to them.
- `ccrumbs watch`: a line and a desktop notification when an open session
  starts waiting for you, or one of your PRs starts needing you.
- `ccrumbs fix [id | #PR]` and **Alt-Enter** / `^x r`: resume a session with a
  first message that says what its PR needs (failing CI, a conflict, review
  feedback) and how to look into it. `ccrumbs resume -m "…"` resumes with any
  message.
- `ccrumbs handoff <id>` and `^x f`: a fresh session in the same directory,
  started with a brief of where the old one left off (asks, to-dos, files,
  PRs, tickets, last reply, PR news, transcript path).
- `ccrumbs blame <file[:line[-end]]>` and the MCP `blame` tool: which session
  wrote those lines, from the commits each session made, the PRs it created,
  and its edits.
- **Projects view** (Tab): projects under the folder you started in first.
  Enter shows or hides a project in the other views, Alt-Enter shows only
  it, Esc shows all again, and `^x j` limits to the selection's project. The
  choice is remembered per starting folder.
- **Kept transcripts**: ccrumbs keeps a hard link (or copy) of every
  transcript, so the ones Claude Code's cleanup deletes can still be read,
  exported and resumed (it's put back first). `"keep_transcripts": false`
  turns it off; `ccrumbs config` shows what's kept.

### Changed
- The index is rebuilt once, to record the commits each session made.
- Because macOS terminals send `^a` / `^e` for Cmd-← / Cmd-→ and `Alt-b` /
  `Alt-f` for Option-← / Option-→, those keys now edit the search:
  - the actions menu moved from `^a` to `^x` (`F2` still works),
  - opening the editor moved from `^e` to `^l`,
  - `Alt-b`, `Alt-f` and `Alt-d` no longer stand in for `^b`, `^f` and `^d`.
- The card scrolls with Shift-↑ / Shift-↓ (← → still do while the search is
  empty). Home / End move in the search; with an empty search, or with Ctrl,
  they jump to the top / bottom of the list.

## [0.3.1] - 2026-11-20

### Fixed
- **Open now** showed sessions that were no longer open:
  - The picker worked it out only once, when it opened. It now re-checks every
    few seconds, and again right before Enter or `^o` switches to a session.
  - A `claude` started with `--resume <id>` was taken to be on that session for
    good, even after `/clear` or `/resume` moved it to another one. Each
    process is now matched to the session it writes to.

## [0.3.0] - 2026-11-20

### Fixed
- PRs view: the cursor jumped around when scrolling, because the list was
  drawn grouped by state (open, merged, closed) but the cursor moved in
  recency order.

## [0.2.0] - 2026-11-20

### Added
- **Where you left off:** Claude's open to-dos (from TodoWrite or
  TaskCreate/TaskUpdate) and the start of its last reply, in the card,
  `ccrumbs show` and the MCP `get_session` tool.
- **What needs you:** sessions whose open PR has failing CI, a merge conflict,
  requested changes, new feedback since the session, or an approval. Shown at
  the top of the picker (checked in the background via `gh`), with
  `ccrumbs needs` and `is:needs`.
- **Already-open sessions:** running `claude` processes are matched to their
  sessions and shown as *Open now*. Enter / `^o` switches to their tmux pane,
  iTerm2 or Terminal tab, kitty window or WezTerm pane instead of starting a
  second copy; `resume` and `go` take `--again`.
- **Work log:** `ccrumbs log` with `--on tuesday`, `--since 2w`, `--created`
  and `--md`; the `on:<day>` search filter.

### Changed
- A session with to-dos no longer counts as a quick one-off.
- `ccrumbs sync` updates PR rows in place instead of replacing them.
- The index is upgraded to schema 7: transcripts are read once more to pick
  up to-dos and active days.

### Fixed
- Release builds for macOS run on `macos-latest`, so tagged releases get
  published again.

## [0.1.0] - 2026-11-19

First public release, as **ccrumbs**. It is a rewrite in Rust of an earlier
Python tool called cctrail.

### Added
- Picker TUI: sessions grouped by Pinned / Here / day, with a detail card
  (facts, what happened, next step, PRs and who did what, same task, files).
  It also has Tasks and PRs views and a `?` overlay.
- Ranking by the repo and branch you're in; `ccrumbs go` continues the
  latest session there.
- PR roles detected from transcripts (`gh pr …`, `gh api …/pulls/…`, GitHub
  MCP tools, `/review N`): created, reviewed, merged, commented, worked on.
  `ccrumbs pr <n>` says when creator and reviewer were different sessions.
- Tasks: sessions grouped by branch, PR or ticket, with total cost.
- Jira and Linear ticket keys from branches, prompts and titles, with links
  set via `ccrumbs tickets set` or the `^k` prompt.
- Search filters: `#PR`, ticket keys, `p:`, `b:`, `f:`, `repo:`, `@today`,
  `@3d`…, `has:pr`, `has:note`, `is:pinned`, `is:hidden`, `ctx:>80`.
- Context-window fill, compaction count and cost per session.
- Conversation viewer (`^v`, `ccrumbs view`), Markdown export, notes, pins and
  hiding.
- Editor integration with detection and a remembered choice; resuming in a
  new tab of the terminal in use.
- AI titles and descriptions with Claude (`ccrumbs describe`).
- `ccrumbs sync` for PR titles and state from GitHub, including PRs opened
  from claude.ai sessions.
- MCP server (`ccrumbs mcp`) with `search_sessions`, `get_session`,
  `read_transcript` and `find_pr`.
- Shell integration (`shell-init`: Alt-S and `ccd`) and tab completion
  (`completions`).
- Incremental, parallel indexing into SQLite with full-text search. Sessions
  whose transcripts Claude Code deleted stay searchable.

### Migrating from cctrail
- `~/.cctrail` (index, pins, notes, settings) is copied to `~/.ccrumbs` on
  first run, and the `CCTRAIL_*` environment variables still work.

[0.4.0]: https://github.com/nikostito/ccrumbs/releases/tag/v0.4.0
[0.3.1]: https://github.com/nikostito/ccrumbs/releases/tag/v0.3.1
[0.3.0]: https://github.com/nikostito/ccrumbs/releases/tag/v0.3.0
[0.2.0]: https://github.com/nikostito/ccrumbs/releases/tag/v0.2.0
[0.1.0]: https://github.com/nikostito/ccrumbs/releases/tag/v0.1.0
