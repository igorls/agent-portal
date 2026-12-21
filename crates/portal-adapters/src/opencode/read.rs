//! OpenCode SQLite -> IR.

use std::collections::HashMap;

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::Connection;
use serde_json::{json, Value};

use portal_core::dto::{ProjectRef, SessionSummary};
use portal_core::error::{PortalError, Result};
use portal_core::ir::{
    Block, CanonicalSession, Fidelity, LossCode, LossNote, Role, SessionIdentity, TokenUsage, Turn,
    UsageTotals, Workspace, IR_VERSION,
};
use portal_core::util::paths::{label_from_cwd, normalize_cwd, project_workspace};

use super::ID;

fn ms_to_dt(ms: i64) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(ms).single()
}

fn map_err(e: rusqlite::Error) -> PortalError {
    PortalError::Other(format!("opencode query: {e}"))
}

/// Enumerate top-level (non-subagent), non-archived sessions grouped by
/// project. OpenCode 1.x stores them in `session` / `message` / `part`.
/// OpenCode 2.2+ stores them in `session_v2` / `session_message` and leaves
/// the 1.x tables in place, so a database can hold both.
pub fn snapshot(conn: &Connection) -> Result<Vec<(ProjectRef, Vec<SessionSummary>)>> {
    let has_v1 = table_exists(conn, "session")?;
    let has_v2 = table_exists(conn, "session_v2")?;
    if !has_v1 && !has_v2 {
        return Err(PortalError::Other(
            "opencode db has neither session nor session_v2".into(),
        ));
    }

    let mut rows = Vec::new();
    if has_v1 {
        rows.extend(load_v1(conn)?);
    }
    if has_v2 {
        let seen: std::collections::HashSet<String> =
            rows.iter().map(|row| row.0.clone()).collect();
        for row in load_v2(conn)? {
            if !seen.contains(&row.0) {
                rows.push(row);
            }
        }
    }

    let now_ms = Utc::now().timestamp_millis();
    let mut by_project: HashMap<String, (ProjectRef, Vec<SessionSummary>)> = HashMap::new();
    for (id, directory, title, model_json, created, updated, msg_count) in rows {
        let model = model_json.as_deref().and_then(model_id);
        let updated_ms = updated.unwrap_or(0);
        let project_cwd = project_workspace(&directory);
        let key = normalize_cwd(&project_cwd);
        let summary = SessionSummary {
            agent_id: ID.to_string(),
            native_id: id,
            project_key: key.clone(),
            title: title.filter(|t| !t.is_empty()),
            cwd: Some(directory.clone()),
            git_branch: None,
            model,
            created_at: created.and_then(ms_to_dt),
            updated_at: updated.and_then(ms_to_dt),
            message_count: Some(msg_count as u32),
            message_count_exact: true,
            size_bytes: 0,
            store_path: String::new(),
            maybe_live: (now_ms - updated_ms) < 120_000 && updated_ms > 0,
        };

        let entry = by_project.entry(key.clone()).or_insert_with(|| {
            (
                ProjectRef {
                    key,
                    cwd: Some(project_cwd.clone()),
                    label: label_from_cwd(&project_cwd),
                },
                Vec::new(),
            )
        });
        entry.1.push(summary);
    }

    Ok(by_project.into_values().collect())
}

type Listed = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    i64,
);

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let found: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |row| row.get(0),
        )
        .ok();
    Ok(found.is_some())
}

fn load_v1(conn: &Connection) -> Result<Vec<Listed>> {
    let mut stmt = conn
        .prepare(
            "SELECT s.id, s.directory, s.title, s.model, s.time_created, s.time_updated,
                    (SELECT COUNT(*) FROM message m WHERE m.session_id = s.id) AS msg_count
             FROM session s
             WHERE s.parent_id IS NULL AND s.time_archived IS NULL",
        )
        .map_err(map_err)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .map_err(map_err)?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(map_err)
}

fn load_v2(conn: &Connection) -> Result<Vec<Listed>> {
    let mut stmt = conn
        .prepare(
            "SELECT s.id, s.directory, s.title, s.model, s.time_created, s.time_updated,
                    (SELECT COUNT(*) FROM session_message m WHERE m.session_id = s.id) AS msg_count
             FROM session_v2 s
             WHERE (s.parent_id IS NULL OR s.parent_id = '') AND s.time_archived IS NULL",
        )
        .map_err(map_err)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .map_err(map_err)?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(map_err)
}

pub fn read_session(conn: &Connection, session_id: &str) -> Result<CanonicalSession> {
    if table_exists(conn, "session_v2")? && row_exists(conn, "session_v2", session_id)? {
        return read_session_v2(conn, session_id);
    }
    read_session_v1(conn, session_id)
}

fn row_exists(conn: &Connection, table: &str, id: &str) -> Result<bool> {
    let sql = match table {
        "session_v2" => "SELECT 1 FROM session_v2 WHERE id = ?1",
        "session" => "SELECT 1 FROM session WHERE id = ?1",
        _ => return Ok(false),
    };
    Ok(conn.query_row(sql, [id], |_| Ok(())).is_ok())
}

fn read_session_v1(conn: &Connection, session_id: &str) -> Result<CanonicalSession> {
    // Session-level facts.
    let (directory, title, version, agent_version) = conn
        .query_row(
            "SELECT directory, title, version FROM session WHERE id = ?1",
            [session_id],
            |r| {
                let directory: String = r.get(0)?;
                let title: Option<String> = r.get(1)?;
                let version: Option<String> = r.get(2)?;
                Ok((directory, title, version.clone(), version))
            },
        )
        .map_err(|_| PortalError::Other(format!("opencode session {session_id} not found")))?;
    let _ = version;

    // Messages in order, each with its parts.
    let mut msg_stmt = conn
        .prepare(
            "SELECT id, time_created, data FROM message WHERE session_id = ?1 ORDER BY time_created ASC, id ASC",
        )
        .map_err(map_err)?;
    let messages = msg_stmt
        .query_map([session_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(map_err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(map_err)?;

    let mut part_stmt = conn
        .prepare("SELECT data FROM part WHERE message_id = ?1 ORDER BY time_created ASC, id ASC")
        .map_err(map_err)?;

    let mut timeline = Vec::new();
    let mut totals = UsageTotals::default();
    let mut reasoning_count = 0usize;
    let mut unknown_parts: HashMap<String, usize> = HashMap::new();

    for (msg_id, msg_created, msg_data) in messages {
        let data: Value = serde_json::from_str(&msg_data).unwrap_or(Value::Null);
        let role = match data["role"].as_str() {
            Some("assistant") => Role::Assistant,
            Some("user") => Role::User,
            _ => Role::System,
        };
        let model = data["modelID"].as_str().map(str::to_string);
        let usage = data.get("tokens").map(|t| TokenUsage {
            input_tokens: t["input"].as_u64().unwrap_or(0),
            output_tokens: t["output"].as_u64().unwrap_or(0),
            cache_read_tokens: t["cache"]["read"].as_u64().unwrap_or(0),
            cache_write_tokens: t["cache"]["write"].as_u64().unwrap_or(0),
        });
        if let Some(u) = &usage {
            totals.input_tokens += u.input_tokens;
            totals.output_tokens += u.output_tokens;
            totals.known = true;
        }

        let mut blocks = Vec::new();
        let parts = part_stmt
            .query_map([&msg_id], |r| r.get::<_, String>(0))
            .map_err(map_err)?;
        for part in parts {
            let part: String = part.map_err(map_err)?;
            let pv: Value = match serde_json::from_str(&part) {
                Ok(v) => v,
                Err(_) => continue,
            };
            match pv["type"].as_str() {
                Some("text") => {
                    if let Some(text) = pv["text"].as_str() {
                        if !text.trim().is_empty() {
                            blocks.push(Block::Text {
                                text: text.to_string(),
                            });
                        }
                    }
                }
                Some("reasoning") => {
                    reasoning_count += 1;
                    blocks.push(Block::Thinking {
                        text: pv["text"].as_str().unwrap_or("").to_string(),
                        encrypted: false,
                    });
                }
                Some("tool") => {
                    // One part = a call and its result together.
                    let call_id = pv["callID"].as_str().unwrap_or("").to_string();
                    let name = pv["tool"].as_str().unwrap_or("").to_string();
                    let state = &pv["state"];
                    blocks.push(Block::ToolCall {
                        call_id: call_id.clone(),
                        name,
                        arguments: state["input"].clone(),
                    });
                    let status = state["status"].as_str().unwrap_or("");
                    // Only completed/errored tools carry a result; a pending
                    // one (interrupted) yields just the call.
                    if !state["output"].is_null() || status == "completed" || status == "error" {
                        blocks.push(Block::ToolResult {
                            call_id,
                            output: state["output"].clone(),
                            is_error: status == "error",
                        });
                    }
                }
                Some(other) => {
                    // step-start / step-finish / patch / snapshot / file — kept
                    // as meta so nothing is silently dropped.
                    *unknown_parts.entry(other.to_string()).or_default() += 1;
                    blocks.push(Block::Meta {
                        source_kind: format!("opencode/{other}"),
                        raw: pv,
                    });
                }
                None => {}
            }
        }

        if blocks.is_empty() {
            continue;
        }
        timeline.push(Turn {
            id: msg_id,
            parent_id: data["parentID"].as_str().map(str::to_string),
            role,
            timestamp: msg_created.and_then(ms_to_dt),
            model,
            is_meta: false,
            blocks,
            usage,
            raw: None,
        });
    }

    let mut losses = Vec::new();
    if reasoning_count > 0 {
        // Readable here, but dropped when written to a target that can't
        // reconstruct signed reasoning.
        losses.push(LossNote {
            code: LossCode::ThinkingDropped,
            detail: format!("{reasoning_count} reasoning block(s) will drop on native migration"),
            turn_id: None,
        });
    }

    let title = title
        .filter(|t| !t.is_empty())
        .or_else(|| first_user_text(&timeline));

    Ok(CanonicalSession {
        ir_version: IR_VERSION,
        identity: SessionIdentity {
            portal_id: uuid::Uuid::now_v7().to_string(),
            native_id: session_id.to_string(),
            agent_id: ID.to_string(),
            store_path: String::new(),
            agent_version,
            read_at: Utc::now(),
        },
        workspace: Workspace {
            cwd_normalized: normalize_cwd(&directory),
            project_label: label_from_cwd(&directory),
            cwd: directory,
            git_branch: None,
        },
        title,
        timeline,
        attachments: Vec::new(),
        usage: totals,
        losses,
        fidelity: Fidelity::Full,
    })
}

fn read_session_v2(conn: &Connection, session_id: &str) -> Result<CanonicalSession> {
    let (directory, title, version) = conn
        .query_row(
            "SELECT directory, title, version FROM session_v2 WHERE id = ?1",
            [session_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .map_err(|_| PortalError::Other(format!("opencode session {session_id} not found")))?;

    let mut msg_stmt = conn
        .prepare(
            "SELECT id, type, time_created, data FROM session_message WHERE session_id = ?1 ORDER BY seq ASC, id ASC",
        )
        .map_err(map_err)?;
    let messages = msg_stmt
        .query_map([session_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(map_err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(map_err)?;

    let has_parts = table_exists(conn, "session_part")?;
    let mut part_stmt = if has_parts {
        Some(
            conn.prepare(
                "SELECT data FROM session_part WHERE message_id = ?1 ORDER BY ordinal ASC",
            )
            .map_err(map_err)?,
        )
    } else {
        None
    };

    let mut timeline = Vec::new();
    let mut totals = UsageTotals::default();
    let mut reasoning_count = 0usize;
    let mut unknown_types: HashMap<String, usize> = HashMap::new();

    for (msg_id, kind, created, raw) in messages {
        let data: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        let mut items = content_items(&data);
        if items.is_empty() {
            if let Some(stmt) = part_stmt.as_mut() {
                let parts = stmt
                    .query_map([&msg_id], |row| row.get::<_, String>(0))
                    .map_err(map_err)?;
                for part in parts {
                    let part = part.map_err(map_err)?;
                    if let Ok(value) = serde_json::from_str::<Value>(&part) {
                        items.push(value);
                    }
                }
            }
        }

        let (role, is_meta, blocks) = match kind.as_str() {
            "user" => (Role::User, false, user_blocks(&data)),
            "assistant" => {
                let (blocks, reasoning) = assistant_blocks(&items);
                reasoning_count += reasoning;
                (Role::Assistant, false, blocks)
            }
            "shell" => (Role::Assistant, false, shell_blocks(&data)),
            "skill" | "synthetic" | "system" | "compaction" => {
                (Role::System, true, note_blocks(&data))
            }
            "agent-switched" | "model-switched" | "location-switched" | "idle" => {
                (Role::System, true, Vec::new())
            }
            other => {
                *unknown_types.entry(other.to_string()).or_default() += 1;
                (
                    Role::System,
                    true,
                    vec![Block::Meta {
                        source_kind: format!("opencode/{other}"),
                        raw: data.clone(),
                    }],
                )
            }
        };
        if kind == "assistant" {
            if let Some(usage) = v2_usage(&data) {
                totals.input_tokens += usage.input_tokens;
                totals.output_tokens += usage.output_tokens;
                totals.known = true;
            }
        }
        if blocks.is_empty() {
            continue;
        }
        let model = data
            .get("model")
            .and_then(|model| model["id"].as_str())
            .or_else(|| data["modelID"].as_str())
            .map(str::to_string);
        timeline.push(Turn {
            id: msg_id,
            parent_id: None,
            role,
            timestamp: created.and_then(ms_to_dt),
            model: (role == Role::Assistant).then_some(model).flatten(),
            is_meta,
            blocks,
            usage: (kind == "assistant").then(|| v2_usage(&data)).flatten(),
            raw: None,
        });
    }

    let mut losses = Vec::new();
    if reasoning_count > 0 {
        losses.push(LossNote {
            code: LossCode::ThinkingDropped,
            detail: format!("{reasoning_count} reasoning block(s) will drop on native migration"),
            turn_id: None,
        });
    }
    for (kind, count) in unknown_types {
        losses.push(LossNote {
            code: LossCode::UnknownRecord,
            detail: format!("{count} opencode message(s) of type '{kind}' kept as metadata"),
            turn_id: None,
        });
    }

    let title = title
        .filter(|value| !value.is_empty())
        .or_else(|| first_user_text(&timeline));

    Ok(CanonicalSession {
        ir_version: IR_VERSION,
        identity: SessionIdentity {
            portal_id: uuid::Uuid::now_v7().to_string(),
            native_id: session_id.to_string(),
            agent_id: ID.to_string(),
            store_path: String::new(),
            agent_version: version,
            read_at: Utc::now(),
        },
        workspace: Workspace {
            cwd_normalized: normalize_cwd(&directory),
            project_label: label_from_cwd(&directory),
            cwd: directory,
            git_branch: None,
        },
        title,
        timeline,
        attachments: Vec::new(),
        usage: totals,
        losses,
        fidelity: Fidelity::Full,
    })
}

fn content_items(data: &Value) -> Vec<Value> {
    data.get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn user_blocks(data: &Value) -> Vec<Block> {
    let text = data["text"].as_str().unwrap_or("").trim().to_string();
    if text.is_empty() {
        Vec::new()
    } else {
        vec![Block::Text { text }]
    }
}

fn note_blocks(data: &Value) -> Vec<Block> {
    let text = data["text"]
        .as_str()
        .or_else(|| data["summary"].as_str())
        .or_else(|| data["description"].as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        Vec::new()
    } else {
        vec![Block::Text { text }]
    }
}

fn assistant_blocks(items: &[Value]) -> (Vec<Block>, usize) {
    let mut blocks = Vec::new();
    let mut reasoning = 0usize;
    for item in items {
        match item["type"].as_str() {
            Some("text") => {
                if let Some(text) = item["text"].as_str() {
                    if !text.trim().is_empty() {
                        blocks.push(Block::Text {
                            text: text.to_string(),
                        });
                    }
                }
            }
            Some("reasoning") => {
                reasoning += 1;
                blocks.push(Block::Thinking {
                    text: item["text"].as_str().unwrap_or("").to_string(),
                    encrypted: false,
                });
            }
            Some("tool") => {
                let call_id = item["id"].as_str().unwrap_or("").to_string();
                let name = item["name"].as_str().unwrap_or("").to_string();
                let state = &item["state"];
                blocks.push(Block::ToolCall {
                    call_id: call_id.clone(),
                    name,
                    arguments: tool_input(&state["input"]),
                });
                let status = state["status"].as_str().unwrap_or("");
                if status == "completed" || status == "error" || state.get("content").is_some() {
                    blocks.push(Block::ToolResult {
                        call_id,
                        output: tool_output(state),
                        is_error: status == "error",
                    });
                }
            }
            _ => {}
        }
    }
    (blocks, reasoning)
}

fn shell_blocks(data: &Value) -> Vec<Block> {
    let call_id = data["shellID"].as_str().unwrap_or("shell").to_string();
    let command = data["command"].as_str().unwrap_or("");
    let mut blocks = vec![Block::ToolCall {
        call_id: call_id.clone(),
        name: "shell".into(),
        arguments: json!({"command": command}),
    }];
    let status = data["status"].as_str().unwrap_or("");
    if status != "running" {
        let output = data["output"]["output"].as_str().unwrap_or("");
        blocks.push(Block::ToolResult {
            call_id,
            output: Value::String(output.to_string()),
            is_error: matches!(status, "timeout" | "killed"),
        });
    }
    blocks
}

fn tool_input(input: &Value) -> Value {
    if input.is_string() {
        let text = input.as_str().unwrap_or("");
        serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
    } else if input.is_null() {
        json!({})
    } else {
        input.clone()
    }
}

fn tool_output(state: &Value) -> Value {
    if let Some(parts) = state["content"].as_array() {
        let text = parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            return Value::String(text);
        }
    }
    if let Some(message) = state["error"]["message"].as_str() {
        return Value::String(message.to_string());
    }
    state.get("output").cloned().unwrap_or(Value::Null)
}

fn v2_usage(data: &Value) -> Option<TokenUsage> {
    let tokens = data.get("tokens")?;
    let cache_read = tokens["cache"]["read"]
        .as_u64()
        .or_else(|| tokens["cache_read"].as_u64())
        .unwrap_or(0);
    let cache_write = tokens["cache"]["write"]
        .as_u64()
        .or_else(|| tokens["cache_write"].as_u64())
        .unwrap_or(0);
    Some(TokenUsage {
        input_tokens: tokens["input"].as_u64().unwrap_or(0),
        output_tokens: tokens["output"].as_u64().unwrap_or(0),
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
    })
}

/// `{"id":"glm-5.2","providerID":"...","variant":"..."}` -> "glm-5.2".
fn model_id(json: &str) -> Option<String> {
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|v| v["id"].as_str().map(str::to_string))
}

fn first_user_text(timeline: &[Turn]) -> Option<String> {
    for turn in timeline {
        if turn.role != Role::User {
            continue;
        }
        for block in &turn.blocks {
            if let Block::Text { text } = block {
                let cleaned = text.trim();
                if cleaned.is_empty() || cleaned.starts_with('<') {
                    continue;
                }
                let mut title: String = cleaned.chars().take(90).collect();
                if cleaned.chars().count() > 90 {
                    title.push('…');
                }
                return Some(title);
            }
        }
    }
    None
}
