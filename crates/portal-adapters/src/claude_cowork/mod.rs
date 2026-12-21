//! Claude Cowork adapter.
//!
//! Cowork has two stores. Legacy local sessions live below Claude Desktop's
//! `local-agent-mode-sessions` directory as metadata JSON plus an `audit.jsonl`
//! transcript. Current Cowork sessions run remotely; Claude Desktop retains a
//! folder grant map and Chromium HTTP-cache entries for session metadata,
//! history, and the live SSE stream. The remote cache is useful but evictable,
//! so this adapter deliberately advertises partial, read-only support.

mod cache;
mod read;

use std::path::{Path, PathBuf};

use portal_core::adapter::{AgentAdapter, HostEnv, SessionLocator};
use portal_core::dto::{
    Capabilities, Installation, ProjectRef, SessionSummary, StoreKind, SupportLevel,
};
use portal_core::error::Result;
use portal_core::ir::CanonicalSession;

pub const ID: &str = "claude-cowork";

pub struct ClaudeCoworkAdapter;

impl AgentAdapter for ClaudeCoworkAdapter {
    fn id(&self) -> &'static str {
        ID
    }

    fn display_name(&self) -> &'static str {
        "Claude Cowork"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            store_kind: StoreKind::CloudApi,
            read: SupportLevel::Partial,
            write_native: SupportLevel::None,
            watch: true,
            launch_resume: false,
            launch_new: false,
            context_tokens: None,
            write_confidence: None,
            version_range_tested: "Claude Desktop 1.21459.x".into(),
            notes: vec![
                "Reads legacy local sessions and cached remote Cowork sessions".into(),
                "On Windows, finds the Store app under %LOCALAPPDATA%\\Claude-Data and the older %APPDATA%\\Claude location".into(),
                "Remote history may disappear when Claude Desktop evicts its HTTP cache".into(),
                "Remote cache parsing is experimental and version-gated by fixtures".into(),
                "Native Cowork store writes are disabled".into(),
            ],
        }
    }

    fn detect(&self, env: &HostEnv) -> Option<Installation> {
        if let Some(configured) = env.store_overrides.get(ID) {
            if configured.is_dir() {
                return Some(Installation {
                    cli_path: desktop_app_path(),
                    version: None,
                    store_root: configured.display().to_string(),
                });
            }
        }
        let roots = discover_roots(&env.home);
        let primary = roots.into_iter().next()?;
        Some(Installation {
            cli_path: desktop_app_path(),
            version: None,
            store_root: primary.display().to_string(),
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

#[cfg(target_os = "macos")]
fn default_root(home: &std::path::Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("Claude")
}

#[cfg(target_os = "windows")]
fn default_root(home: &std::path::Path) -> PathBuf {
    home.join("AppData").join("Roaming").join("Claude")
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn default_root(home: &std::path::Path) -> PathBuf {
    home.join(".config").join("Claude")
}

#[cfg(target_os = "macos")]
fn desktop_app_path() -> Option<String> {
    let path = PathBuf::from("/Applications/Claude.app");
    path.is_dir().then(|| path.display().to_string())
}

#[cfg(not(target_os = "macos"))]
fn desktop_app_path() -> Option<String> {
    None
}

/// Claude Desktop data roots under a home directory.
///
/// The Microsoft Store app no longer uses `%APPDATA%\Claude`. Current installs
/// keep Cowork data in `%LOCALAPPDATA%\Claude-Data\claude_<publisher>\`, which
/// contains `local-agent-mode-sessions` and `claude-code-sessions`. Older
/// installs still use Roaming or the MSIX `LocalCache\Roaming\Claude` redirect.
/// Every candidate that actually holds a store is returned; the legacy path
/// stays in the list when it does.
pub(crate) fn discover_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let claude_data = home.join("AppData").join("Local").join("Claude-Data");
    push_root(&mut roots, &claude_data);
    if let Ok(entries) = std::fs::read_dir(&claude_data) {
        for entry in entries.flatten() {
            push_root(&mut roots, &entry.path());
        }
    }
    push_root(&mut roots, &default_root(home));
    push_root(
        &mut roots,
        &home.join("AppData").join("Roaming").join("Claude"),
    );
    let packages = home.join("AppData").join("Local").join("Packages");
    if let Ok(entries) = std::fs::read_dir(&packages) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(name.starts_with("Claude_") || name.starts_with("AnthropicPBC.Claude_")) {
                continue;
            }
            push_root(
                &mut roots,
                &entry
                    .path()
                    .join("LocalCache")
                    .join("Roaming")
                    .join("Claude"),
            );
        }
    }
    roots
}

/// Roots to read for an installation. A configured store is always included.
/// When it is one of the standard locations under a home directory, the other
/// standard ones are too, so a Store install and an older Roaming install are
/// both visible. A custom store is read alone, wherever it is.
pub(crate) fn store_roots(configured: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = infer_home(configured) {
        let standard = discover_roots(&home);
        if standard.iter().any(|root| root == configured) {
            for root in standard {
                push_unique(&mut roots, root);
            }
        }
    }
    if looks_like_claude_root(configured) {
        push_unique(&mut roots, configured.to_path_buf());
    }
    if roots.is_empty() && configured.is_dir() {
        roots.push(configured.to_path_buf());
    }
    roots
}

fn infer_home(path: &Path) -> Option<PathBuf> {
    let mut current = path.to_path_buf();
    loop {
        if let Some(name) = current.file_name().and_then(|value| value.to_str()) {
            if name == "AppData" || name == ".config" || name == "Library" {
                return current.parent().map(Path::to_path_buf);
            }
        }
        if !current.pop() {
            return None;
        }
    }
}

fn looks_like_claude_root(path: &Path) -> bool {
    path.join("local-agent-mode-sessions").is_dir()
        || path.join("claude-code-sessions").is_dir()
        || path.join("Cache").join("Cache_Data").is_dir()
}

fn push_root(roots: &mut Vec<PathBuf>, path: &Path) {
    if looks_like_claude_root(path) {
        push_unique(roots, path.to_path_buf());
    }
}

fn push_unique(roots: &mut Vec<PathBuf>, path: PathBuf) {
    if !roots.iter().any(|existing| existing == &path) {
        roots.push(path);
    }
}
