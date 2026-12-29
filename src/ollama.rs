use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, Serialize)]
pub struct EngineStatus {
    pub online: bool,
    pub ready: bool,
    pub endpoint: String,
    pub model: String,
    pub model_available: bool,
    pub available_models: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct OllamaClient {
    http: Client,
    base_url: String,
    model: String,
    prompt: String,
    timeout: Duration,
}

#[derive(Deserialize)]
struct TagsResponse {
    #[serde(default)]
    models: Vec<TagModel>,
}

#[derive(Deserialize)]
struct TagModel {
    name: String,
}

#[derive(Deserialize)]
struct GenerateResponse {
    #[serde(default)]
    response: String,
    #[serde(default)]
    error: Option<String>,
}

impl OllamaClient {
    pub fn new(
        base_url: String,
        model: String,
        prompt: String,
        timeout: Duration,
    ) -> Result<Self, String> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(timeout)
            .build()
            .map_err(|error| format!("Could not create HTTP client: {error}"))?;
        Ok(Self {
            http,
            base_url,
            model,
            prompt,
            timeout,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn endpoint(&self) -> &str {
        &self.base_url
    }

    /// Check whether Ollama is reachable and the configured model is pulled.
    pub async fn status(&self) -> EngineStatus {
        let mut status = EngineStatus {
            online: false,
            ready: false,
            endpoint: self.base_url.clone(),
            model: self.model.clone(),
            model_available: false,
            available_models: Vec::new(),
            error: None,
        };

        let url = format!("{}/api/tags", self.base_url);
        let response = match self
            .http
            .get(&url)
            .timeout(Duration::from_secs(4))
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                status.error = Some(if error.is_timeout() {
                    "Ollama did not respond in time.".to_string()
                } else if error.is_connect() {
                    format!("Could not connect to Ollama at {}.", self.base_url)
                } else {
                    format!("Ollama request failed: {error}")
                });
                return status;
            }
        };

        let http_status = response.status();
        if !http_status.is_success() {
            let body = response.text().await.unwrap_or_default();
            status.error = Some(format!(
                "Ollama returned HTTP {}: {}",
                http_status.as_u16(),
                truncate(body.trim(), 200)
            ));
            return status;
        }

        let tags: TagsResponse = match response.json().await {
            Ok(tags) => tags,
            Err(error) => {
                status.error = Some(format!("Unexpected response from Ollama: {error}"));
                return status;
            }
        };

        let mut models: Vec<String> = tags.models.into_iter().map(|model| model.name).collect();
        models.sort();
        models.dedup();
        status.online = true;
        status.model_available = models
            .iter()
            .any(|available| model_matches(available, &self.model));
        status.ready = status.model_available;
        if !status.model_available {
            status.error = Some(format!(
                "Model '{}' is not pulled in Ollama. Run: ollama pull {}",
                self.model, self.model
            ));
        }
        models.truncate(24);
        status.available_models = models;
        status
    }

    /// Send one preprocessed image to Ollama and return the raw text response.
    pub async fn transcribe(&self, jpeg: &[u8]) -> Result<String, String> {
        let body = json!({
            "model": self.model,
            "prompt": self.prompt,
            "images": [STANDARD.encode(jpeg)],
            "stream": false,
            "options": { "temperature": 0 }
        });
        let url = format!("{}/api/generate", self.base_url);
        let response = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    format!(
                        "Ollama timed out after {}s while transcribing this image.",
                        self.timeout.as_secs()
                    )
                } else if error.is_connect() {
                    format!("Could not connect to Ollama at {}.", self.base_url)
                } else {
                    format!("Ollama request failed: {error}")
                }
            })?;

        let http_status = response.status();
        let raw_body = response
            .text()
            .await
            .map_err(|error| format!("Could not read Ollama response: {error}"))?;

        if !http_status.is_success() {
            let message = serde_json::from_str::<GenerateResponse>(&raw_body)
                .ok()
                .and_then(|parsed| parsed.error)
                .unwrap_or_else(|| truncate(raw_body.trim(), 400).to_string());
            return Err(format!(
                "Ollama returned HTTP {}: {}",
                http_status.as_u16(),
                message
            ));
        }

        let parsed: GenerateResponse = serde_json::from_str(&raw_body)
            .map_err(|error| format!("Invalid JSON from Ollama: {error}"))?;
        if let Some(error) = parsed.error {
            return Err(format!("Ollama error: {error}"));
        }
        Ok(parsed.response)
    }
}

fn model_matches(available: &str, wanted: &str) -> bool {
    if available == wanted {
        return true;
    }
    if !wanted.contains(':') && available == format!("{wanted}:latest") {
        return true;
    }
    false
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_models_with_and_without_latest_tag() {
        assert!(model_matches("qwen3.5:4b", "qwen3.5:4b"));
        assert!(model_matches("qwen3.5:latest", "qwen3.5"));
        assert!(!model_matches("qwen3.5:4b", "qwen3.5"));
        assert!(!model_matches("qwen3.5:4b-8k", "qwen3.5:4b"));
    }
}
