# Changelog

All notable changes to Agent Portal are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.3] - 2026-12-21

### Added
- **Images** travel with a session between Claude Code and Codex, in messages
  and in tool results, and show up in the session viewer. Agents that can only
  store text get a label in place of each image.
- **BentoKit Core** sessions can be read, and migrated to when the installed
  CLI supports session imports. See `docs/bentokit-core-migrations.md`.
- **ChatGPT conversations** can be imported from selected export files.
- **Separate models for naming and handoff briefs**, each from Ollama or any
  OpenAI-compatible server, with a connection check in Settings.
- **Cursor** agent transcripts (read-only). Sessions under
  `~/.cursor/projects/<slug>/agent-transcripts` are listed and opened.
  The project slug is not turned back into a path. ACP sessions are not read.

### Changed
- Claude Code sessions are written with a **native compaction boundary**. A long
  session resumes from its last checkpoint and keeps the full history on file.
- The migration wizard shows how many tokens the target will load next to the
  size of the full transcript, and what was changed or left behind.
- MCP session previews describe images instead of sending their data.

### Fixed
- Codex sessions with encrypted compaction summaries, tool outputs that belong
  to no call, or forked rollout files can be migrated. An unreadable summary is
  rebuilt from the transcript.
- Claude Code history from before a compaction is no longer lost when reading.
- Migrating to Codex no longer rolls back because of failed tool calls or
  replies made of several texts.
- **Antigravity** swarm and subagent worktree conversations stay off the board.
  A blank `parent_conversation_id` (the column default) is not a parent, so
  top-level IDE conversations that also appear in the CLI summaries database
  are listed again. CLI-only probe conversations stay off the board. A real
  worktree under `antigravity/worktrees/<repo>/<name>` stays visible and groups
  with its repository only when that parent can be read from the worktree's
  gitdir.
- **OpenCode 2.2–2.3** sessions in `session_v2` / `session_message` are listed
  and read. OpenCode 1.x `session` / `message` / `part` databases still work.
  Child sessions (`parent_id`) stay hidden.
- **Claude Cowork** on Windows finds the Store app data under
  `%LOCALAPPDATA%\Claude-Data\claude_<id>\` as well as the older
  `%APPDATA%\Claude` location.
- **Claude Code** titles set by the user (`custom-title`) win over generated
  ones. Sessions checked out under `<repo>/.claude/worktrees/<name>`
  group with the parent repository.
- **Codex** rollouts with `thread_source=subagent` are hidden. Other rollouts,
  including ones that only record a parent thread id, stay listed.
- **Grok Build** sessions whose `session_kind` is `subagent`,
  `subagent_resume`, or `subagent_fork` are hidden. Headless sessions stay
  listed. A `worktree` session groups with `source_workspace_dir` when that
  parent is present.

### Security
- Updated dependencies, including Tauri 2.13, Angular 22.3 and the bundled
  SQLite, which resolves the known vulnerabilities in the previous versions.

## [0.2.2] - 2026-08-20

### Added
- **Session viewer** for long transcripts: find-in-session (`Ctrl+F` / `/`),
  a jump rail, and a window over the **latest** turns so a 2k-turn thread
  stays usable. **Chat** mode shows user prompts plus the last assistant
  reply in each sequence; **Work** keeps every prose turn; **Tools** expands
  tool calls. Antigravity tool steps decode as real tool calls.
- **Single-instance GUI** — a second launch focuses the existing window instead of
  starting another process (avoids dual WormDB/MCP ownership).
- **Global session search** — `Ctrl/⌘K` palette and `search_sessions` IPC:
  - **Metadata** across all agents (title, project, path, model, id).
  - **FTS content** via progressive `search.db` indexer (transcript text).
  - **WormDB sidecar** lifecycle on loopback (HNSW-capable backend ready;
    `mem_*` semantic indexing waits on embedder configuration).
  Design: `docs/global-session-search.md` (rev5, sidecar-first).
- **Local MCP (HTTP, primary)** — in-process on `127.0.0.1:17432/mcp` while the
  app runs; same board/FTS/WormDB as the UI. Settings toggle + optional bearer.
  Headless `portal-mcp` stdio remains for CI. See `docs/mcp.md`.

### Fixed
- **Claude → Grok native migration** works on Grok Build 1.0.x, which removed
  `grok import`. The adapter now writes a resumeable Grok store
  (`summary.json` + `chat_history.jsonl`, validated against 1.0.5). Older
  CLIs that still ship `import` keep using the official importer.
- **Windows WormDB sidecar** no longer crashes on clean machines (`0xC0000005`).
  Ship a **baseline-CPU** `wormdb.exe` (vendored via `scripts/vendor-wormdb.ps1`
  with `zig build -Doptimize=ReleaseSmall -Dcpu=baseline`), bind the sidecar to
  **127.0.0.1**, use a writable data-dir cwd, and capture sidecar stderr under
  the app data `wormdb/` folder for diagnostics.

### Installers
Download the installer for your platform from the GitHub Release assets
(macOS universal DMG, Windows MSI/NSIS, Linux AppImage/deb/rpm).

## [0.2.1] - 2026-07-18

### Fixed
- **Session naming** no longer re-names live sessions every pass as size/mtime
  churns — that previously looped the most recent session and pinned the fast
  cadence with a permanent “1 queued” feel.
- Empty or content-less sessions get a local fallback title instead of staying
  pending forever after a silent model failure.
- The board keeps showing the last generated title while a session is still
  being written; Activity treats live titles as current so coverage does not
  thrash.

### Installers
Download the installer for your platform from the GitHub Release assets
(macOS universal DMG, Windows MSI/NSIS, Linux AppImage/deb/rpm).

## [0.2.0] - 2026-07-17

Broader multi-agent coverage, faster ways to jump into a project, and a first
pass at usage insight across your local agent fleet.

### Added

#### Agents
- **Factory Droid** adapter (`droid` / `~/.factory/sessions`) — read sessions,
  resume, open project, and accept brief-mode migrations.
- **Pi** adapter (`pi` / `~/.pi/agent/sessions`) — read sessions, resume, open
  project, and accept brief-mode migrations.
- **Junie** (JetBrains) adapter (`junie` / `~/.junie/sessions`) — read from the
  event stream + index, resume, open project, and accept brief-mode migrations.

#### Board & launch
- **Open with agent** on a selected project folder — starts an interactive
  session in that workspace without a handoff prompt
  (`open_project_command` on adapters).
- **Terminal shell preference** in Settings (Auto, PowerShell 7, Windows
  PowerShell, cmd, bash, zsh, fish) for agent launches from the board and
  migration wizard.

#### Insights
- **Usage** page — local session/migration activity, rough token estimates, and
  agent breakdowns (no cloud upload).
- Richer **Activity** page layout for migrations and background session
  naming.

### Notes
- New agents are **read + resume + brief-target** in this release. Native
  write (full session conversion into the agent’s store) is intentionally
  deferred until each format has a stable import path.
- Junie transcripts are reconstructed from UI event blocks, so intermediate
  assistant prose may be incomplete compared with Claude/Codex JSONL.
- Recent **Grok Build** CLIs removed `grok import`. Native Claude→Grok
  migration fails closed with a clear error (brief mode still works);
  older CLIs that still ship `import` keep working.

### Installers
Download the installer for your platform from the GitHub Release assets
(macOS universal DMG, Windows MSI/NSIS, Linux AppImage/deb/rpm).

## [0.1.3] - 2026-07-17

### Added
- **Grok Build** adapter with native migration from Claude Code via
  `grok import`, plus brief-mode as a target for other sources.
- Compact idle-agent board rail so unused lanes take less space.

### Installers
Download the installer for your platform from the GitHub Release assets.

## [0.1.2] - 2026-07-15

### Added
- macOS **signing and notarization** for release disk images.
- Community health files (code of conduct, contributing, security).

### Fixed
- Release workflow only publishes on `v*` tag pushes (not manual
  `workflow_dispatch` dry runs).

### Installers
Download the installer for your platform from the GitHub Release assets.

## [0.1.1] - 2026-07-11

### Added
- Initial public installer set for macOS, Windows, and Linux.
- One-line install script for macOS/Linux.

### Installers
Download the installer for your platform from the GitHub Release assets.

[Unreleased]: https://github.com/igorls/agent-portal/compare/v0.2.3...HEAD
[0.2.3]: https://github.com/igorls/agent-portal/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/igorls/agent-portal/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/igorls/agent-portal/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/igorls/agent-portal/compare/v0.1.3...v0.2.0
[0.1.3]: https://github.com/igorls/agent-portal/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/igorls/agent-portal/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/igorls/agent-portal/releases/tag/v0.1.1
