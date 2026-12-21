//! Antigravity enumeration index: conversation_id -> {title, workspace}.
//!
//! Three plaintext sources feed it:
//! - the IDE protobuf `antigravity/agyhub_summaries_proto.pb`
//! - the IDE SQLite `antigravity/conversation_summaries.db` (parent + depth)
//! - the CLI SQLite `antigravity-cli/conversation_summaries.db`
//!
//! `parent_conversation_id` is `NOT NULL DEFAULT ''`. An absent parent is the
//! empty string, never NULL. Only a non-empty parent, or `nesting_depth > 0`,
//! marks a child trajectory (swarm worktrees and subagent worktrees). A SQLite
//! row is authoritative over the protobuf role heuristic, and a blank parent
//! in either database does not hide a top-level conversation.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use portal_core::util::paths::file_uri_to_path;

use super::proto::Msg;

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub title: Option<String>,
    pub workspace: Option<String>,
    pub updated_ms: Option<i64>,
    pub step_count: Option<u32>,
    /// A subagent conversation (has a parent / an agent role) — hidden from the
    /// board like Claude's sidechains.
    pub is_subagent: bool,
}

pub type Index = HashMap<String, Summary>;

fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.as_bytes()[8] == b'-' && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Build the index from all available summary sources under `~/.gemini`.
pub fn build_index(gemini: &Path) -> Index {
    let mut index = Index::new();
    parse_ide_pb(
        &gemini.join("antigravity").join("agyhub_summaries_proto.pb"),
        &mut index,
    );

    // CLI first, then the IDE database, so IDE metadata wins when both have a
    // row. A child flag in either database sticks: a blank CLI parent must not
    // un-hide a swarm or subagent trajectory the IDE database recorded, and a
    // blank parent must not hide a top-level IDE conversation.
    let cli_rows = read_summary_db(
        &gemini
            .join("antigravity-cli")
            .join("conversation_summaries.db"),
    );
    let ide_rows = read_summary_db(&gemini.join("antigravity").join("conversation_summaries.db"));
    let mut sqlite: HashMap<String, Summary> = HashMap::new();
    for (id, summary) in cli_rows {
        sqlite.insert(id, summary);
    }
    for (id, summary) in ide_rows {
        match sqlite.remove(&id) {
            Some(cli) => {
                sqlite.insert(id, prefer_summary(summary, cli));
            }
            None => {
                sqlite.insert(id, summary);
            }
        }
    }
    for (id, summary) in sqlite {
        // SQLite parent/depth replaces the protobuf role heuristic.
        index.insert(id, summary);
    }
    index
}

/// IDE fields win; CLI fills gaps. A child recorded by either source stays hidden.
fn prefer_summary(ide: Summary, cli: Summary) -> Summary {
    Summary {
        title: ide.title.or(cli.title),
        workspace: ide.workspace.or(cli.workspace),
        updated_ms: ide.updated_ms.or(cli.updated_ms),
        step_count: ide.step_count.or(cli.step_count),
        is_subagent: ide.is_subagent || cli.is_subagent,
    }
}

/// The IDE protobuf: a flat list of conversation entries. Each entry
/// (a submessage) carries a uuid id, a title, and a `file:///` workspace uri;
/// subagents additionally carry an agent role name. Field numbers vary, so we
/// extract by shape: within each entry submessage, the uuid string is the id,
/// the first `file:///` is the workspace, and the first plain non-uri/non-uuid
/// string is the title.
fn parse_ide_pb(path: &Path, index: &mut Index) {
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let top = Msg::decode(&bytes);
    for (_, val) in &top.fields {
        let entry = val.as_msg();
        if entry.fields.is_empty() {
            continue;
        }
        let mut strings = Vec::new();
        entry.strings(&mut strings);
        let id = strings.iter().find(|s| is_uuid(s)).cloned();
        let Some(id) = id else { continue };
        let workspace = strings
            .iter()
            .find(|s| s.starts_with("file:///"))
            .and_then(|u| file_uri_to_path(u));
        // title: first plain string that isn't a uuid, uri, url, or a lone keyword
        let title = strings
            .iter()
            .find(|s| {
                !is_uuid(s)
                    && !s.starts_with("file:")
                    && !s.starts_with("http")
                    && s.contains(' ')
                    && s.len() > 4
            })
            .cloned();
        // an agent role like "research"/"browser" near the top marks a subagent
        let is_subagent = strings.iter().take(4).any(|s| {
            matches!(
                s.as_str(),
                "research" | "browser" | "planner" | "coder" | "reviewer"
            )
        });
        index.entry(id).or_insert(Summary {
            title,
            workspace,
            updated_ms: None,
            step_count: None,
            is_subagent,
        });
    }
}

fn read_summary_db(path: &Path) -> Vec<(String, Summary)> {
    if !path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Vec::new();
    };
    conn.busy_timeout(std::time::Duration::from_secs(2)).ok();
    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, title, workspace_uris, last_modified_time, step_count, parent_conversation_id, nesting_depth FROM conversation_summaries",
    ) else {
        return Vec::new();
    };
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<i64>>(3).unwrap_or(None),
            r.get::<_, Option<i64>>(4).unwrap_or(None),
            r.get::<_, Option<String>>(5).unwrap_or(None),
            r.get::<_, Option<i64>>(6).unwrap_or(None),
        ))
    });
    let Ok(rows) = rows else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows.flatten() {
        let (id, title, ws, modified, steps, parent, depth) = row;
        // workspace_uris may be a JSON array of uris; take the first file:/// one
        let workspace = ws
            .as_deref()
            .and_then(first_workspace_uri)
            .and_then(|u| file_uri_to_path(&u));
        out.push((
            id,
            Summary {
                title: title.filter(|t| !t.is_empty()),
                workspace,
                updated_ms: modified,
                step_count: steps.map(|s| s as u32),
                is_subagent: summary_is_child(parent.as_deref(), depth),
            },
        ));
    }
    out
}

/// A child trajectory has a real parent id or a positive nesting depth.
///
/// The column is `NOT NULL DEFAULT ''`, so rusqlite yields `Some("")` for an
/// absent parent. `Option::is_some` is true for that empty string and must
/// not be used here.
fn summary_is_child(parent: Option<&str>, depth: Option<i64>) -> bool {
    let has_parent = parent.is_some_and(|value| !value.trim().is_empty());
    has_parent || depth.unwrap_or(0) > 0
}

fn first_workspace_uri(raw: &str) -> Option<String> {
    // raw may be `["file:///p:/x"]` or a bare `file:///p:/x`
    if let Some(start) = raw.find("file:///") {
        let tail = &raw[start..];
        let end = tail.find(['"', ']', ',']).unwrap_or(tail.len());
        return Some(tail[..end].to_string());
    }
    None
}
