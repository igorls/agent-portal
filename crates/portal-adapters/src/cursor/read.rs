//! Cursor agent-transcript JSONL -> IR.

use std::io::BufRead;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use portal_core::adapter::SessionLocator;
use portal_core::dto::{Installation, ProjectRef, SessionSummary};
use portal_core::error::{PortalError, Result};
use portal_core::ir::{
    Block, CanonicalSession, Fidelity, LossCode, LossNote, Role, SessionIdentity, Turn,
    UsageTotals, Workspace, IR_VERSION,
};
use portal_core::util::paths::label_from_cwd;

use super::ID;

pub fn snapshot(inst: &Installation) -> Result<Vec<(ProjectRef, Vec<SessionSummary>)>> {
    let root = PathBuf::from(&inst.store_root);
    let mut projects = Vec::new();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(projects),
        Err(error) => return Err(error.into()),
    };

    for entry in entries.flatten() {
        let project_dir = entry.path();
        if !project_dir.is_dir() {
            continue;
        }
        let slug = entry.file_name().to_string_lossy().to_string();
        let mut sessions = Vec::new();
        for path in transcript_files(&project_dir.join("agent-transcripts")) {
            if let Some(summary) = summarize(&path, &slug) {
                sessions.push(summary);
            }
        }
        if sessions.is_empty() {
            continue;
        }
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        let cwd = sessions.iter().find_map(|session| session.cwd.clone());
        let label = cwd
            .as_deref()
            .map(label_from_cwd)
            .unwrap_or_else(|| slug.clone());
        projects.push((
            ProjectRef {
                key: slug,
                cwd,
                label,
            },
            sessions,
        ));
    }
    Ok(projects)
}

pub fn read_session(inst: &Installation, locator: &SessionLocator) -> Result<CanonicalSession> {
    let root = PathBuf::from(&inst.store_root);
    let path = resolve_transcript(&root, locator)?;
    let file = std::fs::File::open(&path)?;
    let mut timeline = Vec::new();
    let mut cwd = None;
    let mut invalid = 0usize;
    for (index, line) in std::io::BufReader::new(file).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            invalid += 1;
            continue;
        };
        if cwd.is_none() {
            cwd = record["cwd"].as_str().map(str::to_string);
        }
        if let Some(turn) = turn_from(&record, index) {
            timeline.push(turn);
        }
    }

    let mut losses = vec![LossNote {
        code: LossCode::ToolPairingIncomplete,
        detail: "Cursor transcripts store tool calls without results".into(),
        turn_id: None,
    }];
    if invalid > 0 {
        losses.push(LossNote {
            code: LossCode::UnknownRecord,
            detail: format!("{invalid} unreadable transcript line(s) skipped"),
            turn_id: None,
        });
    }
    losses.push(LossNote {
        code: LossCode::UsageUnavailable,
        detail: "Cursor agent transcripts do not record token usage".into(),
        turn_id: None,
    });

    let cwd = cwd.unwrap_or_default();
    let title = timeline.iter().find_map(|turn| {
        if turn.role != Role::User || turn.is_meta {
            return None;
        }
        turn.blocks.iter().find_map(|block| match block {
            Block::Text { text } => {
                let cleaned = text.trim();
                if cleaned.is_empty() {
                    None
                } else {
                    let mut title: String = cleaned.chars().take(90).collect();
                    if cleaned.chars().count() > 90 {
                        title.push('…');
                    }
                    Some(title)
                }
            }
            _ => None,
        })
    });

    Ok(CanonicalSession {
        ir_version: IR_VERSION,
        identity: SessionIdentity {
            portal_id: uuid::Uuid::now_v7().to_string(),
            native_id: locator.native_id.clone(),
            agent_id: ID.into(),
            store_path: path.display().to_string(),
            agent_version: inst.version.clone(),
            read_at: Utc::now(),
        },
        workspace: Workspace {
            cwd_normalized: if cwd.is_empty() {
                String::new()
            } else {
                portal_core::util::paths::normalize_cwd(&cwd)
            },
            project_label: if cwd.is_empty() {
                String::new()
            } else {
                label_from_cwd(&cwd)
            },
            cwd,
            git_branch: None,
        },
        title,
        timeline,
        attachments: Vec::new(),
        usage: UsageTotals::default(),
        losses,
        fidelity: Fidelity::Partial,
    })
}

fn transcript_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let Ok(nested) = std::fs::read_dir(&path) else {
                continue;
            };
            for file in nested.flatten() {
                let file = file.path();
                if is_transcript(&file) {
                    out.push(file);
                }
            }
        } else if is_transcript(&path) {
            out.push(path);
        }
    }
    out
}

fn is_transcript(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| uuid::Uuid::parse_str(stem).is_ok())
}

fn summarize(path: &Path, slug: &str) -> Option<SessionSummary> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 {
        return None;
    }
    let native_id = path.file_stem()?.to_str()?.to_string();
    let modified = meta.modified().ok().map(DateTime::<Utc>::from);
    let mut title = None;
    let mut cwd = None;
    let mut lines = 0u32;
    if let Ok(file) = std::fs::File::open(path) {
        for line in std::io::BufReader::new(file).lines().take(40) {
            let Ok(line) = line else { continue };
            let Ok(record) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            lines += 1;
            if cwd.is_none() {
                cwd = record["cwd"].as_str().map(str::to_string);
            }
            if title.is_none() && role_of(&record) == Some(Role::User) {
                title = first_text(&record);
            }
        }
    }
    let maybe_live = meta
        .modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|elapsed| elapsed.as_secs() < 120);
    Some(SessionSummary {
        agent_id: ID.into(),
        native_id,
        project_key: slug.into(),
        title,
        cwd,
        git_branch: None,
        model: None,
        created_at: None,
        updated_at: modified,
        message_count: Some(lines),
        message_count_exact: false,
        size_bytes: meta.len(),
        store_path: path.display().to_string(),
        maybe_live,
    })
}

fn resolve_transcript(root: &Path, locator: &SessionLocator) -> Result<PathBuf> {
    if let Some(hint) = &locator.store_path {
        if hint.starts_with(root) && hint.is_file() {
            return Ok(hint.clone());
        }
    }
    let entries = std::fs::read_dir(root)?;
    for project in entries.flatten().filter(|entry| entry.path().is_dir()) {
        for path in transcript_files(&project.path().join("agent-transcripts")) {
            if path.file_stem().and_then(|stem| stem.to_str()) == Some(locator.native_id.as_str()) {
                return Ok(path);
            }
        }
    }
    Err(PortalError::Other(format!(
        "cursor transcript {} not found under {}",
        locator.native_id,
        root.display()
    )))
}

fn turn_from(record: &Value, index: usize) -> Option<Turn> {
    if record["type"].as_str() == Some("turn_ended") {
        return None;
    }
    let role = role_of(record)?;
    let blocks = content_blocks(record);
    if blocks.is_empty() {
        return None;
    }
    Some(Turn {
        id: format!("L{}", index + 1),
        parent_id: None,
        role,
        timestamp: None,
        model: None,
        is_meta: false,
        blocks,
        usage: None,
        raw: None,
    })
}

fn role_of(record: &Value) -> Option<Role> {
    let role = record["role"]
        .as_str()
        .or_else(|| record["type"].as_str())?;
    match role {
        "user" => Some(Role::User),
        "assistant" => Some(Role::Assistant),
        _ => None,
    }
}

fn content_blocks(record: &Value) -> Vec<Block> {
    let Some(content) = record
        .pointer("/message/content")
        .or_else(|| record.get("content"))
    else {
        return Vec::new();
    };
    if let Some(text) = content.as_str() {
        return (!text.trim().is_empty())
            .then(|| Block::Text {
                text: text.to_string(),
            })
            .into_iter()
            .collect();
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| match item["type"].as_str() {
            Some("text") => {
                let text = item["text"].as_str().unwrap_or("").to_string();
                (!text.trim().is_empty()).then_some(Block::Text { text })
            }
            Some("tool_use") => Some(Block::ToolCall {
                call_id: item["id"].as_str().unwrap_or("").to_string(),
                name: item["name"].as_str().unwrap_or("").to_string(),
                arguments: item.get("input").cloned().unwrap_or(Value::Null),
            }),
            _ => None,
        })
        .collect()
}

fn first_text(record: &Value) -> Option<String> {
    content_blocks(record)
        .into_iter()
        .find_map(|block| match block {
            Block::Text { text } => {
                let cleaned = text.trim();
                if cleaned.is_empty() {
                    None
                } else {
                    let mut title: String = cleaned.chars().take(90).collect();
                    if cleaned.chars().count() > 90 {
                        title.push('…');
                    }
                    Some(title)
                }
            }
            _ => None,
        })
}
