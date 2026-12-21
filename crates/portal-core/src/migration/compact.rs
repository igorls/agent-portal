//! Canonical-session compaction: building a readable checkpoint out of a
//! transcript, and shrinking a session to a token budget around one.

use chrono::{DateTime, Utc};

use crate::ir::{Attachment, Block, CanonicalSession, Role, Turn};

/// Per-item caps inside a checkpoint. User messages are the ground truth of
/// what was asked, so they get the most room and are never trimmed to fit.
const USER_MAX: usize = 6_000;
const REPLY_MAX: usize = 3_000;
const REPLY_TRIMMED: usize = 400;
const NOTE_MAX: usize = 700;
const NOTES: usize = 25;
const FILES: usize = 40;
const EARLIER_MAX: usize = 16_000;

/// A turn holding a compaction checkpoint.
pub fn checkpoint_turn(summary: String, timestamp: Option<DateTime<Utc>>) -> Turn {
    Turn {
        id: format!("portal-checkpoint-{}", uuid::Uuid::now_v7()),
        parent_id: None,
        role: Role::User,
        timestamp,
        model: None,
        is_meta: false,
        blocks: vec![Block::Compaction { summary }],
        usage: None,
        raw: None,
    }
}

/// One user request and what the agent said while working on it.
#[derive(Default)]
struct Exchange {
    asked_at: Option<DateTime<Utc>>,
    asked: Vec<String>,
    said: Vec<(Option<DateTime<Utc>>, String)>,
}

/// Write a checkpoint for `timeline[..end]`: every user message verbatim, the
/// agent's closing reply to each, its latest working notes, and the files the
/// harness recorded as changed. Purely extractive, so it cannot invent facts.
/// When it runs over `max_chars`, the oldest replies are trimmed first.
pub fn checkpoint(session: &CanonicalSession, end: usize, max_chars: usize) -> String {
    let mut exchanges: Vec<Exchange> = Vec::new();
    let mut earlier: Option<&str> = None;
    for turn in session.timeline[..end].iter().filter(|t| !t.is_meta) {
        for block in &turn.blocks {
            match block {
                Block::Compaction { summary } if !summary.trim().is_empty() => {
                    earlier = Some(summary);
                }
                Block::Text { text } if !text.trim().is_empty() => {
                    if turn.role == Role::Assistant {
                        if exchanges.is_empty() {
                            exchanges.push(Exchange::default());
                        }
                        let current = exchanges.last_mut().expect("pushed above");
                        current.said.push((turn.timestamp, text.trim().to_string()));
                    } else {
                        // Messages sent back to back are one request.
                        if exchanges.last().is_none_or(|e| !e.said.is_empty()) {
                            exchanges.push(Exchange {
                                asked_at: turn.timestamp,
                                ..Default::default()
                            });
                        }
                        let current = exchanges.last_mut().expect("pushed above");
                        current.asked.push(text.trim().to_string());
                    }
                }
                _ => {}
            }
        }
    }

    let mut out = format!(
        "This session is being continued from a {} session. The earlier history below was \
         condensed by Agent Portal directly from the transcript: user messages are verbatim, \
         and nothing was paraphrased by a model.\n",
        session.identity.agent_id
    );
    if let Some(earlier) = earlier {
        out.push_str(&format!(
            "\n## Checkpoint carried by the source session\n\n{}\n",
            clip(earlier, EARLIER_MAX)
        ));
    }

    let notes = render_notes(exchanges.last());
    let files = render_files(session);
    let fixed = out.len() + notes.len() + files.len();

    // Trim the oldest replies until the conversation fits.
    let mut trimmed = 0;
    let conversation = loop {
        let text = render_conversation(&exchanges, trimmed);
        if fixed + text.len() <= max_chars || trimmed >= exchanges.len() {
            break text;
        }
        trimmed += 1;
    };

    out.push_str(&conversation);
    out.push_str(&notes);
    out.push_str(&files);
    out
}

fn render_conversation(exchanges: &[Exchange], trimmed: usize) -> String {
    let mut out = String::from("\n## The conversation so far\n");
    for (i, exchange) in exchanges.iter().enumerate() {
        out.push_str(&format!("\n### {}. {}\n", i + 1, stamp(exchange.asked_at)));
        for asked in &exchange.asked {
            out.push_str(&format!("\n**User:** {}\n", clip(asked, USER_MAX)));
        }
        if let Some((_, reply)) = exchange.said.last() {
            let cap = if i < trimmed {
                REPLY_TRIMMED
            } else {
                REPLY_MAX
            };
            out.push_str(&format!("\n**Agent's last reply:** {}\n", clip(reply, cap)));
        }
    }
    out
}

/// What the agent reported while working on the most recent request.
fn render_notes(last: Option<&Exchange>) -> String {
    let said = last.map(|e| e.said.as_slice()).unwrap_or_default();
    let said = &said[..said.len().saturating_sub(1)]; // the last one is the reply
    if said.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n## Progress notes on the latest request, oldest first\n\n");
    for (at, note) in &said[said.len().saturating_sub(NOTES)..] {
        out.push_str(&format!("- {}: {}\n", stamp(*at), clip(note, NOTE_MAX)));
    }
    out
}

fn render_files(session: &CanonicalSession) -> String {
    let mut files: Vec<(&str, u32)> = session
        .attachments
        .iter()
        .filter_map(|a| match a {
            Attachment::ChangedFile { path, changes } => Some((path.as_str(), *changes)),
            _ => None,
        })
        .collect();
    if files.is_empty() {
        return String::new();
    }
    files.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let mut out = format!(
        "\n## Files changed most often ({} in total; some may be gone since)\n\n",
        files.len()
    );
    for (path, changes) in files.iter().take(FILES) {
        out.push_str(&format!("- `{path}` ({changes}x)\n"));
    }
    out
}

fn stamp(at: Option<DateTime<Utc>>) -> String {
    at.map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "undated".to_string())
}

fn clip(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((byte, _)) => format!("{}…", &text[..byte]),
        None => text.to_string(),
    }
}

/// Where to cut so the turns from the cut onwards fit `budget`, as measured by
/// `cost`. Looks no further back than `start`, keeps at least `min_turns`, and
/// never separates a tool result from its call.
pub fn split_for_budget(
    session: &CanonicalSession,
    start: usize,
    budget: u64,
    min_turns: usize,
    cost: impl Fn(&Turn) -> u64,
) -> usize {
    let timeline = &session.timeline;
    let mut split = timeline.len();
    let mut spent = 0u64;
    while split > start {
        spent += cost(&timeline[split - 1]);
        if spent > budget && timeline.len() - split >= min_turns {
            break;
        }
        split -= 1;
    }
    if split <= start {
        return start;
    }
    let safe = |i: usize| {
        let mut calls = std::collections::HashSet::new();
        for block in timeline[i..].iter().flat_map(|t| &t.blocks) {
            match block {
                Block::ToolCall { call_id, .. } => {
                    calls.insert(call_id.as_str());
                }
                Block::ToolResult { call_id, .. } if !calls.contains(call_id.as_str()) => {
                    return false;
                }
                _ => {}
            }
        }
        true
    };
    // Prefer cutting later (stay in budget); cut earlier only if the tail has
    // no safe point at all.
    (split..timeline.len())
        .find(|&i| safe(i))
        .or_else(|| (start..split).rev().find(|&i| safe(i)))
        .unwrap_or(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Fidelity, SessionIdentity, UsageTotals, Workspace, IR_VERSION};

    fn session(turns: usize) -> CanonicalSession {
        CanonicalSession {
            ir_version: IR_VERSION,
            identity: SessionIdentity {
                portal_id: "p".into(),
                native_id: "n".into(),
                agent_id: "a".into(),
                store_path: "s".into(),
                agent_version: None,
                read_at: Utc::now(),
            },
            workspace: Workspace {
                cwd: "P:\\repo".into(),
                cwd_normalized: "p:/repo".into(),
                git_branch: None,
                project_label: "repo".into(),
            },
            title: Some("old title".into()),
            timeline: (0..turns)
                .map(|i| Turn {
                    id: format!("t{i}"),
                    parent_id: None,
                    role: if i % 2 == 0 {
                        Role::User
                    } else {
                        Role::Assistant
                    },
                    timestamp: None,
                    model: None,
                    is_meta: false,
                    blocks: vec![crate::ir::Block::Text {
                        text: format!("turn {i}"),
                    }],
                    usage: None,
                    raw: None,
                })
                .collect(),
            attachments: vec![],
            usage: UsageTotals::default(),
            losses: vec![],
            fidelity: Fidelity::Full,
        }
    }

    fn turn(role: Role, block: Block) -> Turn {
        Turn {
            role,
            blocks: vec![block],
            ..session(1).timeline.remove(0)
        }
    }

    #[test]
    fn checkpoint_keeps_user_messages_when_replies_must_shrink() {
        let mut s = session(0);
        for i in 0..6 {
            s.timeline.push(turn(
                Role::User,
                Block::Text {
                    text: format!("request number {i}"),
                },
            ));
            s.timeline.push(turn(
                Role::Assistant,
                Block::Text {
                    text: format!("reply {i} {}", "x".repeat(2_500)),
                },
            ));
        }
        s.attachments.push(Attachment::ChangedFile {
            path: "src/a.rs".into(),
            changes: 3,
        });

        let text = checkpoint(&s, s.timeline.len(), 8_000);
        for i in 0..6 {
            assert!(text.contains(&format!("request number {i}")));
        }
        assert!(text.len() <= 8_000, "{}", text.len());
        // The newest reply survives in full, the oldest is trimmed.
        assert!(text.contains(&format!("reply 5 {}", "x".repeat(2_500))));
        assert!(!text.contains(&format!("reply 0 {}", "x".repeat(2_500))));
        assert!(text.contains("`src/a.rs` (3x)"));
        assert_eq!(text, checkpoint(&s, s.timeline.len(), 8_000));
    }

    #[test]
    fn split_respects_budget_even_without_a_recent_user_turn() {
        // One user message, then a long run of tool calls: the old "walk back
        // to a user turn" rule kept the whole session here.
        let mut s = session(1);
        for i in 0..50 {
            s.timeline.push(turn(
                Role::Assistant,
                Block::ToolCall {
                    call_id: format!("c{i}"),
                    name: "exec".into(),
                    arguments: serde_json::json!({}),
                },
            ));
            s.timeline.push(turn(
                Role::Tool,
                Block::ToolResult {
                    call_id: format!("c{i}"),
                    output: serde_json::json!("ok"),
                    is_error: false,
                },
            ));
        }
        let split = split_for_budget(&s, 0, 9, 2, |_| 1);
        let tail = &s.timeline[split..];
        assert!(!tail.is_empty() && tail.len() <= 9, "{}", tail.len());
        assert!(matches!(tail[0].blocks[0], Block::ToolCall { .. }));

        assert_eq!(split_for_budget(&s, 0, 1_000, 2, |_| 1), 0);
        assert_eq!(split_for_budget(&s, 95, 1_000, 2, |_| 1), 95);
    }
}
