//! Read-back verification: after writing a session into the target store, the
//! target adapter re-reads it and we compare *normalized* content streams.
//!
//! Normalization is deliberately blind to everything a conversion may
//! legitimately change — thinking blocks, meta records, turn
//! grouping, role reclassification of tool results, and the opaque tool-call
//! id strings (each store mints its own). What it compares is the content that
//! must survive: the ordered stream of user/assistant text, tool calls
//! (by name + arguments), and tool results (by output). Any mismatch here is a
//! real defect and fails the migration. Structural pairing is enforced
//! separately by `CanonicalSession::validate`.

use crate::ir::{tool_args_text, tool_output_text, Block, CanonicalSession, Role};
use crate::media;
use crate::migration::types::{VerifyGrade, VerifyReport};

#[derive(Debug, PartialEq, Eq, Clone)]
enum NormBlock {
    /// user/assistant text, hashed. Role collapses to the human/machine axis.
    Text(bool, u64), // is_assistant, hash
    /// a tool call, identified by name + arguments (never the opaque id)
    Call(u64),
    /// a tool result: its output, and whether the call failed
    Result(u64, bool),
    /// an inline image, by its bytes
    Image(u64),
}

fn hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.trim().hash(&mut h);
    h.finish()
}

/// Stores differ on whether a JSON payload is kept as text or as structure, so
/// both spell the same way here.
fn canonical_json(s: String) -> String {
    match serde_json::from_str::<serde_json::Value>(s.trim()) {
        Ok(serde_json::Value::String(inner)) => inner,
        Ok(value) => value.to_string(),
        Err(_) => s,
    }
}

/// Output text plus the bytes of any images (labels alone would let a corrupted
/// image pass).
fn output_identity(output: &serde_json::Value) -> String {
    let mut id = canonical_json(tool_output_text(output));
    for part in media::content_parts(output).into_iter().flatten() {
        if let Some((media_type, data)) = media::image_of(part) {
            id.push_str(&format!("\u{2}{media_type}:{:x}", hash(data)));
        }
    }
    id
}

fn normalize(session: &CanonicalSession, drop_calls: &[String]) -> Vec<NormBlock> {
    let mut out = Vec::new();
    for turn in &session.timeline {
        if turn.is_meta {
            continue;
        }
        let is_assistant = turn.role == Role::Assistant;
        for block in &turn.blocks {
            match block {
                Block::Text { text } if !text.trim().is_empty() => {
                    out.push(NormBlock::Text(is_assistant, hash(text)));
                }
                // Targets without checkpoints hold the summary as user text.
                Block::Compaction { summary } if !summary.trim().is_empty() => {
                    out.push(NormBlock::Text(false, hash(summary)));
                }
                Block::Image { media_type, data } => {
                    out.push(NormBlock::Image(hash(&format!("{media_type}\u{1}{data}"))));
                }
                Block::ToolCall {
                    call_id,
                    name,
                    arguments,
                } => {
                    if drop_calls.contains(call_id) {
                        continue;
                    }
                    out.push(NormBlock::Call(hash(&format!(
                        "{name}\u{1}{}",
                        canonical_json(tool_args_text(arguments))
                    ))));
                }
                Block::ToolResult {
                    output, is_error, ..
                } => {
                    out.push(NormBlock::Result(hash(&output_identity(output)), *is_error));
                }
                _ => {}
            }
        }
    }
    out
}

pub fn compare(source: &CanonicalSession, written: &CanonicalSession) -> VerifyReport {
    // Unanswered calls are legitimately dropped by writers (they'd break tool
    // pairing in the target), so exclude them from the source side too.
    let dropped = source.unanswered_tool_calls();
    let a = normalize(source, &dropped);
    let b = normalize(written, &written.unanswered_tool_calls());

    let mut diffs = Vec::new();
    if a.len() != b.len() {
        diffs.push(format!(
            "content block count differs: source {} vs written {}",
            a.len(),
            b.len()
        ));
    }
    let mut lost_error_flags = 0;
    for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
        if let (NormBlock::Result(x, true), NormBlock::Result(y, false)) = (x, y) {
            if x == y {
                lost_error_flags += 1;
                continue;
            }
        }
        if x != y {
            diffs.push(format!("content block {i} differs after migration"));
            if diffs.len() >= 6 {
                diffs.push("… further differences suppressed".to_string());
                break;
            }
        }
    }

    let mut grade = if diffs.is_empty() {
        VerifyGrade::Exact
    } else {
        VerifyGrade::Failed
    };
    // Some stores (Codex) have nowhere to mark a failed call. The output still
    // says what went wrong, so this is no reason to roll back.
    if lost_error_flags > 0 {
        if grade == VerifyGrade::Exact {
            grade = VerifyGrade::Equivalent;
        }
        diffs.push(format!(
            "{lost_error_flags} failed tool result(s) kept their output but not their error flag"
        ));
    }

    VerifyReport {
        grade,
        compared_blocks: a.len() as u32,
        diffs,
    }
}

/// Text-only stream compare for origin-restricted native imports (e.g. Grok's
/// `grok import`) that legitimately remap tool names/argument shapes.
/// Thinking, tools, and meta are ignored; only non-empty user/assistant text
/// must match in order.
pub fn compare_text_stream(source: &CanonicalSession, written: &CanonicalSession) -> VerifyReport {
    let a = text_stream(source);
    let b = text_stream(written);
    let mut diffs = Vec::new();
    if a.len() != b.len() {
        diffs.push(format!(
            "text block count differs: source {} vs written {}",
            a.len(),
            b.len()
        ));
    }
    for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
        if x != y {
            diffs.push(format!("text block {i} differs after migration"));
            if diffs.len() >= 6 {
                diffs.push("… further differences suppressed".to_string());
                break;
            }
        }
    }
    VerifyReport {
        grade: if diffs.is_empty() {
            VerifyGrade::Equivalent
        } else {
            VerifyGrade::Failed
        },
        compared_blocks: a.len() as u32,
        diffs,
    }
}

fn text_stream(session: &CanonicalSession) -> Vec<(bool, u64)> {
    let mut out = Vec::new();
    for turn in &session.timeline {
        if turn.is_meta {
            continue;
        }
        let is_assistant = turn.role == Role::Assistant;
        for block in &turn.blocks {
            match block {
                Block::Text { text } if !text.trim().is_empty() => {
                    out.push((is_assistant, hash(text)));
                }
                Block::Compaction { summary } if !summary.trim().is_empty() => {
                    out.push((false, hash(summary)));
                }
                _ => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Fidelity, SessionIdentity, Turn, UsageTotals, Workspace, IR_VERSION};
    use serde_json::{json, Value};

    fn with_result(output: Value, is_error: bool) -> CanonicalSession {
        let turn = |role, block| Turn {
            id: "t".into(),
            parent_id: None,
            role,
            timestamp: None,
            model: None,
            is_meta: false,
            blocks: vec![block],
            usage: None,
            raw: None,
        };
        CanonicalSession {
            ir_version: IR_VERSION,
            identity: SessionIdentity {
                portal_id: "p".into(),
                native_id: "n".into(),
                agent_id: "a".into(),
                store_path: "s".into(),
                agent_version: None,
                read_at: chrono::Utc::now(),
            },
            workspace: Workspace {
                cwd: "P:/x".into(),
                cwd_normalized: "p:/x".into(),
                git_branch: None,
                project_label: "x".into(),
            },
            title: None,
            timeline: vec![
                turn(
                    Role::Assistant,
                    Block::ToolCall {
                        call_id: "c".into(),
                        name: "run".into(),
                        arguments: json!({}),
                    },
                ),
                turn(
                    Role::Tool,
                    Block::ToolResult {
                        call_id: "c".into(),
                        output,
                        is_error,
                    },
                ),
            ],
            attachments: vec![],
            usage: UsageTotals::default(),
            losses: vec![],
            fidelity: Fidelity::Full,
        }
    }

    fn grade(source: (Value, bool), written: (Value, bool)) -> VerifyGrade {
        compare(
            &with_result(source.0, source.1),
            &with_result(written.0, written.1),
        )
        .grade
    }

    #[test]
    fn a_lost_error_flag_is_equivalent_but_lost_output_fails() {
        let out = json!("exit 1");
        assert_eq!(
            grade((out.clone(), true), (out.clone(), true)),
            VerifyGrade::Exact
        );
        assert_eq!(
            grade((out.clone(), true), (out.clone(), false)),
            VerifyGrade::Equivalent
        );
        // A success turning into a failure is a defect, and so is lost text.
        assert_eq!(
            grade((out.clone(), false), (out.clone(), true)),
            VerifyGrade::Failed
        );
        assert_eq!(grade((out, true), (json!(""), false)), VerifyGrade::Failed);
    }

    #[test]
    fn json_text_and_json_structure_are_the_same_content() {
        assert_eq!(
            grade(
                (json!("{\"b\": 1,  \"a\": [2]}"), false),
                (json!({"a": [2], "b": 1}), false)
            ),
            VerifyGrade::Exact
        );
    }

    #[test]
    fn swapped_image_bytes_fail() {
        let png = |data: &str| (json!([media::image_part("image/png", data)]), false);
        assert_eq!(grade(png("AAAA"), png("AAAA")), VerifyGrade::Exact);
        assert_eq!(grade(png("AAAA"), png("AAAB")), VerifyGrade::Failed);
    }
}
