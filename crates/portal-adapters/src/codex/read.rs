//! Full Codex rollout parse: {timestamp,type,payload} JSONL -> CanonicalSession.

use std::collections::HashSet;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use portal_core::adapter::SessionLocator;
use portal_core::dto::Installation;
use portal_core::error::{PortalError, Result};
use portal_core::ir::{
    Attachment, Block, CanonicalSession, Fidelity, LossCode, LossNote, Role, SessionIdentity, Turn,
    UsageTotals, Workspace, IR_VERSION,
};
use portal_core::media;
use portal_core::util::paths::{label_from_cwd, normalize_cwd};

use super::{load_title_index, walk_rollouts, ID, PORTAL_ORIGINATOR};

pub fn read_session(inst: &Installation, locator: &SessionLocator) -> Result<CanonicalSession> {
    let store_root = PathBuf::from(&inst.store_root);
    let path = resolve_path(&store_root, locator)?;

    let file = std::fs::File::open(&path)?;
    let reader = std::io::BufReader::new(file);

    let mut timeline: Vec<Turn> = Vec::new();
    let mut losses: Vec<LossNote> = Vec::new();
    let mut totals = UsageTotals::default();

    let mut cwd = String::new();
    let mut agent_version: Option<String> = None;
    let mut current_model: Option<String> = None;
    let mut seen = Seen::default();
    let mut encrypted_checkpoints = 0usize;
    let mut unparseable = 0usize;
    let mut changed_files: Vec<(String, u32)> = Vec::new();

    for (line_no, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line.trim()) else {
            unparseable += 1;
            continue;
        };

        let timestamp = record["timestamp"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc));
        let payload = &record["payload"];
        let turn_id = format!("L{}", line_no + 1);

        match record["type"].as_str() {
            Some("session_meta") => {
                if let Some(c) = payload["cwd"].as_str() {
                    cwd = c.to_string();
                }
                agent_version = payload["cli_version"].as_str().map(str::to_string);
                seen.portal_written = payload["originator"] == PORTAL_ORIGINATOR;
            }
            Some("turn_context") => {
                if let Some(m) = payload["model"].as_str() {
                    current_model = Some(m.to_string());
                }
            }
            Some("response_item") => {
                if let Some(turn) = map_response_item(
                    payload,
                    turn_id,
                    timestamp,
                    current_model.clone(),
                    &mut seen,
                ) {
                    timeline.push(turn);
                }
            }
            // The agent continued from a summary here. Recent versions leave
            // `message` empty and keep the summary provider-encrypted.
            Some("compacted") => {
                let summary = payload["message"].as_str().unwrap_or("").to_string();
                if summary.trim().is_empty() {
                    encrypted_checkpoints += 1;
                }
                timeline.push(Turn {
                    id: turn_id,
                    parent_id: None,
                    role: Role::User,
                    timestamp,
                    model: None,
                    is_meta: false,
                    blocks: vec![Block::Compaction { summary }],
                    usage: None,
                    raw: None,
                });
            }
            Some("event_msg") if payload["item"]["type"] == "FileChange" => {
                for path in payload["item"]["changes"]
                    .as_object()
                    .into_iter()
                    .flat_map(|changes| changes.keys())
                {
                    match changed_files.iter_mut().find(|(p, _)| p == path) {
                        Some((_, count)) => *count += 1,
                        None => changed_files.push((path.clone(), 1)),
                    }
                }
            }
            // Content lives in response_item records; event_msg only
            // contributes changed files and usage numbers.
            Some("event_msg") if payload["type"] == "token_count" => {
                let usage = &payload["info"]["total_token_usage"];
                if let Some(input) = usage["input_tokens"].as_u64() {
                    totals.input_tokens = input;
                    totals.output_tokens = usage["output_tokens"].as_u64().unwrap_or(0);
                    totals.known = true;
                }
            }
            _ => {}
        }
    }

    if unparseable > 0 {
        losses.push(LossNote {
            code: LossCode::UnknownRecord,
            detail: format!("{unparseable} unparseable line(s) skipped"),
            turn_id: None,
        });
    }
    if encrypted_checkpoints > 0 {
        losses.push(LossNote {
            code: LossCode::EncryptedReasoning,
            detail: format!(
                "{encrypted_checkpoints} compaction summary(ies) are provider-encrypted; the full transcript behind them is readable"
            ),
            turn_id: None,
        });
    }
    if seen.audio > 0 {
        losses.push(LossNote {
            code: LossCode::ContentSkipped,
            detail: format!("{} audio clip(s) replaced by labels", seen.audio),
            turn_id: None,
        });
    }
    if seen.orphan_outputs > 0 {
        losses.push(LossNote {
            code: LossCode::ToolPairingIncomplete,
            detail: format!(
                "{} tool output(s) answer no recorded call; kept as metadata",
                seen.orphan_outputs
            ),
            turn_id: None,
        });
    }
    let encrypted_reasoning = seen.encrypted_reasoning;
    if encrypted_reasoning > 0 {
        losses.push(LossNote {
            code: LossCode::EncryptedReasoning,
            detail: format!(
                "{encrypted_reasoning} reasoning item(s) are provider-encrypted; their content cannot be read or transferred"
            ),
            turn_id: None,
        });
    }

    // The index holds the name the user sees in Codex.
    let title = load_title_index(&store_root)
        .remove(&locator.native_id)
        .map(|(name, _)| name)
        .filter(|name| !name.trim().is_empty())
        .or_else(|| first_user_text(&timeline));

    Ok(CanonicalSession {
        ir_version: IR_VERSION,
        identity: SessionIdentity {
            portal_id: uuid::Uuid::now_v7().to_string(),
            native_id: locator.native_id.clone(),
            agent_id: ID.to_string(),
            store_path: path.display().to_string(),
            agent_version,
            read_at: Utc::now(),
        },
        workspace: Workspace {
            cwd_normalized: normalize_cwd(&cwd),
            project_label: label_from_cwd(&cwd),
            cwd,
            git_branch: None,
        },
        title,
        timeline,
        attachments: changed_files
            .into_iter()
            .map(|(path, changes)| Attachment::ChangedFile { path, changes })
            .collect(),
        usage: totals,
        losses,
        fidelity: Fidelity::Full,
    })
}

/// What the item mapper has to remember across a rollout.
#[derive(Default)]
struct Seen {
    /// Calls still waiting for their output.
    open_calls: HashSet<String>,
    encrypted_reasoning: usize,
    audio: usize,
    orphan_outputs: usize,
    /// The rollout was created by this app's own writer.
    portal_written: bool,
}

/// Context the harness injects under the user role: project instructions and
/// environment dumps. The target agent brings its own.
fn is_injected_context(text: &str) -> bool {
    let text = text.trim_start();
    [
        "# AGENTS.md instructions for ",
        "<environment_context>",
        "<user_instructions>",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

/// Drop the memory-citation trailer Codex appends to replies and hides in its
/// own UI.
fn strip_citations(text: &str) -> &str {
    match text.find("<oai-mem-citation>") {
        Some(at) if text.trim_end().ends_with("</oai-mem-citation>") => text[..at].trim_end(),
        _ => text,
    }
}

/// Tool output to canonical form: content items become
/// [`media`] parts, strings holding JSON are parsed, the rest passes through.
fn map_output(output: &Value, seen: &mut Seen) -> Value {
    if let Some(items) = output.as_array() {
        let parts: Option<Vec<Value>> = items
            .iter()
            .map(|item| match item["type"].as_str() {
                Some("input_text") | Some("output_text") | Some("text") => {
                    item["text"].as_str().map(media::text_part)
                }
                Some("input_image") => {
                    let url = item["image_url"].as_str()?;
                    Some(match media::parse_data_url(url) {
                        Some((media_type, data)) => media::image_part(media_type, data),
                        None => media::text_part(&format!("[image: {url}]")),
                    })
                }
                Some("input_audio") => {
                    seen.audio += 1;
                    Some(media::text_part("[audio clip]"))
                }
                _ => None,
            })
            .collect();
        if let Some(parts) = parts.filter(|p| !p.is_empty()) {
            return Value::Array(parts);
        }
    }
    output
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_else(|| output.clone())
}

fn output_failed(output: &Value) -> bool {
    if let Some(code) = output["metadata"]["exit_code"].as_i64() {
        return code != 0;
    }
    // Code-mode scripts report their status on the first line.
    media::content_parts(output)
        .and_then(|parts| parts[0]["text"].as_str())
        .or_else(|| output.as_str())
        .is_some_and(|status| status.starts_with("Script failed"))
}

fn map_response_item(
    payload: &Value,
    turn_id: String,
    timestamp: Option<DateTime<Utc>>,
    model: Option<String>,
    seen: &mut Seen,
) -> Option<Turn> {
    let (role, blocks, is_meta) = match payload["type"].as_str() {
        Some("message") => {
            let role = match payload["role"].as_str() {
                Some("assistant") => Role::Assistant,
                Some("developer") | Some("system") => Role::System,
                _ => Role::User,
            };
            let mut blocks = map_message_blocks(&payload["content"]);
            if role == Role::Assistant {
                for block in &mut blocks {
                    if let Block::Text { text } = block {
                        text.truncate(strip_citations(text).len());
                    }
                }
            }
            // Portal-written messages carry no id and are never injected, even
            // when they quote something that looks like it.
            let may_be_injected = !(seen.portal_written && payload["id"].is_null());
            let injected = role == Role::User
                && may_be_injected
                && !blocks.is_empty()
                && blocks
                    .iter()
                    .all(|b| matches!(b, Block::Text { text } if is_injected_context(text)));
            let is_meta = role == Role::System || injected;
            (role, blocks, is_meta)
        }
        Some("reasoning") => {
            let summary_text = payload["summary"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|i| i["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let encrypted = payload.get("encrypted_content").is_some();
            if encrypted {
                seen.encrypted_reasoning += 1;
            }
            (
                Role::Assistant,
                vec![Block::Thinking {
                    text: summary_text,
                    encrypted,
                }],
                false,
            )
        }
        Some("function_call") | Some("custom_tool_call") => {
            let arguments_raw = payload["arguments"]
                .as_str()
                .or_else(|| payload["input"].as_str())
                .unwrap_or("");
            let arguments = serde_json::from_str::<Value>(arguments_raw)
                .unwrap_or_else(|_| Value::String(arguments_raw.to_string()));
            let call_id = payload["call_id"].as_str().unwrap_or("").to_string();
            seen.open_calls.insert(call_id.clone());
            (
                Role::Assistant,
                vec![Block::ToolCall {
                    call_id,
                    name: payload["name"].as_str().unwrap_or("").to_string(),
                    arguments,
                }],
                false,
            )
        }
        Some("function_call_output") | Some("custom_tool_call_output") => {
            let output = map_output(&payload["output"], seen);
            let is_error = output_failed(&output);
            let call_id = payload["call_id"].as_str().unwrap_or("").to_string();
            if !seen.open_calls.remove(&call_id) {
                // Ambient UI state (e.g. the in-app browser's open tabs) is
                // logged as an output without a call. It isn't conversation,
                // and an unpaired result would make the session unresumable.
                if !call_id.is_empty() {
                    seen.orphan_outputs += 1;
                }
                return Some(Turn {
                    id: turn_id,
                    parent_id: None,
                    role: Role::System,
                    timestamp,
                    model: None,
                    is_meta: true,
                    blocks: vec![Block::Meta {
                        source_kind: format!(
                            "tool_output/{}",
                            payload["name"].as_str().unwrap_or("unpaired")
                        ),
                        raw: output,
                    }],
                    usage: None,
                    raw: None,
                });
            }
            (
                Role::Tool,
                vec![Block::ToolResult {
                    call_id,
                    output,
                    is_error,
                }],
                false,
            )
        }
        other => (
            Role::System,
            vec![Block::Meta {
                source_kind: format!("response_item/{}", other.unwrap_or("unknown")),
                raw: payload.clone(),
            }],
            true,
        ),
    };

    Some(Turn {
        id: turn_id,
        parent_id: None,
        role,
        timestamp,
        model: if role == Role::Assistant { model } else { None },
        is_meta,
        blocks,
        usage: None,
        // Not kept: with inline screenshots the raw lines alone can pass half a
        // gigabyte, and `id` already names the source line.
        raw: None,
    })
}

/// OpenAI message content: array of {type: input_text|output_text|text, text}.
fn map_message_blocks(content: &Value) -> Vec<Block> {
    if let Some(text) = content.as_str() {
        return vec![Block::Text {
            text: text.to_string(),
        }];
    }
    let Some(items) = content.as_array() else {
        return Vec::new();
    };
    // Codex brackets each attached image with `<image name=… path=…>` and
    // `</image>` text items; next to a real image block they are noise.
    let has_image = items.iter().any(|item| item["type"] == "input_image");
    let is_image_tag = |item: &Value| {
        let text = item["text"].as_str().unwrap_or("").trim();
        has_image
            && (text == "</image>" || (text.starts_with("<image name=") && text.ends_with('>')))
    };
    items
        .iter()
        .filter(|item| !is_image_tag(item))
        .map(|item| match item["type"].as_str() {
            Some("input_text") | Some("output_text") | Some("text") => Block::Text {
                text: item["text"].as_str().unwrap_or("").to_string(),
            },
            Some("input_image")
                if item["image_url"]
                    .as_str()
                    .is_some_and(|url| media::parse_data_url(url).is_some()) =>
            {
                let url = item["image_url"].as_str().unwrap_or("");
                let (media_type, data) = media::parse_data_url(url).unwrap_or_default();
                Block::Image {
                    media_type: media_type.to_string(),
                    data: data.to_string(),
                }
            }
            other => Block::Meta {
                source_kind: other.unwrap_or("unknown-block").to_string(),
                raw: item.clone(),
            },
        })
        .collect()
}

fn first_user_text(timeline: &[Turn]) -> Option<String> {
    for turn in timeline {
        if turn.role != Role::User || turn.is_meta {
            continue;
        }
        for block in &turn.blocks {
            if let Block::Text { text } = block {
                let cleaned = text.trim();
                // Codex wraps environment/context dumps in tags; skip those.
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

fn resolve_path(store_root: &Path, locator: &SessionLocator) -> Result<PathBuf> {
    if let Some(hint) = &locator.store_path {
        if hint.starts_with(store_root)
            && hint.is_file()
            && hint
                .file_name()
                .is_some_and(|n| n.to_string_lossy().contains(&locator.native_id))
        {
            return Ok(hint.clone());
        }
    }
    walk_rollouts(store_root)
        .into_iter()
        .find(|p| {
            p.file_name()
                // Not just the suffix: forks are named `…-<id>_<other id>`.
                .is_some_and(|n| n.to_string_lossy().contains(&locator.native_id))
        })
        .ok_or_else(|| {
            PortalError::Other(format!(
                "rollout for session {} not found under {}",
                locator.native_id,
                store_root.display()
            ))
        })
}
