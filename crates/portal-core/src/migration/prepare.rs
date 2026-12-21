//! Shapes a source session into what the target should hold, before any writer
//! sees it. Doing this on the IR (rather than inside writers) means dry-run
//! numbers, the written file, and read-back verification all describe the same
//! session.
//!
//! 1. Compacted mode: cut to a token budget behind a fresh checkpoint.
//! 2. Rebuild the last checkpoint if the source only has an unreadable one.
//! 3. Drop already-compacted history for agents that would load all of it.
//! 4. Decide which images travel.

use crate::ir::{
    tool_args_text, tool_output_text, Block, CanonicalSession, LossCode, LossNote, Role, Turn,
};
use crate::media;
use crate::migration::compact;

/// Room for a rebuilt checkpoint, in characters.
const CHECKPOINT_CHARS: usize = 60_000;
/// Input limit for the checkpoint an optional local model condenses further.
const COMPACT_CHARS: usize = 48_000;
/// How many images from the user's own messages survive a rebuilt checkpoint.
const CARRIED_IMAGES: usize = 8;

/// Provider limits: requests with many images reject any above 3000px, a
/// single image may be 10 MB of base64, and a whole request 32 MB.
const IMAGE_MAX_EDGE: u32 = 3_000;
const IMAGE_MAX_BASE64: usize = 5 * 1024 * 1024;
const IMAGES_TOTAL_BASE64: usize = 20 * 1024 * 1024;
const IMAGES_MAX: usize = 90;

/// Condenses checkpoint text; None means "use it as it is".
pub type Summarizer<'a> = &'a dyn Fn(&str) -> Option<String>;

pub struct Options<'a> {
    pub resumes_from_compaction: bool,
    pub chars_per_token: f32,
    pub holds_images: bool,
    /// Compacted mode: tokens the verbatim tail may take, and the summarizer.
    pub compact: Option<(u64, Summarizer<'a>)>,
}

/// Rough token cost of one block once the target loads it.
fn block_tokens(block: &Block, chars_per_token: f32) -> u64 {
    let of = |chars: usize| (chars as f32 / chars_per_token) as u64;
    match block {
        Block::Text { text } | Block::Thinking { text, .. } => of(text.len()),
        Block::Image { data, .. } => media::estimate_tokens(data),
        Block::ToolCall {
            name, arguments, ..
        } => of(name.len() + tool_args_text(arguments).len()),
        Block::ToolResult { output, .. } => match media::content_parts(output) {
            Some(parts) => parts
                .iter()
                .map(|p| match media::image_of(p) {
                    Some((_, data)) => media::estimate_tokens(data),
                    None => of(p["text"].as_str().unwrap_or("").len()),
                })
                .sum(),
            None => of(tool_output_text(output).len()),
        },
        Block::Compaction { summary } => of(summary.len()),
        Block::Meta { .. } => 0,
    }
}

pub fn turn_tokens(turn: &Turn, chars_per_token: f32) -> u64 {
    if turn.is_meta {
        return 0;
    }
    turn.blocks
        .iter()
        .map(|b| block_tokens(b, chars_per_token))
        .sum()
}

/// Apply every step in place and report what it cost.
pub fn prepare(session: &mut CanonicalSession, opts: &Options) -> Vec<LossNote> {
    let mut notes = Vec::new();

    if let Some((budget, summarize)) = opts.compact {
        let start = session.last_compaction().map_or(0, |i| i + 1);
        let split = compact::split_for_budget(session, start, budget, 6, |t| {
            turn_tokens(t, opts.chars_per_token)
        });
        if split > start {
            let text = compact::checkpoint(session, split, COMPACT_CHARS);
            let summary = summarize(&text).unwrap_or(text);
            insert_checkpoint(session, split, summary);
        }
    }

    if let Some(last) = session.last_compaction() {
        let unreadable = session.timeline[last]
            .blocks
            .iter()
            .any(|b| matches!(b, Block::Compaction { summary } if summary.trim().is_empty()));
        if unreadable {
            let summary = compact::checkpoint(session, last, CHECKPOINT_CHARS);
            session.timeline.remove(last);
            insert_checkpoint(session, last, summary);
            notes.push(note(
                LossCode::CheckpointRebuilt,
                "the source's compaction summary is provider-encrypted; Agent Portal rebuilt the \
                 checkpoint from the readable transcript"
                    .to_string(),
            ));
        }
    }

    if !opts.resumes_from_compaction {
        if let Some(last) = session.last_compaction().filter(|&i| i > 0) {
            session.timeline.drain(..last);
            notes.push(note(
                LossCode::CompactedHistory,
                format!(
                    "{last} turn(s) the source had already compacted away stay in the source; \
                     their checkpoint is carried over"
                ),
            ));
        }
    }

    notes.extend(limit_images(session, opts.holds_images));
    notes
}

fn note(code: LossCode, detail: String) -> LossNote {
    LossNote {
        code,
        detail,
        turn_id: None,
    }
}

/// Put a checkpoint at `at`, followed by the images the user had attached
/// before it: they are references for the work and a summary can't hold them.
fn insert_checkpoint(session: &mut CanonicalSession, at: usize, summary: String) {
    let timestamp = session.timeline[..at]
        .iter()
        .rev()
        .find_map(|t| t.timestamp);
    let mut images: Vec<Block> = session.timeline[..at]
        .iter()
        .rev()
        .filter(|t| t.role == Role::User && !t.is_meta)
        .flat_map(|t| t.blocks.iter().rev())
        .filter(|b| matches!(b, Block::Image { .. }))
        .take(CARRIED_IMAGES)
        .cloned()
        .collect();
    images.reverse();

    let checkpoint = compact::checkpoint_turn(summary, timestamp);
    if !images.is_empty() {
        let mut blocks = vec![Block::Text {
            text: "[Carried over by Agent Portal] Images I attached earlier in this session, \
                   oldest first:"
                .to_string(),
        }];
        blocks.append(&mut images);
        let turn = Turn {
            id: format!("{}-images", checkpoint.id),
            blocks,
            ..checkpoint.clone()
        };
        session.timeline.insert(at, turn);
    }
    session.timeline.insert(at, checkpoint);
}

/// Keep the images the target will actually load, newest first, within
/// provider limits. The rest become labels that say what was there.
fn limit_images(session: &mut CanonicalSession, holds_images: bool) -> Vec<LossNote> {
    let loaded_from = session.last_compaction().unwrap_or(0);
    let mut total = 0usize;
    let mut kept = 0usize;
    let mut before_checkpoint = 0usize;
    let mut over_limit = 0usize;

    for (i, turn) in session.timeline.iter_mut().enumerate().rev() {
        let mut keep = |data: &str| {
            if i < loaded_from {
                before_checkpoint += 1;
                return false;
            }
            let fits = holds_images
                && data.len() <= IMAGE_MAX_BASE64
                && total + data.len() <= IMAGES_TOTAL_BASE64
                && kept < IMAGES_MAX
                && media::dimensions(data).is_none_or(|(w, h)| w.max(h) <= IMAGE_MAX_EDGE);
            if fits {
                total += data.len();
                kept += 1;
            } else {
                over_limit += 1;
            }
            fits
        };
        for block in turn.blocks.iter_mut().rev() {
            match block {
                Block::Image { media_type, data } if !keep(data) => {
                    *block = Block::Text {
                        text: media::label(media_type, data),
                    };
                }
                Block::ToolResult {
                    output, is_error, ..
                } if media::content_parts(output).is_some() => {
                    let Some(parts) = output.as_array_mut() else {
                        continue;
                    };
                    for part in parts.iter_mut().rev() {
                        let Some((media_type, data)) = media::image_of(part) else {
                            continue;
                        };
                        // Failed results may only hold text.
                        if *is_error || !keep(data) {
                            *part = media::text_part(&media::label(media_type, data));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut notes = Vec::new();
    if before_checkpoint > 0 {
        notes.push(note(
            LossCode::ImagesOmitted,
            format!(
                "{before_checkpoint} image(s) from before the last checkpoint replaced by labels; \
                 the source had already dropped them from context"
            ),
        ));
    }
    if over_limit > 0 {
        notes.push(note(
            LossCode::ImagesOmitted,
            if holds_images {
                format!("{over_limit} image(s) over the target's size limits replaced by labels")
            } else {
                format!("{over_limit} image(s) replaced by labels; the target can only store text")
            },
        ));
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Fidelity, SessionIdentity, UsageTotals, Workspace, IR_VERSION};
    use serde_json::json;

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    fn turn(role: Role, blocks: Vec<Block>) -> Turn {
        Turn {
            id: "t".into(),
            parent_id: None,
            role,
            timestamp: None,
            model: None,
            is_meta: false,
            blocks,
            usage: None,
            raw: None,
        }
    }

    fn text(s: &str) -> Block {
        Block::Text { text: s.into() }
    }

    fn view(id: &str) -> [Turn; 2] {
        [
            turn(
                Role::Assistant,
                vec![Block::ToolCall {
                    call_id: id.into(),
                    name: "view".into(),
                    arguments: json!({}),
                }],
            ),
            turn(
                Role::Tool,
                vec![Block::ToolResult {
                    call_id: id.into(),
                    output: json!([media::text_part("ok"), media::image_part("image/png", PNG)]),
                    is_error: false,
                }],
            ),
        ]
    }

    /// user (with image) → view → unreadable checkpoint → view → reply
    fn compacted_session() -> CanonicalSession {
        let mut timeline = vec![turn(
            Role::User,
            vec![
                text("match this drawing"),
                Block::Image {
                    media_type: "image/png".into(),
                    data: PNG.into(),
                },
            ],
        )];
        timeline.extend(view("a"));
        timeline.push(turn(
            Role::System,
            vec![Block::Compaction {
                summary: String::new(),
            }],
        ));
        timeline.extend(view("b"));
        timeline.push(turn(Role::Assistant, vec![text("done")]));
        CanonicalSession {
            ir_version: IR_VERSION,
            identity: SessionIdentity {
                portal_id: "p".into(),
                native_id: "n".into(),
                agent_id: "codex".into(),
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
            timeline,
            attachments: vec![],
            usage: UsageTotals::default(),
            losses: vec![],
            fidelity: Fidelity::Full,
        }
    }

    fn options(resumes_from_compaction: bool) -> Options<'static> {
        Options {
            resumes_from_compaction,
            chars_per_token: 4.0,
            holds_images: true,
            compact: None,
        }
    }

    fn has_image(turn: &Turn) -> bool {
        turn.blocks.iter().any(|b| match b {
            Block::Image { .. } => true,
            Block::ToolResult { output, .. } => media::content_parts(output)
                .is_some_and(|p| p.iter().any(|p| media::image_of(p).is_some())),
            _ => false,
        })
    }

    #[test]
    fn unreadable_checkpoint_is_rebuilt_with_the_users_words_and_images() {
        let mut s = compacted_session();
        let notes = prepare(&mut s, &options(true));

        let at = s.last_compaction().unwrap();
        assert_eq!(at, 3, "full history stays in front of the checkpoint");
        let Block::Compaction { summary } = &s.timeline[at].blocks[0] else {
            panic!("not a checkpoint");
        };
        assert!(summary.contains("match this drawing"));
        assert!(has_image(&s.timeline[at + 1]), "user image carried over");
        assert!(!has_image(&s.timeline[0]) && !has_image(&s.timeline[2]));
        assert!(has_image(&s.timeline[at + 3]), "live image kept");
        assert!(s.validate().is_empty());
        assert!(notes.iter().any(|n| n.code == LossCode::CheckpointRebuilt));
        assert!(notes.iter().any(|n| n.code == LossCode::ImagesOmitted));
    }

    #[test]
    fn agents_that_load_everything_only_get_the_live_part() {
        let mut s = compacted_session();
        let notes = prepare(&mut s, &options(false));
        assert_eq!(s.last_compaction(), Some(0));
        assert!(s.validate().is_empty());
        assert!(notes.iter().any(|n| n.code == LossCode::CompactedHistory));
    }

    #[test]
    fn compacted_mode_cuts_to_budget_and_keeps_history_behind_it() {
        let mut s = compacted_session();
        for i in 0..40 {
            s.timeline.extend(view(&format!("x{i}")));
        }
        let before = s.timeline.len();
        let opts = Options {
            compact: Some((10, &|_| Some("condensed".into()))),
            ..options(true)
        };
        prepare(&mut s, &opts);
        let at = s.last_compaction().unwrap();
        assert!(matches!(&s.timeline[at].blocks[0],
            Block::Compaction { summary } if summary == "condensed"));
        assert!(at > 70 && s.timeline.len() > before);
        assert!(s.validate().is_empty());
    }

    #[test]
    fn failed_results_lose_their_images() {
        let mut s = compacted_session();
        for t in &mut s.timeline {
            for b in &mut t.blocks {
                if let Block::ToolResult { is_error, .. } = b {
                    *is_error = true;
                }
            }
        }
        prepare(&mut s, &options(true));
        assert!(!s
            .timeline
            .iter()
            .any(|t| t.role == Role::Tool && has_image(t)));
    }
}
