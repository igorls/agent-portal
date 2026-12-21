//! Unified model client supporting Ollama and OpenAI-compatible endpoints.
//!
//! Provides text completion, health probing, and high-level tasks:
//! - Session naming (`title`)
//! - Handoff brief rewriting (`enrich`)
//! - Session history compaction (`compact`)

use std::time::Duration;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::migration::ollama;
use crate::settings::{ModelLaneConfig, ModelProviderKind};

#[derive(Debug, Clone, Serialize, Deserialize, TS, PartialEq, Eq)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct ModelLaneProbe {
    pub available: bool,
    pub error: Option<String>,
    pub models: Vec<String>,
    pub model_present: bool,
}

pub fn chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

pub fn models_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        let prefix = trimmed.strip_suffix("/chat/completions").unwrap_or(trimmed);
        format!("{prefix}/models")
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/models")
    } else {
        format!("{trimmed}/v1/models")
    }
}

/// Probe the target model lane for connectivity and available models.
pub fn probe_lane(lane: &ModelLaneConfig) -> ModelLaneProbe {
    match lane.provider {
        ModelProviderKind::Ollama => {
            let status = ollama::status(&lane.base_url);
            let model_trimmed = lane.model.trim();
            let model_present = if model_trimmed.is_empty() {
                false
            } else {
                status
                    .models
                    .iter()
                    .any(|m| m == model_trimmed || m.starts_with(&format!("{model_trimmed}:")))
            };
            ModelLaneProbe {
                available: status.available,
                error: if status.available {
                    None
                } else {
                    Some("Ollama server unreachable".into())
                },
                models: status.models,
                model_present,
            }
        }
        ModelProviderKind::Openai => probe_openai(lane),
    }
}

fn probe_openai(lane: &ModelLaneConfig) -> ModelLaneProbe {
    let url = models_url(&lane.base_url);
    let mut req = ureq::get(&url).timeout(Duration::from_secs(4));
    if let Some(key) = &lane.api_key {
        let key_trimmed = key.trim();
        if !key_trimmed.is_empty() {
            req = req.set("Authorization", &format!("Bearer {key_trimmed}"));
        }
    }

    match req.call() {
        Ok(resp) => {
            let models = if let Ok(json) = resp.into_json::<serde_json::Value>() {
                json.get("data")
                    .and_then(|d| d.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                item.get("id").and_then(|id| id.as_str()).map(String::from)
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            let model_trimmed = lane.model.trim();
            let model_present = if model_trimmed.is_empty() {
                false
            } else if models.is_empty() {
                // If /v1/models returned an empty list or wasn't an array, assume the model is valid if specified
                true
            } else {
                models.iter().any(|m| m == model_trimmed)
            };

            ModelLaneProbe {
                available: true,
                error: None,
                models,
                model_present,
            }
        }
        Err(ureq::Error::Status(code, resp)) => {
            if code == 401 || code == 403 {
                ModelLaneProbe {
                    available: false,
                    error: Some(format!("Authentication failed (HTTP {code})")),
                    models: vec![],
                    model_present: false,
                }
            } else if code == 404 || code == 405 {
                // Some OpenAI-compatible servers (or proxies) do not implement GET /v1/models,
                // but the server is reachable.
                let model_trimmed = lane.model.trim();
                ModelLaneProbe {
                    available: true,
                    error: None,
                    models: vec![],
                    model_present: !model_trimmed.is_empty(),
                }
            } else {
                let msg = resp.into_string().unwrap_or_default();
                let err_msg = if msg.is_empty() {
                    format!("HTTP {code}")
                } else {
                    format!("HTTP {code}: {}", msg.chars().take(200).collect::<String>())
                };
                ModelLaneProbe {
                    available: false,
                    error: Some(err_msg),
                    models: vec![],
                    model_present: false,
                }
            }
        }
        Err(ureq::Error::Transport(transport)) => ModelLaneProbe {
            available: false,
            error: Some(transport.to_string()),
            models: vec![],
            model_present: false,
        },
    }
}

/// Send a prompt through the configured model lane.
pub fn generate_text(
    lane: &ModelLaneConfig,
    system: &str,
    prompt: &str,
    timeout_secs: u64,
) -> Option<String> {
    if lane.model.trim().is_empty() {
        return None;
    }
    match lane.provider {
        ModelProviderKind::Ollama => {
            let body = serde_json::json!({
                "model": lane.model.trim(),
                "system": system,
                "prompt": prompt,
                "stream": false,
                "think": false,
                "options": { "temperature": 0.1 }
            });
            let url = format!(
                "{}/api/generate",
                lane.base_url.trim().trim_end_matches('/')
            );
            let resp = ureq::post(&url)
                .timeout(Duration::from_secs(timeout_secs))
                .send_json(body)
                .ok()?;
            let json: serde_json::Value = resp.into_json().ok()?;
            let text = json.get("response")?.as_str()?.trim();
            (!text.is_empty()).then(|| strip_code_fence(text))
        }
        ModelProviderKind::Openai => {
            let url = chat_completions_url(&lane.base_url);
            let mut req = ureq::post(&url).timeout(Duration::from_secs(timeout_secs));
            if let Some(key) = &lane.api_key {
                let key_trimmed = key.trim();
                if !key_trimmed.is_empty() {
                    req = req.set("Authorization", &format!("Bearer {key_trimmed}"));
                }
            }
            let body = serde_json::json!({
                "model": lane.model.trim(),
                "messages": [
                    { "role": "system", "content": system },
                    { "role": "user", "content": prompt }
                ],
                "temperature": 0.1,
                "stream": false
            });
            let resp = req.send_json(body).ok()?;
            let json: serde_json::Value = resp.into_json().ok()?;
            let text = extract_openai_text(&json)?;
            (!text.is_empty()).then(|| strip_code_fence(&text))
        }
    }
}

fn extract_openai_text(json: &serde_json::Value) -> Option<String> {
    let choice = json.get("choices")?.as_array()?.first()?;
    let content = choice.pointer("/message/content")?;
    if let Some(text) = content.as_str() {
        return Some(text.trim().to_string());
    }
    if let Some(arr) = content.as_array() {
        let mut combined = String::new();
        for block in arr {
            if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                combined.push_str(text);
            }
        }
        let trimmed = combined.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

const BRIEF_SYSTEM_PROMPT: &str = "\
You are a technical editor. You are given a machine-generated handoff brief that \
transfers a coding session from one AI coding agent to another. Rewrite it into a \
clear, well-organized markdown handoff for the receiving agent.

Rules:
- Preserve every fact: goal, file paths, commands, tool names, and next steps. Do NOT invent anything.
- Keep all file paths and commands verbatim, in backticks.
- Be concise and skimmable. Use short sections and bullet lists.
- Do not add preamble, sign-off, or commentary about the rewrite itself.
- Output only the finished markdown brief.";

/// Rewrite the deterministic brief with the configured handoff model.
pub fn enrich(lane: &ModelLaneConfig, deterministic_brief: &str) -> Option<String> {
    let text = generate_text(
        lane,
        BRIEF_SYSTEM_PROMPT,
        &format!("Rewrite this handoff brief:\n\n{deterministic_brief}"),
        90,
    )?;
    if text.len() < 40 {
        return None;
    }
    Some(text)
}

/// Improve an extractive compaction summary with the configured handoff/compaction model.
pub fn compact(lane: &ModelLaneConfig, deterministic: &str) -> Option<String> {
    let generated = generate_text(
        lane,
        "Summarize coding-session history for a successor agent. Preserve goals, decisions, file paths, commands, failures, completed work, and next steps. Never invent facts. Output only a concise markdown summary.",
        deterministic,
        90,
    )?;
    Some(generated.chars().take(24_000).collect())
}

/// Generate a short title describing the work at the current tail.
pub fn title(lane: &ModelLaneConfig, recent_activity: &str) -> Option<String> {
    let text = generate_text(
        lane,
        "Name the current coding task from its recent activity. Return only a specific 3-8 word title, no quotes, punctuation suffix, or explanation. Describe the latest work, not the initial request.",
        recent_activity,
        30,
    )?;
    let title = text
        .lines()
        .next()?
        .trim()
        .trim_matches(['\"', '\'', '`'])
        .to_string();
    if title.len() < 3 || title.len() > 80 {
        None
    } else {
        Some(title)
    }
}

pub fn strip_code_fence(text: &str) -> String {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let rest = rest.strip_prefix("markdown").unwrap_or(rest);
        if let Some(inner) = rest.trim_start().strip_suffix("```") {
            return inner.trim().to_string();
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_completions_url_normalizes_correctly() {
        assert_eq!(
            chat_completions_url("http://localhost:1234"),
            "http://localhost:1234/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://localhost:1234/"),
            "http://localhost:1234/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://localhost:1234/v1"),
            "http://localhost:1234/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://localhost:1234/v1/"),
            "http://localhost:1234/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.openai.com/v1/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
    }

    #[test]
    fn models_url_normalizes_correctly() {
        assert_eq!(
            models_url("http://localhost:1234"),
            "http://localhost:1234/v1/models"
        );
        assert_eq!(
            models_url("http://localhost:1234/v1"),
            "http://localhost:1234/v1/models"
        );
        assert_eq!(
            models_url("https://api.openai.com/v1/chat/completions"),
            "https://api.openai.com/v1/models"
        );
    }

    #[test]
    fn extracts_openai_text_from_string_and_blocks() {
        let json_str = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Refactored session parser"
                }
            }]
        });
        assert_eq!(
            extract_openai_text(&json_str).unwrap(),
            "Refactored session parser"
        );

        let json_blocks = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": [
                        { "type": "text", "text": "Part 1 " },
                        { "type": "text", "text": "Part 2" }
                    ]
                }
            }]
        });
        assert_eq!(extract_openai_text(&json_blocks).unwrap(), "Part 1 Part 2");
    }

    #[test]
    fn test_strip_code_fence() {
        assert_eq!(
            strip_code_fence("```markdown\n# Title\n\nContent\n```"),
            "# Title\n\nContent"
        );
        assert_eq!(
            strip_code_fence("```\nPlain code block\n```"),
            "Plain code block"
        );
    }
}
