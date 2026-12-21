//! Board filters and grouping for the harnesses on a real Windows install.
//! Synthetic stores only: swarm children, blank parents, custom titles,
//! subagent rollouts, and the Windows Cowork data root.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use portal_adapters::antigravity::AntigravityAdapter;
use portal_adapters::claude_code::ClaudeCodeAdapter;
use portal_adapters::claude_cowork::ClaudeCoworkAdapter;
use portal_adapters::codex::CodexAdapter;
use portal_adapters::cursor::CursorAdapter;
use portal_adapters::grok::GrokAdapter;
use portal_core::adapter::{AgentAdapter, HostEnv, SessionLocator};
use portal_core::dto::Installation;
use portal_core::ir::Block;
use portal_core::util::paths::{file_uri_to_path, normalize_cwd};
use rusqlite::Connection;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "portal-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn touch(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, b"").unwrap();
}

fn file_uri(path: &Path) -> String {
    let text = path.display().to_string().replace('\\', "/");
    let text = if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{text}")
    };
    format!("[\"{text}\"]")
}

fn ids(
    snapshot: &[(
        portal_core::dto::ProjectRef,
        Vec<portal_core::dto::SessionSummary>,
    )],
) -> Vec<String> {
    let mut ids: Vec<_> = snapshot
        .iter()
        .flat_map(|(_, sessions)| sessions.iter().map(|session| session.native_id.clone()))
        .collect();
    ids.sort();
    ids
}

#[test]
fn antigravity_hides_swarm_children_and_keeps_blank_parents() {
    let root = scratch("agy");
    let repo = root.join("sample-app");
    std::fs::create_dir_all(repo.join(".git").join("worktrees").join("sync")).unwrap();
    let grouped = root
        .join(".gemini")
        .join("antigravity")
        .join("worktrees")
        .join("sample-app")
        .join("feature-branch");
    std::fs::create_dir_all(&grouped).unwrap();
    let gitdir = format!("gitdir: {}/.git/worktrees/sync\n", repo.display());
    std::fs::write(grouped.join(".git"), &gitdir).unwrap();
    // file:/// URIs become Windows paths. A Unix absolute path loses its
    // leading slash in that conversion, so the gitdir the adapter opens is
    // relative to the process cwd. Mirror it there.
    let mirrored = mirror_worktree_git(&grouped, &gitdir);
    let bare = root
        .join(".gemini")
        .join("antigravity")
        .join("worktrees")
        .join("uuid")
        .join("user-checkout");

    let ide = root.join("antigravity").join("conversation_summaries.db");
    let cli = root
        .join("antigravity-cli")
        .join("conversation_summaries.db");
    std::fs::create_dir_all(ide.parent().unwrap()).unwrap();
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    write_summaries(
        &ide,
        &[
            (
                "11111111-1111-4111-8111-111111111111",
                "swarm child",
                &file_uri(&root.join("worktrees").join("uuid").join("swarm-task-hash")),
                "parent-id",
                1,
            ),
            (
                "22222222-2222-4222-8222-222222222222",
                "subagent child",
                &file_uri(&root.join("worktrees").join("uuid").join("subagent-task")),
                "parent-id",
                1,
            ),
            (
                "33333333-3333-4333-8333-333333333333",
                "hidden overlap",
                &file_uri(&root.join("repo")),
                "parent-id",
                1,
            ),
            (
                "44444444-4444-4444-8444-444444444444",
                "BentoKit Issue 1301 Tracking",
                &file_uri(&root.join("bentokit")),
                "",
                0,
            ),
            (
                "55555555-5555-4555-8555-555555555555",
                "bare worktree",
                &file_uri(&bare),
                "",
                0,
            ),
            (
                "66666666-6666-4666-8666-666666666666",
                "grouped worktree",
                &file_uri(&grouped),
                "",
                0,
            ),
        ],
    );
    write_summaries(
        &cli,
        &[
            (
                "33333333-3333-4333-8333-333333333333",
                "cli says top level",
                &file_uri(&root.join("repo")),
                "",
                0,
            ),
            (
                "44444444-4444-4444-8444-444444444444",
                "cli title",
                &file_uri(&root.join("bentokit")),
                "",
                0,
            ),
            (
                "77777777-7777-4777-8777-777777777777",
                "cli probe",
                &file_uri(&root.join("tmp").join("probe")),
                "",
                0,
            ),
        ],
    );

    let conversations = root.join("antigravity").join("conversations");
    for id in [
        "11111111-1111-4111-8111-111111111111",
        "22222222-2222-4222-8222-222222222222",
        "33333333-3333-4333-8333-333333333333",
        "44444444-4444-4444-8444-444444444444",
        "55555555-5555-4555-8555-555555555555",
        "66666666-6666-4666-8666-666666666666",
    ] {
        touch(&conversations.join(format!("{id}.db")));
    }
    touch(
        &root
            .join("antigravity-cli")
            .join("conversations")
            .join("77777777-7777-4777-8777-777777777777.db"),
    );

    let snapshot = AntigravityAdapter
        .snapshot(&Installation {
            cli_path: None,
            version: None,
            store_root: root.display().to_string(),
        })
        .expect("snapshot");
    assert_eq!(
        ids(&snapshot),
        vec![
            "44444444-4444-4444-8444-444444444444".to_string(),
            "55555555-5555-4555-8555-555555555555".to_string(),
            "66666666-6666-4666-8666-666666666666".to_string(),
        ]
    );

    let titled = snapshot
        .iter()
        .flat_map(|(_, sessions)| sessions)
        .find(|session| session.native_id == "44444444-4444-4444-8444-444444444444")
        .unwrap();
    assert_eq!(
        titled.title.as_deref(),
        Some("BentoKit Issue 1301 Tracking")
    );

    let bare_session = snapshot
        .iter()
        .flat_map(|(_, sessions)| sessions)
        .find(|session| session.native_id == "55555555-5555-4555-8555-555555555555")
        .unwrap();
    assert!(bare_session
        .cwd
        .as_deref()
        .unwrap()
        .contains("user-checkout"));
    let bare_project = snapshot
        .iter()
        .find(|(_project, sessions)| {
            sessions
                .iter()
                .any(|session| session.native_id == bare_session.native_id)
        })
        .unwrap();
    assert_eq!(bare_project.0.label, "user-checkout");

    let grouped_project = snapshot
        .iter()
        .find(|(_, sessions)| {
            sessions
                .iter()
                .any(|session| session.native_id == "66666666-6666-4666-8666-666666666666")
        })
        .unwrap();
    assert_eq!(
        grouped_project.0.cwd.as_deref(),
        Some(normalize_cwd(&repo.display().to_string()).as_str())
    );
    let grouped_session = grouped_project
        .1
        .iter()
        .find(|session| session.native_id == "66666666-6666-4666-8666-666666666666")
        .unwrap();
    assert!(grouped_session
        .cwd
        .as_deref()
        .unwrap()
        .contains("feature-branch"));

    std::fs::remove_dir_all(&root).ok();
    if let Some(mirrored) = &mirrored {
        let mut current = mirrored.clone();
        loop {
            let name = current
                .file_name()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_default();
            if name.starts_with("portal-agy-") {
                let parent = current.parent().map(Path::to_path_buf);
                std::fs::remove_dir_all(&current).ok();
                if let Some(parent) = parent {
                    std::fs::remove_dir(parent).ok();
                }
                break;
            }
            if !current.pop() {
                break;
            }
        }
    }
}

/// Where `file_uri_to_path` will send `gitdir_worktree_parent` for this path.
fn mirror_worktree_git(worktree: &Path, gitdir: &str) -> Option<PathBuf> {
    let uri = file_uri(worktree);
    let inner = uri.trim_start_matches("[\"").trim_end_matches("\"]");
    let stored = file_uri_to_path(inner)?;
    let lookup = PathBuf::from(stored.replace('\\', "/"));
    let dest = if lookup.is_absolute() {
        lookup
    } else {
        std::env::current_dir().ok()?.join(lookup)
    };
    if dest == worktree {
        return None;
    }
    std::fs::create_dir_all(&dest).ok()?;
    std::fs::write(dest.join(".git"), gitdir).ok()?;
    Some(dest)
}

fn write_summaries(path: &Path, rows: &[(&str, &str, &str, &str, i64)]) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT,
            workspace_uris TEXT,
            last_modified_time INTEGER,
            step_count INTEGER,
            parent_conversation_id TEXT NOT NULL DEFAULT '',
            nesting_depth INTEGER NOT NULL DEFAULT 0
        );",
    )
    .unwrap();
    for (id, title, workspace, parent, depth) in rows {
        conn.execute(
            "INSERT INTO conversation_summaries
             (conversation_id, title, workspace_uris, last_modified_time, step_count, parent_conversation_id, nesting_depth)
             VALUES (?1, ?2, ?3, 1000, 2, ?4, ?5)",
            rusqlite::params![id, title, workspace, parent, depth],
        )
        .unwrap();
    }
}

#[test]
fn claude_code_prefers_custom_title_and_groups_worktrees() {
    let home = scratch("claude");
    let projects = home.join(".claude").join("projects");
    let main_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let work_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let custom_id = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    std::fs::create_dir_all(projects.join("P--repo")).unwrap();
    std::fs::create_dir_all(projects.join("P--repo--claude-worktrees-feat")).unwrap();
    std::fs::create_dir_all(projects.join("P--other")).unwrap();
    std::fs::write(
        projects.join("P--repo").join(format!("{main_id}.jsonl")),
        "{\"type\":\"user\",\"cwd\":\"P:/repo\",\"uuid\":\"u1\",\"message\":{\"role\":\"user\",\"content\":\"main prompt\"}}\n",
    )
    .unwrap();
    std::fs::write(
        projects
            .join("P--repo--claude-worktrees-feat")
            .join(format!("{work_id}.jsonl")),
        "{\"type\":\"user\",\"cwd\":\"P:/repo/.claude/worktrees/feat\",\"uuid\":\"u2\",\"message\":{\"role\":\"user\",\"content\":\"worktree prompt\"}}\n",
    )
    .unwrap();
    std::fs::write(
        projects.join("P--other").join(format!("{custom_id}.jsonl")),
        "{\"type\":\"user\",\"cwd\":\"P:/other\",\"uuid\":\"u3\",\"message\":{\"role\":\"user\",\"content\":\"first prompt should lose\"}}\n{\"type\":\"custom-title\",\"customTitle\":\"Shipped name\",\"sessionId\":\"cccccccc-cccc-4ccc-8ccc-cccccccccccc\"}\n",
    )
    .unwrap();

    let inst = Installation {
        cli_path: None,
        version: None,
        store_root: projects.display().to_string(),
    };
    let snapshot = ClaudeCodeAdapter.snapshot(&inst).expect("snapshot");
    assert_eq!(snapshot.len(), 2, "{snapshot:?}");
    let repo = snapshot
        .iter()
        .find(|(project, _)| project.key == "P--repo")
        .expect("parent project");
    assert_eq!(repo.1.len(), 2);
    assert_eq!(repo.0.label, "repo");
    let named = snapshot
        .iter()
        .flat_map(|(_, sessions)| sessions)
        .find(|session| session.native_id == custom_id)
        .unwrap();
    assert_eq!(named.title.as_deref(), Some("Shipped name"));

    let session = ClaudeCodeAdapter
        .read_session(
            &inst,
            &SessionLocator {
                native_id: custom_id.into(),
                store_path: None,
            },
        )
        .expect("read");
    assert_eq!(session.title.as_deref(), Some("Shipped name"));
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn codex_hides_subagent_rollouts_and_keeps_forks() {
    let root = scratch("codex");
    let repo = root.join("repo");
    let worktree = root
        .join(".codex")
        .join("worktrees")
        .join("repo")
        .join("feat");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}/.git/worktrees/feat\n", repo.display()),
    )
    .unwrap();
    let day = root.join("2026").join("07").join("01");
    std::fs::create_dir_all(&day).unwrap();
    let user = "019f0000-0000-7000-8000-000000000010";
    let fork = "019f0000-0000-7000-8000-000000000011";
    let child = "019f0000-0000-7000-8000-000000000012";
    let work = "019f0000-0000-7000-8000-000000000013";
    write_rollout(&day, user, &repo.display().to_string(), "cli", None, None);
    write_rollout(
        &day,
        fork,
        &repo.display().to_string(),
        "cli",
        Some(user),
        None,
    );
    write_rollout(
        &day,
        child,
        &repo.display().to_string(),
        "subagent",
        Some(user),
        Some("subagent"),
    );
    write_rollout(
        &day,
        work,
        &worktree.display().to_string(),
        "cli",
        None,
        None,
    );

    let snapshot = CodexAdapter
        .snapshot(&Installation {
            cli_path: None,
            version: None,
            store_root: root.display().to_string(),
        })
        .expect("snapshot");
    assert_eq!(snapshot.len(), 1);
    let mut found = ids(&snapshot);
    found.sort();
    assert_eq!(
        found,
        vec![user.to_string(), fork.to_string(), work.to_string()]
    );
    // The project path keeps the form of whichever session was seen first.
    // On Windows that is `C:\...`; the grouping key is the normalized form.
    assert_eq!(
        snapshot[0].0.cwd.as_deref().map(normalize_cwd),
        Some(normalize_cwd(&repo.display().to_string()))
    );
    std::fs::remove_dir_all(&root).ok();
}

fn write_rollout(
    day: &Path,
    id: &str,
    cwd: &str,
    source: &str,
    parent: Option<&str>,
    thread_source: Option<&str>,
) {
    let parent = parent
        .map(|value| format!(",\"parent_thread_id\":\"{value}\""))
        .unwrap_or_default();
    let thread = thread_source
        .map(|value| format!(",\"thread_source\":\"{value}\""))
        .unwrap_or_default();
    let cwd = cwd.replace('\\', "\\\\");
    std::fs::write(
        day.join(format!("rollout-2026-07-01T10-00-00-{id}.jsonl")),
        format!(
            "{{\"timestamp\":\"2026-07-01T10:00:00.000Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"{cwd}\",\"source\":\"{source}\"{thread}{parent}}}}}\n"
        ),
    )
    .unwrap();
}

#[test]
fn grok_hides_subagent_kinds_and_keeps_headless() {
    let root = scratch("grok");
    let main = "019f0000-0000-7000-8000-000000000020";
    let headless = "019f0000-0000-7000-8000-000000000021";
    let work = "019f0000-0000-7000-8000-000000000022";
    let folder = "P%3A%5Cdemo%5Capp";
    write_grok(
        &root.join(folder).join(main),
        main,
        "P:\\demo\\app",
        None,
        None,
        "main",
    );
    write_grok(
        &root.join(folder).join(headless),
        headless,
        "P:\\demo\\app",
        Some("headless"),
        None,
        "headless task",
    );
    write_grok(
        &root.join("worktree-folder").join(work),
        work,
        "C:\\Users\\dev\\.codex\\worktrees\\demo\\feat",
        Some("worktree"),
        Some("P:\\demo\\app"),
        "worktree task",
    );
    for (id, kind) in [
        ("019f0000-0000-7000-8000-000000000023", "subagent"),
        ("019f0000-0000-7000-8000-000000000024", "subagent_resume"),
        ("019f0000-0000-7000-8000-000000000025", "subagent_fork"),
    ] {
        write_grok(
            &root.join(folder).join(id),
            id,
            "P:\\demo\\app",
            Some(kind),
            None,
            kind,
        );
    }

    let snapshot = GrokAdapter
        .snapshot(&Installation {
            cli_path: None,
            version: None,
            store_root: root.display().to_string(),
        })
        .expect("snapshot");
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].0.key, folder);
    assert_eq!(snapshot[0].0.cwd.as_deref(), Some(r"P:\demo\app"));
    assert_eq!(
        ids(&snapshot),
        vec![main.to_string(), headless.to_string(), work.to_string()]
    );
    std::fs::remove_dir_all(&root).ok();
}

fn write_grok(
    dir: &Path,
    id: &str,
    cwd: &str,
    kind: Option<&str>,
    source: Option<&str>,
    title: &str,
) {
    std::fs::create_dir_all(dir).unwrap();
    let kind = kind
        .map(|value| format!(",\"session_kind\":\"{value}\""))
        .unwrap_or_default();
    let source = source
        .map(|value| {
            format!(
                ",\"source_workspace_dir\":\"{}\"",
                value.replace('\\', "\\\\")
            )
        })
        .unwrap_or_default();
    std::fs::write(
        dir.join("summary.json"),
        format!(
            "{{\"chat_format_version\":1,\"generated_title\":\"{title}\",\"info\":{{\"id\":\"{id}\",\"cwd\":\"{}\"}}{kind}{source}}}",
            cwd.replace('\\', "\\\\")
        ),
    )
    .unwrap();
}

#[test]
fn cowork_finds_store_data_and_keeps_roaming() {
    let home = scratch("cowork");
    let store = home
        .join("AppData")
        .join("Local")
        .join("Claude-Data")
        .join("claude_pzs8sxrjxfjjc");
    let roaming = home.join("AppData").join("Roaming").join("Claude");
    write_cowork(&store, "local-store", "Store session");
    write_cowork(&roaming, "local-roaming", "Roaming session");

    let env = HostEnv {
        home: home.clone(),
        path_dirs: Vec::new(),
        store_overrides: HashMap::new(),
    };
    let inst = ClaudeCoworkAdapter.detect(&env).expect("detect");
    assert!(inst.store_root.contains("Claude-Data"));
    let snapshot = ClaudeCoworkAdapter.snapshot(&inst).expect("snapshot");
    assert_eq!(
        ids(&snapshot),
        vec!["local-roaming".to_string(), "local-store".to_string()]
    );

    // A custom store is read alone, even when it sits under AppData.
    let custom = home.join("AppData").join("Local").join("Temp").join("copy");
    write_cowork(&custom, "local-custom", "Custom session");
    let inst = ClaudeCoworkAdapter
        .detect(&HostEnv {
            home: home.clone(),
            path_dirs: Vec::new(),
            store_overrides: HashMap::from([("claude-cowork".to_string(), custom)]),
        })
        .expect("custom detect");
    let snapshot = ClaudeCoworkAdapter
        .snapshot(&inst)
        .expect("custom snapshot");
    assert_eq!(ids(&snapshot), vec!["local-custom".to_string()]);

    let roaming_only = scratch("cowork-roaming");
    write_cowork(
        &roaming_only.join("AppData").join("Roaming").join("Claude"),
        "only-roaming",
        "Old location",
    );
    let inst = ClaudeCoworkAdapter
        .detect(&HostEnv {
            home: roaming_only.clone(),
            path_dirs: Vec::new(),
            store_overrides: HashMap::new(),
        })
        .expect("roaming detect");
    let snapshot = ClaudeCoworkAdapter
        .snapshot(&inst)
        .expect("roaming snapshot");
    assert_eq!(ids(&snapshot), vec!["only-roaming".to_string()]);

    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&roaming_only).ok();
}

fn write_cowork(root: &Path, id: &str, title: &str) {
    let file = root
        .join("local-agent-mode-sessions")
        .join(id)
        .join(format!("local_{id}.json"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        file,
        format!(
            "{{\"sessionId\":\"{id}\",\"title\":\"{title}\",\"cwd\":\"P:/demo\",\"createdAt\":\"2026-07-01T00:00:00Z\"}}"
        ),
    )
    .unwrap();
}

#[test]
fn cursor_reads_agent_transcripts_without_inventing_a_path() {
    let root = scratch("cursor");
    let id = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    let dir = root
        .join("C-Users-dev-demo")
        .join("agent-transcripts")
        .join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{id}.jsonl")),
        "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Fix the board\"}]}}\n{\"role\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Looking.\"},{\"type\":\"tool_use\",\"name\":\"read_file\",\"input\":{\"path\":\"board.ts\"}}]}}\n{\"type\":\"turn_ended\"}\n",
    )
    .unwrap();

    let inst = Installation {
        cli_path: None,
        version: None,
        store_root: root.display().to_string(),
    };
    let snapshot = CursorAdapter.snapshot(&inst).expect("snapshot");
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].0.key, "C-Users-dev-demo");
    assert_eq!(snapshot[0].0.cwd, None);
    assert_eq!(snapshot[0].0.label, "C-Users-dev-demo");
    assert_eq!(snapshot[0].1[0].title.as_deref(), Some("Fix the board"));

    let session = CursorAdapter
        .read_session(
            &inst,
            &SessionLocator {
                native_id: id.into(),
                store_path: None,
            },
        )
        .expect("read");
    assert!(session.workspace.cwd.is_empty());
    assert!(matches!(
        session.timeline[0].blocks[0],
        Block::Text { ref text } if text == "Fix the board"
    ));
    assert!(session.timeline[1].blocks.iter().any(|block| matches!(
        block,
        Block::ToolCall { name, .. } if name == "read_file"
    )));
    std::fs::remove_dir_all(&root).ok();
}
