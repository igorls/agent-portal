//! Persistent application settings owned by Agent Portal.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{PortalError, Result};
use crate::migration::ollama;
use crate::util::paths::atomic_write;

/// Interactive shell used when Agent Portal opens an agent in a terminal
/// (board quick-launch, resume, migration "Open in terminal").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum LaunchShell {
    /// Platform default: PowerShell 7 → Windows PowerShell → cmd on Windows;
    /// `$SHELL` (else zsh/bash) on macOS/Linux.
    #[default]
    Auto,
    /// PowerShell 7+ (`pwsh`).
    Pwsh,
    /// Windows PowerShell 5.x (`powershell.exe`).
    PowerShell,
    /// Command Prompt (`cmd.exe`).
    Cmd,
    /// Bash (Git Bash / WSL bash on Windows, `/bin/bash` elsewhere).
    Bash,
    /// zsh (macOS/Linux).
    Zsh,
    /// fish (macOS/Linux).
    Fish,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum ModelProviderKind {
    #[default]
    Ollama,
    Openai,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct ModelLaneConfig {
    #[serde(default)]
    pub provider: ModelProviderKind,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key: Option<String>,
}

pub fn default_naming_lane() -> ModelLaneConfig {
    ModelLaneConfig {
        provider: ModelProviderKind::Ollama,
        base_url: ollama::DEFAULT_BASE_URL.into(),
        model: default_naming_model(),
        api_key: None,
    }
}

pub fn default_handoff_lane() -> ModelLaneConfig {
    ModelLaneConfig {
        provider: ModelProviderKind::Ollama,
        base_url: ollama::DEFAULT_BASE_URL.into(),
        model: ollama::DEFAULT_MODEL.into(),
        api_key: None,
    }
}

impl Default for ModelLaneConfig {
    fn default() -> Self {
        default_handoff_lane()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_naming_lane")]
    pub naming_lane: ModelLaneConfig,
    #[serde(default = "default_handoff_lane")]
    pub handoff_lane: ModelLaneConfig,
    #[serde(default = "default_ollama_host")]
    pub ollama_host: String,
    #[serde(default = "default_naming_model")]
    pub ollama_naming_model: String,
    #[serde(default = "default_handoff_model")]
    pub ollama_model: String,
    /// Shell that runs agent CLIs when launching from the board / wizard.
    #[serde(default)]
    pub launch_shell: LaunchShell,
    /// In-process MCP over HTTP on 127.0.0.1 (shares board/FTS/WormDB with GUI).
    #[serde(default = "default_true")]
    pub mcp_http_enabled: bool,
    /// Loopback port; `0` = ephemeral (reported via mcp_http_status after bind).
    #[serde(default = "default_mcp_port")]
    pub mcp_http_port: u16,
    /// Bearer token for `Authorization: Bearer …`. Empty → no auth (loopback only).
    #[serde(default)]
    pub mcp_http_token: String,
    /// Semantic embedder: `hash` (local FNV bag-of-words) or `ollama`.
    #[serde(default = "default_embed_provider")]
    pub embed_provider: String,
    /// Ollama embedding model when `embed_provider == "ollama"`. Empty = unset.
    /// **Changing this (or the provider) requires a full semantic reindex** —
    /// WormDB freezes dimension/embedder_id per namespace.
    #[serde(default)]
    pub ollama_embed_model: String,
}

fn default_ollama_host() -> String {
    ollama::DEFAULT_BASE_URL.into()
}
fn default_handoff_model() -> String {
    ollama::DEFAULT_MODEL.into()
}
fn default_naming_model() -> String {
    ollama::DEFAULT_NAMING_MODEL.into()
}
fn default_true() -> bool {
    true
}
fn default_mcp_port() -> u16 {
    17432
}
fn default_embed_provider() -> String {
    "hash".into()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            naming_lane: default_naming_lane(),
            handoff_lane: default_handoff_lane(),
            ollama_host: default_ollama_host(),
            ollama_naming_model: default_naming_model(),
            ollama_model: default_handoff_model(),
            launch_shell: LaunchShell::Auto,
            mcp_http_enabled: true,
            mcp_http_port: default_mcp_port(),
            mcp_http_token: String::new(),
            embed_provider: default_embed_provider(),
            ollama_embed_model: String::new(),
        }
    }
}

impl AppSettings {
    pub fn validate(&self) -> Result<()> {
        let naming_base = self.naming_lane.base_url.trim();
        if !naming_base.is_empty()
            && !(naming_base.starts_with("http://") || naming_base.starts_with("https://"))
        {
            return Err(PortalError::Other(
                "Naming lane base URL must start with http:// or https://".into(),
            ));
        }

        let handoff_base = self.handoff_lane.base_url.trim();
        if !handoff_base.is_empty()
            && !(handoff_base.starts_with("http://") || handoff_base.starts_with("https://"))
        {
            return Err(PortalError::Other(
                "Handoff lane base URL must start with http:// or https://".into(),
            ));
        }

        let host = self.ollama_host.trim();
        if !host.is_empty() && !(host.starts_with("http://") || host.starts_with("https://")) {
            return Err(PortalError::Other(
                "Ollama host must start with http:// or https://".into(),
            ));
        }
        let prov = self.embed_provider.trim().to_ascii_lowercase();
        if prov != "hash" && prov != "ollama" {
            return Err(PortalError::Other(
                "embed_provider must be \"hash\" or \"ollama\"".into(),
            ));
        }
        if prov == "ollama" && self.ollama_embed_model.trim().is_empty() {
            return Err(PortalError::Other(
                "Ollama embedding model is required when embed provider is ollama".into(),
            ));
        }
        Ok(())
    }

    /// Stable id stored in WormDB `mem_init` / chunk rows.
    ///
    /// Sanitized to WormDB's charset (`[A-Za-z0-9._/-]`, max 128 bytes) so
    /// Ollama tags like `embeddinggemma:latest` do not fail `mem_init`.
    pub fn embedder_id(&self) -> String {
        match self.embed_provider.trim().to_ascii_lowercase().as_str() {
            "ollama" => crate::search::sanitize_embedder_id(&format!(
                "ollama/{}",
                self.ollama_embed_model.trim()
            )),
            _ => crate::search::HASH_EMBEDDER_ID.to_string(),
        }
    }

    pub fn embed_provider_is_ollama(&self) -> bool {
        self.embed_provider.trim().eq_ignore_ascii_case("ollama")
    }
}

pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(app_data_dir: &Path) -> Self {
        Self {
            path: app_data_dir.join("settings.json"),
        }
    }

    pub fn load(&self) -> AppSettings {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|json| {
                let parsed = serde_json::from_str::<serde_json::Value>(&json).ok()?;
                let has_naming_model = parsed.get("ollamaNamingModel").is_some();
                let has_naming_lane = parsed.get("namingLane").is_some();
                let has_handoff_lane = parsed.get("handoffLane").is_some();
                let mut settings = serde_json::from_value::<AppSettings>(parsed).ok()?;
                if !has_naming_model {
                    settings.ollama_naming_model = settings.ollama_model.clone();
                }
                if !has_naming_lane {
                    settings.naming_lane = ModelLaneConfig {
                        provider: ModelProviderKind::Ollama,
                        base_url: settings.ollama_host.clone(),
                        model: settings.ollama_naming_model.clone(),
                        api_key: None,
                    };
                }
                if !has_handoff_lane {
                    settings.handoff_lane = ModelLaneConfig {
                        provider: ModelProviderKind::Ollama,
                        base_url: settings.ollama_host.clone(),
                        model: settings.ollama_model.clone(),
                        api_key: None,
                    };
                }
                Some(settings)
            })
            .unwrap_or_default()
    }

    pub fn save(&self, settings: &AppSettings) -> Result<()> {
        let mut settings = settings.clone();
        settings.naming_lane.base_url = settings
            .naming_lane
            .base_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        settings.naming_lane.model = settings.naming_lane.model.trim().to_string();
        if let Some(ref mut key) = settings.naming_lane.api_key {
            *key = key.trim().to_string();
        }

        settings.handoff_lane.base_url = settings
            .handoff_lane
            .base_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        settings.handoff_lane.model = settings.handoff_lane.model.trim().to_string();
        if let Some(ref mut key) = settings.handoff_lane.api_key {
            *key = key.trim().to_string();
        }

        if settings.naming_lane.model.is_empty()
            || (settings.naming_lane.model == default_naming_model()
                && !settings.ollama_naming_model.is_empty()
                && settings.ollama_naming_model != default_naming_model())
        {
            settings.naming_lane.model = settings.ollama_naming_model.clone();
        } else if settings.naming_lane.provider == ModelProviderKind::Ollama {
            settings.ollama_naming_model = settings.naming_lane.model.clone();
        }

        if settings.handoff_lane.model.is_empty()
            || (settings.handoff_lane.model == default_handoff_model()
                && !settings.ollama_model.is_empty()
                && settings.ollama_model != default_handoff_model())
        {
            settings.handoff_lane.model = settings.ollama_model.clone();
        } else if settings.handoff_lane.provider == ModelProviderKind::Ollama {
            settings.ollama_model = settings.handoff_lane.model.clone();
        }

        if settings.naming_lane.base_url.is_empty()
            || (settings.naming_lane.base_url == default_ollama_host()
                && !settings.ollama_host.is_empty()
                && settings.ollama_host != default_ollama_host())
        {
            settings.naming_lane.base_url = settings.ollama_host.clone();
        } else if settings.naming_lane.provider == ModelProviderKind::Ollama {
            settings.ollama_host = settings.naming_lane.base_url.clone();
        }

        settings.ollama_host = settings
            .ollama_host
            .trim()
            .trim_end_matches('/')
            .to_string();
        settings.ollama_model = settings.ollama_model.trim().to_string();
        settings.ollama_naming_model = settings.ollama_naming_model.trim().to_string();
        settings.embed_provider = settings.embed_provider.trim().to_ascii_lowercase();
        settings.ollama_embed_model = settings.ollama_embed_model.trim().to_string();
        settings.validate()?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes =
            serde_json::to_vec_pretty(&settings).map_err(|e| PortalError::Other(e.to_string()))?;
        atomic_write(&self.path, &bytes)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_persist_and_invalid_hosts_are_rejected() {
        let dir = std::env::temp_dir().join(format!("portal-settings-{}", uuid::Uuid::now_v7()));
        let store = SettingsStore::new(&dir);
        assert_eq!(store.load().launch_shell, LaunchShell::Auto);
        let value = AppSettings {
            ollama_host: "http://model-box:11434".into(),
            ollama_naming_model: "qwen3:0.6b".into(),
            ollama_model: "qwen3:8b".into(),
            launch_shell: LaunchShell::Pwsh,
            ..Default::default()
        };
        store.save(&value).unwrap();
        assert_eq!(store.load().ollama_model, "qwen3:8b");
        assert_eq!(store.load().launch_shell, LaunchShell::Pwsh);
        store
            .save(&AppSettings {
                ollama_model: "qwen3:14b".into(),
                ..value.clone()
            })
            .unwrap();
        assert_eq!(store.load().ollama_model, "qwen3:14b");
        assert!(store
            .save(&AppSettings {
                ollama_host: "model-box".into(),
                ..value
            })
            .is_err());

        std::fs::write(
            &store.path,
            r#"{"ollamaHost":"http://localhost:11434","ollamaModel":"legacy:7b"}"#,
        )
        .unwrap();
        assert_eq!(store.load().ollama_naming_model, "legacy:7b");
        assert_eq!(store.load().launch_shell, LaunchShell::Auto);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn lane_settings_persist_and_migrate_from_legacy() {
        let dir = std::env::temp_dir().join(format!("portal-lanes-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = SettingsStore::new(&dir);
        std::fs::write(
            &store.path,
            r#"{"ollamaHost":"http://localhost:11434","ollamaModel":"gemma:7b","ollamaNamingModel":"qwen:0.5b"}"#,
        )
        .unwrap();
        let loaded = store.load();
        assert_eq!(loaded.naming_lane.model, "qwen:0.5b");
        assert_eq!(loaded.naming_lane.provider, ModelProviderKind::Ollama);
        assert_eq!(loaded.handoff_lane.model, "gemma:7b");
        assert_eq!(loaded.handoff_lane.provider, ModelProviderKind::Ollama);

        let mut updated = loaded.clone();
        updated.naming_lane = ModelLaneConfig {
            provider: ModelProviderKind::Openai,
            base_url: "http://localhost:1234/v1".into(),
            model: "qwen2.5-coder".into(),
            api_key: Some("secret".into()),
        };
        store.save(&updated).unwrap();
        let reloaded = store.load();
        assert_eq!(reloaded.naming_lane.provider, ModelProviderKind::Openai);
        assert_eq!(reloaded.naming_lane.base_url, "http://localhost:1234/v1");
        assert_eq!(reloaded.naming_lane.model, "qwen2.5-coder");
        assert_eq!(reloaded.naming_lane.api_key.as_deref(), Some("secret"));
        std::fs::remove_dir_all(dir).ok();
    }
}
