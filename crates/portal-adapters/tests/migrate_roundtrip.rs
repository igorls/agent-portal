//! End-to-end (file-level) migration tests exercised through the engine:
//! read → IR → write into a temp store → read-back → verify. Covers both
//! directions, a full A→B→A round-trip, and undo.

use std::path::PathBuf;
use std::sync::Arc;

use portal_core::adapter::{AgentAdapter, SessionLocator};
use portal_core::dto::Installation;
use portal_core::ir::LossCode;
use portal_core::migration::engine::{self, BriefConfig};
use portal_core::migration::ledger::Ledger;
use portal_core::migration::types::{MigrationKind, VerifyGrade};

use portal_adapters::claude_code::{claude_slug, ClaudeCodeAdapter};
use portal_adapters::codex::CodexAdapter;
use portal_adapters::grok::GrokAdapter;
use uuid::Uuid;

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(rel)
}

fn temp_dir(tag: &str) -> PathBuf {
    // Unique-ish per test without Date/rand (unavailable): tag + line.
    std::env::temp_dir().join(format!("portal-mig-{tag}-{}", std::process::id()))
}

fn claude() -> Arc<dyn AgentAdapter> {
    Arc::new(ClaudeCodeAdapter)
}
fn codex() -> Arc<dyn AgentAdapter> {
    Arc::new(CodexAdapter)
}
fn grok() -> Arc<dyn AgentAdapter> {
    Arc::new(GrokAdapter)
}

fn install(store_root: PathBuf, version: &str) -> Installation {
    Installation {
        cli_path: None,
        version: Some(version.to_string()),
        store_root: store_root.display().to_string(),
    }
}

/// Fresh empty Codex store rooted at <tmp>/codex-home/sessions (so the title
/// index lands in codex-home, as on a real machine).
fn empty_codex(tmp: &std::path::Path) -> Installation {
    let sessions = tmp.join("codex-home").join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    install(sessions, "codex-cli 0.143.0")
}

fn empty_claude(tmp: &std::path::Path) -> Installation {
    let root = tmp.join("claude-home").join("projects");
    std::fs::create_dir_all(&root).unwrap();
    install(root, "2.1.206 (Claude Code)")
}

#[test]
fn claude_to_codex_verifies_exact() {
    let tmp = temp_dir("c2x");
    std::fs::remove_dir_all(&tmp).ok();
    let source = install(fixture("claude-code/v2.1/store"), "2.1.206 (Claude Code)");
    let target = empty_codex(&tmp);

    let planned = engine::plan_native(
        &claude(),
        &source,
        &codex(),
        &target,
        &SessionLocator {
            native_id: "11111111-1111-1111-1111-111111111111".into(),
            store_path: None,
        },
    )
    .expect("plan");
    assert!(planned
        .report
        .predicted_losses
        .iter()
        .any(|l| l.code == LossCode::ThinkingDropped));

    let ledger = Ledger::new(tmp.join("appdata"));
    let result = engine::execute(&planned, &codex(), &target, &ledger).expect("execute");
    assert_eq!(
        result.verify.as_ref().unwrap().grade,
        VerifyGrade::Exact,
        "{:?}",
        result.verify.as_ref().unwrap().diffs
    );
    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn codex_to_claude_verifies_exact_and_regroups() {
    let tmp = temp_dir("x2c");
    std::fs::remove_dir_all(&tmp).ok();
    let source = install(fixture("codex/v0.143/store"), "codex-cli 0.143.0");
    let target = empty_claude(&tmp);

    let planned = engine::plan_native(
        &codex(),
        &source,
        &claude(),
        &target,
        &SessionLocator {
            native_id: "019f0000-0000-7000-8000-000000000001".into(),
            store_path: None,
        },
    )
    .expect("plan");

    // Codex reasoning is encrypted → surfaces as a loss on read; the Claude
    // writer additionally drops thinking on write.
    assert!(planned
        .report
        .predicted_losses
        .iter()
        .any(|l| l.code == LossCode::ThinkingDropped));

    let ledger = Ledger::new(tmp.join("appdata"));
    let result = engine::execute(&planned, &claude(), &target, &ledger).expect("execute");
    assert_eq!(
        result.verify.as_ref().unwrap().grade,
        VerifyGrade::Exact,
        "{:?}",
        result.verify.as_ref().unwrap().diffs
    );

    // The written Claude session must itself parse to a valid IR: the flat
    // Codex stream was regrouped into Anthropic shape with coherent tool
    // pairing (no orphan tool_result, no unanswered tool_use).
    let written = claude()
        .read_session(
            &target,
            &SessionLocator {
                native_id: result.target_native_id.clone(),
                store_path: Some(result.target_path.clone().into()),
            },
        )
        .expect("read written claude");
    assert!(written.validate().is_empty(), "{:?}", written.validate());
    assert!(written.unanswered_tool_calls().is_empty());

    // Tool ids were reminted to Claude's toolu_ shape.
    let has_toolu = written.timeline.iter().any(|t| {
        t.blocks.iter().any(|b| {
            matches!(b, portal_core::ir::Block::ToolCall { call_id, .. } if call_id.starts_with("toolu_"))
        })
    });
    assert!(has_toolu, "tool ids should be reminted to toolu_ form");

    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn claude_round_trips_through_codex_and_back() {
    let tmp = temp_dir("rt");
    std::fs::remove_dir_all(&tmp).ok();
    let claude_source = install(fixture("claude-code/v2.1/store"), "2.1.206 (Claude Code)");
    let codex_mid = empty_codex(&tmp);
    let claude_back = empty_claude(&tmp);
    let ledger = Ledger::new(tmp.join("appdata"));

    // A → B
    let p1 = engine::plan_native(
        &claude(),
        &claude_source,
        &codex(),
        &codex_mid,
        &SessionLocator {
            native_id: "11111111-1111-1111-1111-111111111111".into(),
            store_path: None,
        },
    )
    .expect("plan A→B");
    let r1 = engine::execute(&p1, &codex(), &codex_mid, &ledger).expect("exec A→B");
    assert_eq!(r1.verify.as_ref().unwrap().grade, VerifyGrade::Exact);

    // B → A' (from the freshly written Codex session)
    let p2 = engine::plan_native(
        &codex(),
        &codex_mid,
        &claude(),
        &claude_back,
        &SessionLocator {
            native_id: r1.target_native_id.clone(),
            store_path: Some(r1.target_path.clone().into()),
        },
    )
    .expect("plan B→A'");
    let r2 = engine::execute(&p2, &claude(), &claude_back, &ledger).expect("exec B→A'");
    assert_eq!(
        r2.verify.as_ref().unwrap().grade,
        VerifyGrade::Exact,
        "{:?}",
        r2.verify.as_ref().unwrap().diffs
    );

    // The twice-migrated session still carries the original conversation text.
    let final_session = claude()
        .read_session(
            &claude_back,
            &SessionLocator {
                native_id: r2.target_native_id.clone(),
                store_path: Some(r2.target_path.clone().into()),
            },
        )
        .expect("read final");
    let all_text: String = final_session
        .timeline
        .iter()
        .flat_map(|t| &t.blocks)
        .filter_map(|b| match b {
            portal_core::ir::Block::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        all_text.contains("REST API"),
        "lost original user text: {all_text}"
    );
    assert!(
        all_text.contains("scaffolded"),
        "lost assistant reply: {all_text}"
    );

    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn undo_removes_written_artifacts_and_guards_changed_files() {
    let tmp = temp_dir("undo");
    std::fs::remove_dir_all(&tmp).ok();
    let source = install(fixture("claude-code/v2.1/store"), "2.1.206 (Claude Code)");
    let target = empty_codex(&tmp);
    let ledger = Ledger::new(tmp.join("appdata"));

    let planned = engine::plan_native(
        &claude(),
        &source,
        &codex(),
        &target,
        &SessionLocator {
            native_id: "11111111-1111-1111-1111-111111111111".into(),
            store_path: None,
        },
    )
    .unwrap();
    let result = engine::execute(&planned, &codex(), &target, &ledger).unwrap();
    let target_path = PathBuf::from(&result.target_path);
    assert!(target_path.is_file());

    // Change guard: if the agent "continued" the session (the rollout file
    // changed), undo leaves that file alone.
    let entry = ledger.get(&result.migration_id).unwrap().unwrap();
    std::fs::write(&target_path, b"the agent continued this session\n").unwrap();
    let guarded = engine::undo(&entry, &ledger, false).unwrap();
    assert!(
        target_path.is_file(),
        "guarded undo must not delete a changed file"
    );
    assert!(
        guarded.skipped.iter().any(|s| s.contains("changed")),
        "changed rollout should be skipped: {:?}",
        guarded.skipped
    );

    // Forced undo removes it.
    let forced = engine::undo(&entry, &ledger, true).unwrap();
    assert!(!target_path.is_file(), "forced undo should remove the file");
    assert!(forced
        .removed
        .iter()
        .any(|r| r.contains(&result.target_native_id)));

    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn brief_mode_writes_handoff_into_workspace_and_ledgers() {
    let tmp = temp_dir("brief");
    std::fs::remove_dir_all(&tmp).ok();
    // A real workspace directory the brief can be written into.
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_str = workspace.display().to_string();

    // A Claude store holding one session whose cwd IS that workspace.
    let store = tmp.join("claude").join("projects");
    let slug = claude_slug(&workspace_str);
    let session_dir = store.join(&slug);
    std::fs::create_dir_all(&session_dir).unwrap();
    let sid = "22222222-2222-2222-2222-222222222222";
    let jsonl = format!(
        "{u}\n{a}\n",
        u = serde_json::json!({
            "type": "user", "uuid": "u1", "parentUuid": null, "isMeta": false,
            "timestamp": "2026-07-01T10:00:00.000Z", "cwd": workspace_str,
            "sessionId": sid, "version": "2.1.206", "gitBranch": "main",
            "message": { "role": "user", "content": "Refactor the payment module" }
        }),
        a = serde_json::json!({
            "type": "assistant", "uuid": "a1", "parentUuid": "u1",
            "timestamp": "2026-07-01T10:00:05.000Z", "cwd": workspace_str,
            "sessionId": sid, "version": "2.1.206", "gitBranch": "main",
            "message": { "role": "assistant", "model": "claude-fable-5",
                "content": [{ "type": "text", "text": "Refactor complete; next split the invoice service." }] }
        }),
    );
    std::fs::write(session_dir.join(format!("{sid}.jsonl")), jsonl).unwrap();

    let source = install(store, "2.1.206 (Claude Code)");
    // Codex target: brief mode only needs new_session_command (no store write).
    let target = install(tmp.join("codex").join("sessions"), "codex-cli 0.143.0");

    let planned = engine::plan(
        &claude(),
        &source,
        &codex(),
        &target,
        &SessionLocator {
            native_id: sid.to_string(),
            store_path: None,
        },
        MigrationKind::Brief,
        &BriefConfig::default(), // deterministic (no Ollama in CI)
    )
    .expect("plan brief");

    assert_eq!(planned.report.kind, MigrationKind::Brief);
    let preview = planned
        .report
        .brief_preview
        .as_ref()
        .expect("brief preview");
    assert!(preview.contains("Refactor the payment module"));
    assert!(!planned.report.brief_enhanced);

    let ledger = Ledger::new(tmp.join("appdata"));
    let result = engine::execute(&planned, &codex(), &target, &ledger).expect("execute brief");

    // Handoff written into the workspace, no native verify.
    assert_eq!(result.kind, MigrationKind::Brief);
    assert!(result.verify.is_none());
    let doc = workspace.join(".agent-portal").join("handoff-22222222.md");
    assert!(
        doc.is_file(),
        "handoff doc should exist at {}",
        doc.display()
    );
    let body = std::fs::read_to_string(&doc).unwrap();
    assert!(body.contains("# Handoff"));
    assert!(body.contains("Refactor the payment module"));

    // Launch is a fresh session seeded to read the handoff.
    assert_eq!(result.resume_command.program, "codex");
    assert!(result.resume_command.args[0].contains(".agent-portal/handoff-22222222.md"));

    // A .gitignore keeps the scratch out of the user's repo.
    assert!(workspace.join(".agent-portal").join(".gitignore").is_file());

    // Ledgered and undoable.
    let entry = ledger.get(&result.migration_id).unwrap().unwrap();
    let undo = engine::undo(&entry, &ledger, false).unwrap();
    assert!(!doc.is_file(), "undo should remove the handoff doc");
    assert!(undo.skipped.is_empty());

    std::fs::remove_dir_all(&tmp).ok();
}

/// Grok brief target remains available for all sources.
#[test]
fn brief_mode_to_grok_build_writes_handoff_and_launch_command() {
    let tmp = temp_dir("brief-grok");
    std::fs::remove_dir_all(&tmp).ok();
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_str = workspace.display().to_string();

    let store = tmp.join("claude").join("projects");
    let slug = claude_slug(&workspace_str);
    let session_dir = store.join(&slug);
    std::fs::create_dir_all(&session_dir).unwrap();
    let sid = "33333333-3333-3333-3333-333333333333";
    let jsonl = format!(
        "{u}\n{a}\n",
        u = serde_json::json!({
            "type": "user", "uuid": "u1", "parentUuid": null, "isMeta": false,
            "timestamp": "2026-07-01T10:00:00.000Z", "cwd": workspace_str,
            "sessionId": sid, "version": "2.1.206", "gitBranch": "main",
            "message": { "role": "user", "content": "Implement Grok brief migration" }
        }),
        a = serde_json::json!({
            "type": "assistant", "uuid": "a1", "parentUuid": "u1",
            "timestamp": "2026-07-01T10:00:05.000Z", "cwd": workspace_str,
            "sessionId": sid, "version": "2.1.206", "gitBranch": "main",
            "message": { "role": "assistant", "model": "claude-fable-5",
                "content": [{ "type": "text", "text": "Wire launch_new and new_session_command." }] }
        }),
    );
    std::fs::write(session_dir.join(format!("{sid}.jsonl")), jsonl).unwrap();

    let source = install(store, "2.1.206 (Claude Code)");
    let target = install(tmp.join("grok").join("sessions"), "grok 0.2.93");

    let planned = engine::plan(
        &claude(),
        &source,
        &grok(),
        &target,
        &SessionLocator {
            native_id: sid.to_string(),
            store_path: None,
        },
        MigrationKind::Brief,
        &BriefConfig::default(),
    )
    .expect("plan brief → grok");

    assert_eq!(planned.report.kind, MigrationKind::Brief);
    assert!(planned
        .report
        .brief_preview
        .as_ref()
        .is_some_and(|p| p.contains("Implement Grok brief migration")));
    assert!(planned.report.resume_preview.contains("grok"));

    let ledger = Ledger::new(tmp.join("appdata"));
    let result =
        engine::execute(&planned, &grok(), &target, &ledger).expect("execute brief → grok");

    assert_eq!(result.kind, MigrationKind::Brief);
    assert_eq!(result.target_agent, "grok-build");
    assert!(result.verify.is_none());

    let doc = workspace.join(".agent-portal").join("handoff-33333333.md");
    assert!(doc.is_file(), "handoff doc missing at {}", doc.display());
    let body = std::fs::read_to_string(&doc).unwrap();
    assert!(body.contains("Implement Grok brief migration"));

    assert_eq!(result.resume_command.program, "grok");
    assert_eq!(result.resume_command.args[0], "--cwd");
    assert_eq!(result.resume_command.args[1], workspace_str);
    assert!(
        result.resume_command.args[2].contains(".agent-portal/handoff-33333333.md"),
        "launch prompt should point at handoff: {:?}",
        result.resume_command.args
    );

    std::fs::remove_dir_all(&tmp).ok();
}

/// Claude Code → Grok Build native import.
/// Uses `grok import` when the CLI still has it; otherwise synthesizes a
/// Grok 1.0+ resumeable store (summary.json + chat_history.jsonl).
#[test]
fn claude_to_grok_native_import_via_cli() {
    let tmp = temp_dir("c2g-native");
    std::fs::remove_dir_all(&tmp).ok();
    let workspace = tmp.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_str = workspace.display().to_string();

    // Claude store with a linear transcript (no abandoned forks) so text-stream
    // verify matches what `grok import` materializes.
    let store = tmp.join("claude").join("projects");
    let slug = claude_slug(&workspace_str);
    let session_dir = store.join(&slug);
    std::fs::create_dir_all(&session_dir).unwrap();
    let sid = "44444444-4444-4444-4444-444444444444";
    let jsonl = format!(
        "{u}\n{a}\n{t}\n{a2}\n",
        u = serde_json::json!({
            "type": "user", "uuid": "u1", "parentUuid": null, "isMeta": false,
            "timestamp": "2026-07-01T10:00:00.000Z", "cwd": workspace_str,
            "sessionId": sid, "version": "2.1.206", "gitBranch": "main",
            "message": { "role": "user", "content": [
                { "type": "text", "text": "Scaffold the Grok native importer" },
                { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": PNG } }
            ] }
        }),
        a = serde_json::json!({
            "type": "assistant", "uuid": "a1", "parentUuid": "u1",
            "timestamp": "2026-07-01T10:00:05.000Z", "cwd": workspace_str,
            "sessionId": sid, "version": "2.1.206", "gitBranch": "main",
            "message": { "role": "assistant", "model": "claude-fable-5",
                "content": [
                    { "type": "text", "text": "Reading the adapter module." },
                    { "type": "tool_use", "id": "toolu_01", "name": "Read",
                      "input": { "file_path": format!("{workspace_str}/mod.rs") } }
                ] }
        }),
        t = serde_json::json!({
            "type": "user", "uuid": "u2", "parentUuid": "a1", "isMeta": false,
            "timestamp": "2026-07-01T10:00:06.000Z", "cwd": workspace_str,
            "sessionId": sid, "version": "2.1.206", "gitBranch": "main",
            "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "toolu_01",
                  "content": "pub struct GrokAdapter;", "is_error": false }
            ] }
        }),
        a2 = serde_json::json!({
            "type": "assistant", "uuid": "a2", "parentUuid": "u2",
            "timestamp": "2026-07-01T10:00:09.000Z", "cwd": workspace_str,
            "sessionId": sid, "version": "2.1.206", "gitBranch": "main",
            "message": { "role": "assistant", "model": "claude-fable-5",
                "content": [{ "type": "text", "text": "Importer wired to grok import." }] }
        }),
    );
    let jsonl_path = session_dir.join(format!("{sid}.jsonl"));
    std::fs::write(&jsonl_path, jsonl).unwrap();

    let source = install(store, "2.1.206 (Claude Code)");
    let grok_home = tmp.join("grok-home");
    std::fs::create_dir_all(grok_home.join("sessions")).unwrap();
    // Leave cli_path empty so this test always exercises store synthesis
    // (the Grok 1.0+ path). `grok import` is covered only when a real CLI
    // that still has the subcommand is on PATH and a caller sets cli_path.
    let target = Installation {
        cli_path: None,
        version: Some("grok 1.0.5".into()),
        store_root: grok_home.join("sessions").display().to_string(),
    };

    let planned = engine::plan_native(
        &claude(),
        &source,
        &grok(),
        &target,
        &SessionLocator {
            native_id: sid.to_string(),
            store_path: Some(jsonl_path.clone()),
        },
    )
    .expect("plan native → grok");

    assert_eq!(planned.report.kind, MigrationKind::Native);
    assert_eq!(planned.report.target_agent, "grok-build");
    // Grok can't store images: they arrive as labels, and the user is told.
    assert!(planned
        .report
        .predicted_losses
        .iter()
        .any(|l| l.code == LossCode::ImagesOmitted));

    let ledger = Ledger::new(tmp.join("appdata"));
    let result =
        engine::execute(&planned, &grok(), &target, &ledger).expect("execute native → grok");

    assert_eq!(result.kind, MigrationKind::Native);
    assert_eq!(result.target_agent, "grok-build");
    assert_ne!(result.target_native_id, sid);
    assert_eq!(
        Uuid::parse_str(&result.target_native_id)
            .expect("Grok target id is a UUID")
            .get_version_num(),
        7
    );
    let verify = result.verify.expect("verify report");
    assert!(
        matches!(verify.grade, VerifyGrade::Exact | VerifyGrade::Equivalent),
        "unexpected verify: {:?}",
        verify
    );
    assert_eq!(result.resume_command.program, "grok");
    assert!(result.resume_command.args.contains(&"--resume".into()));
    assert!(result
        .resume_command
        .args
        .contains(&result.target_native_id));
    assert!(result.resume_command.args.contains(&workspace_str));

    // Session lives under the real (Windows) workspace key, not the import rewrite.
    let session_dir = PathBuf::from(&result.target_path);
    assert!(
        session_dir.join("chat_history.jsonl").is_file(),
        "missing chat_history under {}",
        session_dir.display()
    );
    let history = std::fs::read_to_string(session_dir.join("chat_history.jsonl")).unwrap();
    assert!(!history.contains(PNG) && history.contains("image"));
    let summary: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(session_dir.join("summary.json")).unwrap())
            .unwrap();
    assert_eq!(
        summary["info"]["cwd"].as_str(),
        Some(workspace_str.as_str())
    );
    assert_eq!(summary["session_kind"].as_str(), Some("claude_import"));

    // Codecs / other sources cannot native-write to Grok.
    assert!(!grok().accepts_native_from("codex"));

    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn undo_restores_a_preexisting_index_and_removes_the_rollout() {
    let tmp = temp_dir("undo-idx");
    std::fs::remove_dir_all(&tmp).ok();
    let source = install(fixture("claude-code/v2.1/store"), "2.1.206 (Claude Code)");
    let target = empty_codex(&tmp);

    // Seed a pre-existing Codex title index (the real-machine case: migration
    // APPENDS to it, so undo must restore the backup rather than delete it).
    let index_path = PathBuf::from(&target.store_root)
        .parent()
        .unwrap()
        .join("session_index.jsonl");
    let original_index =
        "{\"id\":\"pre-existing\",\"thread_name\":\"kept\",\"updated_at\":\"2026-07-01T00:00:00Z\"}\n";
    std::fs::write(&index_path, original_index).unwrap();

    let ledger = Ledger::new(tmp.join("appdata"));
    let planned = engine::plan_native(
        &claude(),
        &source,
        &codex(),
        &target,
        &SessionLocator {
            native_id: "11111111-1111-1111-1111-111111111111".into(),
            store_path: None,
        },
    )
    .unwrap();
    let result = engine::execute(&planned, &codex(), &target, &ledger).unwrap();
    assert!(PathBuf::from(&result.target_path).is_file());
    assert!(std::fs::read_to_string(&index_path)
        .unwrap()
        .contains(&result.target_native_id));

    let entry = ledger.get(&result.migration_id).unwrap().unwrap();
    let report = engine::undo(&entry, &ledger, false).unwrap();

    assert!(
        !PathBuf::from(&result.target_path).is_file(),
        "rollout should be removed"
    );
    assert_eq!(
        std::fs::read_to_string(&index_path).unwrap(),
        original_index,
        "index must be restored to its pre-migration content"
    );
    assert!(
        report.skipped.is_empty(),
        "nothing should be skipped: {:?}",
        report.skipped
    );
    assert_eq!(
        report.removed.len(),
        2,
        "rollout + index restore: {:?}",
        report.removed
    );

    std::fs::remove_dir_all(&tmp).ok();
}

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// A long visual Codex session in miniature: injected instructions, a user
/// message with an image, an encrypted compaction, image-bearing tool output,
/// a failed script, and ambient browser state logged as an uncalled output.
fn compacted_codex_store(tmp: &std::path::Path, id: &str) -> Installation {
    use serde_json::json;
    let inst = empty_codex(tmp);
    let item = |payload: serde_json::Value| {
        json!({
            "timestamp": "2026-07-01T10:00:00.000Z", "type": "response_item", "payload": payload,
        })
    };
    let image =
        json!({ "type": "input_image", "image_url": format!("data:image/png;base64,{PNG}") });
    let exec = |call: &str, input: &str| {
        item(json!({ "type": "custom_tool_call", "name": "exec", "call_id": call, "input": input }))
    };
    let lines = [
        json!({ "timestamp": "2026-07-01T10:00:00.000Z", "type": "session_meta",
                "payload": { "id": id, "cwd": "P:\\demo-app", "cli_version": "0.200.0" } }),
        item(
            json!({ "type": "message", "id": "m0", "role": "user", "content": [
            { "type": "input_text", "text": "# AGENTS.md instructions for P:\\demo-app\nbe nice" },
            { "type": "input_text", "text": "<environment_context>x</environment_context>" } ] }),
        ),
        item(
            json!({ "type": "message", "id": "m1", "role": "user", "content": [
            { "type": "input_text", "text": "Match this drawing" },
            { "type": "input_text", "text": "<image name=[Image #1] path=\"P:\\ref.png\">" }, image ] }),
        ),
        exec("c1", "early()"),
        item(
            json!({ "type": "custom_tool_call_output", "call_id": "c1", "output": [
            { "type": "input_text", "text": "Script completed" }, image ] }),
        ),
        json!({ "timestamp": "2026-07-01T10:01:00.000Z", "type": "event_msg", "payload": {
            "type": "item_completed",
            "item": { "type": "FileChange", "changes": { "P:\\demo-app\\a.py": { "type": "update" } } } } }),
        item(
            json!({ "type": "message", "id": "m2", "role": "assistant", "content": [
            { "type": "output_text",
              "text": "First pass done.\n\n<oai-mem-citation>\nx\n</oai-mem-citation>" } ] }),
        ),
        json!({ "timestamp": "2026-07-01T10:02:00.000Z", "type": "compacted", "payload": {
            "message": "", "replacement_history": [ { "type": "compaction", "encrypted_content": "gAAA" } ] } }),
        exec("c2", "look()"),
        item(
            json!({ "type": "custom_tool_call_output", "call_id": "c2", "output": [
            { "type": "input_text", "text": "Script completed" }, image ] }),
        ),
        item(
            json!({ "type": "function_call_output", "name": "browser_tabs", "output": "ambient" }),
        ),
        exec("c3", "boom()"),
        item(
            json!({ "type": "custom_tool_call_output", "call_id": "c3", "output": [
            { "type": "input_text", "text": "Script failed\nboom" } ] }),
        ),
        item(
            json!({ "type": "message", "id": "m3", "role": "assistant", "content": [
            { "type": "output_text", "text": "All matched." } ] }),
        ),
    ];
    let dir = PathBuf::from(&inst.store_root).join("2026/07/01");
    std::fs::create_dir_all(&dir).unwrap();
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(
        dir.join(format!("rollout-2026-07-01T10-00-00-{id}.jsonl")),
        body,
    )
    .unwrap();
    std::fs::write(
        PathBuf::from(&inst.store_root)
            .parent()
            .unwrap()
            .join("session_index.jsonl"),
        format!(
            "{}\n",
            json!({ "id": id, "thread_name": "Vectorize the drawing" })
        ),
    )
    .unwrap();
    inst
}

#[test]
fn compacted_visual_codex_session_resumes_in_claude_from_a_readable_checkpoint() {
    let tmp = temp_dir("x2c-compacted");
    std::fs::remove_dir_all(&tmp).ok();
    let id = "019f0000-0000-7000-8000-00000000c0de";
    let source = compacted_codex_store(&tmp, id);
    let target = empty_claude(&tmp);

    let planned = engine::plan_native(
        &codex(),
        &source,
        &claude(),
        &target,
        &SessionLocator {
            native_id: id.into(),
            store_path: None,
        },
    )
    .expect("ambient outputs must not block the migration");
    assert_eq!(
        planned.report.source_title.as_deref(),
        Some("Vectorize the drawing")
    );
    assert!(planned.report.estimated_tokens < planned.report.original_estimated_tokens * 10);

    let ledger = Ledger::new(tmp.join("data"));
    let result = engine::execute(&planned, &claude(), &target, &ledger).expect("execute");
    assert_eq!(result.verify.unwrap().grade, VerifyGrade::Exact);

    let written = std::fs::read_to_string(&result.target_path).unwrap();
    let records: Vec<serde_json::Value> = written
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let at = records
        .iter()
        .position(|r| r["subtype"] == "compact_boundary")
        .expect("native compaction boundary");
    assert!(records[at]["parentUuid"].is_null());
    assert_eq!(records[at]["logicalParentUuid"], records[at - 1]["uuid"]);

    // Claude loads from the boundary: the summary, the user's image, the tail.
    let summary = &records[at + 1];
    assert_eq!(summary["isCompactSummary"], true);
    let text = summary["message"]["content"].as_str().unwrap();
    assert!(text.contains("Match this drawing") && text.contains("First pass done."));
    assert!(text.contains("a.py"));
    assert!(!text.contains("AGENTS.md") && !text.contains("oai-mem-citation"));
    assert!(records[at + 2].to_string().contains(PNG));

    // Images: gone before the boundary, real image blocks after it.
    assert!(!records[..at].iter().any(|r| r.to_string().contains(PNG)));
    let result_with = |marker: &str| {
        records[at..]
            .iter()
            .flat_map(|r| r["message"]["content"].as_array().into_iter().flatten())
            .find(|b| b["type"] == "tool_result" && b["content"].to_string().contains(marker))
            .unwrap()
            .clone()
    };
    assert_eq!(
        result_with("Script completed")["content"][1]["type"],
        "image"
    );
    assert_eq!(result_with("Script failed")["is_error"], true);
    assert!(!written.contains("ambient"));

    // Title and the closing note for the model.
    assert_eq!(records.last().unwrap()["aiTitle"], "Vectorize the drawing");
    let note = &records[records.len() - 2];
    assert_eq!(note["isMeta"], true);
    assert!(note["message"]["content"]
        .as_str()
        .unwrap()
        .contains("exec"));

    // And back: Codex can't resume from the boundary, so it gets the live part
    // only, images included.
    let back = engine::plan_native(
        &claude(),
        &target,
        &codex(),
        &empty_codex(&tmp.join("back")),
        &SessionLocator {
            native_id: result.target_native_id.clone(),
            store_path: None,
        },
    )
    .expect("plan back");
    assert!(back
        .report
        .predicted_losses
        .iter()
        .any(|l| l.code == LossCode::CompactedHistory));
    let back_target = empty_codex(&tmp.join("back"));
    let returned = engine::execute(&back, &codex(), &back_target, &ledger).expect("execute back");
    assert_eq!(returned.verify.unwrap().grade, VerifyGrade::Exact);
    let rollout = std::fs::read_to_string(&returned.target_path).unwrap();
    assert!(rollout.contains("input_image") && !rollout.contains("early()"));

    std::fs::remove_dir_all(&tmp).ok();
}
