//! Fixture-driven reader tests: real store layouts -> CanonicalSession.

use std::path::PathBuf;

use portal_core::adapter::{AgentAdapter, SessionLocator};
use portal_core::dto::Installation;
use portal_core::ir::{Block, Fidelity, LossCode, Role};

use portal_adapters::claude_code::ClaudeCodeAdapter;
use portal_adapters::codex::CodexAdapter;

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(rel)
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("portal-read-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    dir
}

fn install(store_root: PathBuf) -> Installation {
    Installation {
        cli_path: None,
        version: None,
        store_root: store_root.display().to_string(),
    }
}

#[test]
fn claude_fixture_reads_to_valid_ir() {
    let adapter = ClaudeCodeAdapter;
    let inst = install(fixture("claude-code/v2.1/store"));
    let session = adapter
        .read_session(
            &inst,
            &SessionLocator {
                native_id: "11111111-1111-1111-1111-111111111111".into(),
                store_path: None,
            },
        )
        .expect("read fixture");

    assert!(session.validate().is_empty(), "{:?}", session.validate());
    assert_eq!(session.title.as_deref(), Some("Demo app REST API"));
    assert_eq!(session.workspace.cwd, "P:\\demo-app");
    assert_eq!(session.workspace.cwd_normalized, "p:/demo-app");
    assert_eq!(session.workspace.git_branch.as_deref(), Some("main"));
    assert_eq!(session.identity.agent_version.as_deref(), Some("2.1.206"));
    assert_eq!(session.fidelity, Fidelity::Full);

    // Active chain: user, assistant(tool), user(result), assistant, system. The
    // abandoned fork record must NOT be in the timeline.
    assert_eq!(session.timeline.len(), 5);
    assert!(session.timeline.iter().all(|t| t
        .blocks
        .iter()
        .all(|b| !matches!(b, Block::Text { text } if text.contains("abandoned")))));

    // Roles and block mapping.
    assert_eq!(session.timeline[0].role, Role::User);
    let assistant = &session.timeline[1];
    assert_eq!(assistant.role, Role::Assistant);
    assert_eq!(assistant.model.as_deref(), Some("claude-fable-5"));
    assert!(matches!(assistant.blocks[0], Block::Thinking { .. }));
    assert!(matches!(assistant.blocks[2], Block::ToolCall { .. }));
    assert!(matches!(
        session.timeline[2].blocks[0],
        Block::ToolResult { .. }
    ));

    // Usage summed from assistant records.
    assert!(session.usage.known);
    assert_eq!(session.usage.input_tokens, 320);
    assert_eq!(session.usage.output_tokens, 75);

    // Losses: abandoned branch + unknown record type.
    assert!(session
        .losses
        .iter()
        .any(|l| l.code == LossCode::AbandonedBranch));
    assert!(session
        .losses
        .iter()
        .any(|l| l.code == LossCode::UnknownRecord && l.detail.contains("wormhole-experimental")));

    // No unanswered tool calls in this fixture.
    assert!(session.unanswered_tool_calls().is_empty());
}

#[test]
fn codex_fixture_reads_to_valid_ir() {
    let adapter = CodexAdapter;
    let inst = install(fixture("codex/v0.143/store"));
    let session = adapter
        .read_session(
            &inst,
            &SessionLocator {
                native_id: "019f0000-0000-7000-8000-000000000001".into(),
                store_path: None,
            },
        )
        .expect("read fixture");

    assert!(session.validate().is_empty(), "{:?}", session.validate());
    assert_eq!(session.workspace.cwd, "P:\\demo-app");
    assert_eq!(session.identity.agent_version.as_deref(), Some("0.143.0"));
    // The index name, as Codex shows it, wins over the first message.
    assert_eq!(session.title.as_deref(), Some("Fix failing tests"));

    // user msg, reasoning, function_call, function_call_output, assistant msg.
    assert_eq!(session.timeline.len(), 5);
    assert_eq!(session.timeline[0].role, Role::User);
    assert!(matches!(
        &session.timeline[1].blocks[0],
        Block::Thinking {
            encrypted: true,
            ..
        }
    ));
    let Block::ToolCall {
        call_id,
        name,
        arguments,
    } = &session.timeline[2].blocks[0]
    else {
        panic!("expected tool call");
    };
    assert_eq!(call_id, "call_1");
    assert_eq!(name, "shell_command");
    assert_eq!(arguments["command"], "pytest -q");
    let Block::ToolResult {
        call_id, is_error, ..
    } = &session.timeline[3].blocks[0]
    else {
        panic!("expected tool result");
    };
    assert_eq!(call_id, "call_1");
    assert!(!is_error);

    // Assistant model came from turn_context.
    let assistant = session
        .timeline
        .iter()
        .find(|t| {
            t.role == Role::Assistant && t.blocks.iter().any(|b| matches!(b, Block::Text { .. }))
        })
        .unwrap();
    assert_eq!(assistant.model.as_deref(), Some("gpt-5.5"));

    // Usage from token_count event.
    assert!(session.usage.known);
    assert_eq!(session.usage.input_tokens, 5000);
    assert_eq!(session.usage.output_tokens, 250);

    // Encrypted reasoning surfaced as a loss.
    assert!(session
        .losses
        .iter()
        .any(|l| l.code == LossCode::EncryptedReasoning));
}

/// Claude can keep a few messages across a compaction by re-parenting them
/// behind the boundary, and `logicalParentUuid` then names one of those. The
/// history in front of the boundary must still be found.
#[test]
fn claude_history_before_a_boundary_survives_reparented_messages() {
    let dir = temp_dir("boundary");
    let project = dir.join("P--demo-app");
    std::fs::create_dir_all(&project).unwrap();
    let id = "22222222-2222-2222-2222-222222222222";
    let message = |uuid: &str, parent: Option<&str>, role: &str, text: &str| {
        serde_json::json!({ "type": role, "uuid": uuid, "parentUuid": parent, "sessionId": id,
            "cwd": "P:\\demo-app", "timestamp": "2026-07-01T10:00:00.000Z",
            "message": { "role": role, "content": text } })
    };
    let mut summary = message("s", Some("b"), "user", "Summary so far");
    summary["isCompactSummary"] = true.into();
    let records = [
        message("a", None, "user", "First request"),
        message("k", Some("s"), "assistant", "Kept reply"),
        serde_json::json!({ "type": "system", "subtype": "compact_boundary", "uuid": "b",
            "parentUuid": null, "logicalParentUuid": "k", "sessionId": id,
            "timestamp": "2026-07-01T10:01:00.000Z", "content": "Conversation compacted" }),
        summary,
        message("z", Some("k"), "user", "Next request"),
    ];
    let lines: Vec<String> = records.iter().map(|r| r.to_string()).collect();
    std::fs::write(project.join(format!("{id}.jsonl")), lines.join("\n")).unwrap();

    let session = ClaudeCodeAdapter
        .read_session(
            &install(dir.clone()),
            &SessionLocator {
                native_id: id.into(),
                store_path: None,
            },
        )
        .unwrap();
    std::fs::remove_dir_all(&dir).ok();
    let all = format!("{:?}", session.timeline);
    for text in [
        "First request",
        "Kept reply",
        "Summary so far",
        "Next request",
    ] {
        assert!(all.contains(text), "{text} missing from {all}");
    }
}

/// Forked rollouts are named `rollout-<time>-<id>_<other id>.jsonl`.
#[test]
fn codex_forked_rollout_is_found_by_id() {
    let dir = temp_dir("fork");
    let day = dir.join("2026").join("07").join("01");
    std::fs::create_dir_all(&day).unwrap();
    let id = "01a00000-0000-7000-8000-000000000001";
    let meta = serde_json::json!({ "timestamp": "2026-07-01T10:00:00.000Z", "type": "session_meta",
        "payload": { "id": id, "cwd": "P:\\demo-app", "timestamp": "2026-07-01T10:00:00.000Z" } });
    let user = serde_json::json!({ "timestamp": "2026-07-01T10:00:01.000Z", "type": "response_item",
        "payload": { "type": "message", "role": "user",
            "content": [{ "type": "input_text", "text": "Forked request" }] } });
    std::fs::write(
        day.join(format!(
            "rollout-2026-07-01T10-00-00-{id}_01a00000-0000-7000-8000-000000000002.jsonl"
        )),
        format!("{meta}\n{user}\n"),
    )
    .unwrap();

    let session = CodexAdapter
        .read_session(
            &install(dir.clone()),
            &SessionLocator {
                native_id: id.into(),
                store_path: None,
            },
        )
        .unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert!(format!("{:?}", session.timeline).contains("Forked request"));
}

/// A reply made of several texts must come back from Codex as several texts, or
/// read-back verification rejects the migration.
#[test]
fn codex_keeps_separate_texts_of_one_message_apart() {
    let dir = temp_dir("texts");
    let source = install(fixture("claude-code/v2.1/store"));
    let mut session = ClaudeCodeAdapter
        .read_session(
            &source,
            &SessionLocator {
                native_id: "11111111-1111-1111-1111-111111111111".into(),
                store_path: None,
            },
        )
        .unwrap();
    let reply = session
        .timeline
        .iter_mut()
        .rev()
        .find(|t| t.role == Role::Assistant)
        .unwrap();
    reply.blocks = ["First part", "Second part"]
        .map(|text| Block::Text { text: text.into() })
        .to_vec();
    let target = install(dir.clone());
    let written = CodexAdapter
        .write_session(&target, &session, &Default::default())
        .unwrap();
    let back = CodexAdapter
        .read_session(
            &target,
            &SessionLocator {
                native_id: written.native_id,
                store_path: None,
            },
        )
        .unwrap();
    std::fs::remove_dir_all(&dir).ok();
    let report = portal_core::migration::verify::compare(&session, &back);
    assert!(report.diffs.is_empty(), "{:?}", report.diffs);
}
