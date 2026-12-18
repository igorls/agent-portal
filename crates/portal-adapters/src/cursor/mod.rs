//! Cursor agent transcripts (read-only).
//!
//! The CLI and the editor both append transcripts at
//! `~/.cursor/projects/<slug>/agent-transcripts/<uuid>/<uuid>.jsonl`.
//! The slug is the workspace path with separators turned into `-`, and it
//! cannot be turned back into a path. Each line is
//! `{"role":"user"|"assistant","message":{"content":[…]}}` with `text` and
//! `tool_use` blocks, or a `turn_ended` marker. Headless runs since early
//! 2026 also write Claude Code-shaped `type` records in the same files.
//! Tool results and timestamps are not in this format.
//!
//! `~/.cursor/acp-sessions` is a different store and is not read here.

mod read;

use portal_core::adapter::{AgentAdapter, HostEnv, SessionLocator};
use portal_core::dto::{
    Capabilities, Installation, ProjectRef, SessionSummary, StoreKind, SupportLevel,
};
use portal_core::error::Result;
use portal_core::ir::CanonicalSession;
use portal_core::util::paths::{cli_version, find_cli};

pub const ID: &str = "cursor";

pub struct CursorAdapter;

impl AgentAdapter for CursorAdapter {
    fn id(&self) -> &'static str {
        ID
    }

    fn display_name(&self) -> &'static str {
        "Cursor"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            store_kind: StoreKind::JsonlPerSession,
            read: SupportLevel::Partial,
            write_native: SupportLevel::None,
            watch: true,
            launch_resume: false,
            launch_new: false,
            context_tokens: None,
            write_confidence: None,
            version_range_tested: "CLI transcripts, editor 3.25 layout".into(),
            notes: vec![
                "Reads ~/.cursor/projects/<slug>/agent-transcripts".into(),
                "The project slug is not reversible to a workspace path".into(),
                "Tool results and timestamps are not stored in these transcripts".into(),
                "ACP sessions under ~/.cursor/acp-sessions are not read".into(),
            ],
        }
    }

    fn detect(&self, env: &HostEnv) -> Option<Installation> {
        let store_root = env.store_root(ID, env.home.join(".cursor").join("projects"));
        let cli = find_cli(&env.path_dirs, "cursor");
        if !store_root.is_dir() && cli.is_none() {
            return None;
        }
        let version = cli.as_deref().and_then(|c| cli_version(c, "--version"));
        Some(Installation {
            cli_path: cli.map(|p| p.display().to_string()),
            version,
            store_root: store_root.display().to_string(),
        })
    }

    fn list_projects(&self, inst: &Installation) -> Result<Vec<ProjectRef>> {
        Ok(read::snapshot(inst)?
            .into_iter()
            .map(|(project, _)| project)
            .collect())
    }

    fn list_sessions(
        &self,
        inst: &Installation,
        project: &ProjectRef,
    ) -> Result<Vec<SessionSummary>> {
        Ok(read::snapshot(inst)?
            .into_iter()
            .find(|(candidate, _)| candidate.key == project.key)
            .map(|(_, sessions)| sessions)
            .unwrap_or_default())
    }

    fn snapshot(&self, inst: &Installation) -> Result<Vec<(ProjectRef, Vec<SessionSummary>)>> {
        read::snapshot(inst)
    }

    fn read_session(
        &self,
        inst: &Installation,
        locator: &SessionLocator,
    ) -> Result<CanonicalSession> {
        read::read_session(inst, locator)
    }
}
