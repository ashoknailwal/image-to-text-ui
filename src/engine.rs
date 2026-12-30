use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendMode {
    Auto,
    LlamaCpp,
    Ollama,
}

impl BackendMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let normalized = raw.trim().to_ascii_lowercase().replace(['_', '-'], "");
        match normalized.as_str() {
            "" | "auto" | "detect" => Ok(Self::Auto),
            "llama" | "llamacpp" | "llama.cpp" | "llama_cpp" => Ok(Self::LlamaCpp),
            "ollama" => Ok(Self::Ollama),
            other => Err(format!(
                "Unsupported OCR_BACKEND '{other}'. Use auto, llama, or ollama."
            )),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::LlamaCpp => "llama.cpp",
            Self::Ollama => "ollama",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    LlamaCpp,
    Ollama,
}

impl BackendKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::LlamaCpp => "llama.cpp",
            Self::Ollama => "ollama",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct EngineStatus {
    pub online: bool,
    pub ready: bool,
    pub backend: String,
    pub requested_backend: String,
    pub endpoint: String,
    pub model: String,
    pub model_available: bool,
    pub available_models: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct EngineClient {
    http: Client,
    base_url: String,
    mode: BackendMode,
    model: String,
    prompt: String,
    timeout: Duration,
}

#[derive(Deserialize)]
struct OllamaTagsResponse {
    #[serde(default)]
    models: Vec<OllamaTagModel>,
}

#[derive(Deserialize)]
struct OllamaTagModel {
    name: String,
}

#[derive(Deserialize)]
struct OllamaGenerateResponse {
    #[serde(default)]
    response: String,
    #[serde(default)]
    error: Option<String>,
}

impl EngineClient {
    pub fn new(
        base_url: String,
        mode: BackendMode,
        model: String,
        prompt: String,
        timeout: Duration,
    ) -> Result<Self, String> {
        let http = Client::builder()
            .connect_timeout(PROBE_TIMEOUT)
            .timeout(timeout)
            .build()
            .map_err(|error| format!("Could not create the OCR engine HTTP client: {error}"))?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            mode,
            model,
            prompt,
            timeout,
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.base_url
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    async fn probe_json(&self, path: &str) -> Result<(bool, Option<Value>, String), String> {
        let response = self
            .http
            .get(self.url(path))
            .timeout(PROBE_TIMEOUT)
            .send()
            .await
            .map_err(|error| format!("Could not reach {}: {error}", self.base_url))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let parsed = serde_json::from_str::<Value>(&body).ok();
        Ok((status.is_success(), parsed, body))
    }

    async fn auto_detect(&self) -> Result<BackendKind, String> {
        // Ollama exposes /api/tags with a `models` array. llama.cpp does not.
        match self.probe_json("/api/tags").await {
            Ok((true, Some(value), _)) if value.get("models").is_some_and(Value::is_array) => {
                return Ok(BackendKind::Ollama);
            }
            Ok(_) => {}
            Err(error) => return Err(error),
        }

        // llama.cpp exposes /v1/models (OpenAI-compatible), /props, and /health.
        for path in ["/v1/models", "/props"] {
            match self.probe_json(path).await {
                Ok((true, _, _)) => return Ok(BackendKind::LlamaCpp),
                Ok(_) => {}
                Err(error) => return Err(error),
            }
        }
        match self.probe_json("/health").await {
            Ok((success, _, body)) if success || body.to_ascii_lowercase().contains("loading") => {
                Ok(BackendKind::LlamaCpp)
            }
            Ok(_) => Err(format!(
                "No supported OCR engine responded at {}. Checked Ollama /api/tags and llama.cpp /v1/models, /props, /health.",
                self.base_url
            )),
            Err(error) => Err(error),
        }
    }

    async fn detect(&self) -> Result<BackendKind, String> {
        match self.mode {
            BackendMode::LlamaCpp => Ok(BackendKind::LlamaCpp),
            BackendMode::Ollama => Ok(BackendKind::Ollama),
            BackendMode::Auto => self.auto_detect().await,
        }
    }

    pub async fn status(&self) -> EngineStatus {
        match self.detect().await {
            Ok(backend) => match backend {
                BackendKind::LlamaCpp => self.status_llama().await,
                BackendKind::Ollama => self.status_ollama().await,
            },
            Err(error) => self.offline_status(error),
        }
    }

    fn offline_status(&self, error: String) -> EngineStatus {
        EngineStatus {
            online: false,
            ready: false,
            backend: self.mode.label().to_string(),
            requested_backend: self.mode.label().to_string(),
            endpoint: self.base_url.clone(),
            model: self.model.clone(),
            model_available: false,
            available_models: Vec::new(),
            error: Some(error),
        }
    }

    async fn status_ollama(&self) -> EngineStatus {
        let tags = match self.probe_json("/api/tags").await {
            Ok((true, Some(value), _)) => serde_json::from_value::<OllamaTagsResponse>(value).ok(),
            Ok((false, _, body)) => {
                return EngineStatus {
                    online: false,
                    ready: false,
                    backend: BackendKind::Ollama.label().to_string(),
                    requested_backend: self.mode.label().to_string(),
                    endpoint: self.base_url.clone(),
                    model: self.model.clone(),
                    model_available: false,
                    available_models: Vec::new(),
                    error: Some(format!(
                        "Ollama returned an error at {}: {}",
                        self.url("/api/tags"),
                        summarize_body(&body)
                    )),
                };
            }
            Ok((true, None, body)) => {
                return EngineStatus {
                    online: false,
                    ready: false,
                    backend: BackendKind::Ollama.label().to_string(),
                    requested_backend: self.mode.label().to_string(),
                    endpoint: self.base_url.clone(),
                    model: self.model.clone(),
                    model_available: false,
                    available_models: Vec::new(),
                    error: Some(format!(
                        "Ollama returned an invalid response at {}: {}",
                        self.url("/api/tags"),
                        summarize_body(&body)
                    )),
                };
            }
            Err(error) => return self.offline_status(error),
        };

        let models = tags.map(|tags| tags.models).unwrap_or_default();
        let available_models = models
            .into_iter()
            .map(|model| model.name)
            .collect::<Vec<_>>();
        let model_available = available_models
            .iter()
            .any(|name| ollama_model_matches(&self.model, name));
        let error = if model_available {
            None
        } else {
            Some(format!(
                "Model '{}' is not installed in Ollama. Pull it or choose another model.",
                self.model
            ))
        };
        EngineStatus {
            online: true,
            ready: model_available,
            backend: BackendKind::Ollama.label().to_string(),
            requested_backend: self.mode.label().to_string(),
            endpoint: self.base_url.clone(),
            model: self.model.clone(),
            model_available,
            available_models,
            error,
        }
    }

    async fn status_llama(&self) -> EngineStatus {
        let health = match self.probe_json("/health").await {
            Ok(result) => result,
            Err(error) => return self.offline_status(error),
        };
        let models = self.probe_json("/v1/models").await;
        let props = self.probe_json("/props").await;

        let health_ok = health.0;
        let health_loading = !health_ok && health.2.to_ascii_lowercase().contains("load");

        let mut available_models = Vec::new();
        if let Ok((true, Some(value), _)) = &models
            && let Some(data) = value.get("data").and_then(Value::as_array)
        {
            for model in data {
                if let Some(id) = model.get("id").and_then(Value::as_str) {
                    push_unique(&mut available_models, id.to_string());
                }
            }
        }
        if let Ok((_, Some(value), _)) = &props {
            for key in ["model_alias", "model_path"] {
                if let Some(id) = value.get(key).and_then(Value::as_str) {
                    let id = id
                        .rsplit('/')
                        .next()
                        .unwrap_or(id)
                        .trim_end_matches(".gguf");
                    if !id.is_empty() {
                        push_unique(&mut available_models, id.to_string());
                    }
                }
            }
        }

        let loading = health_loading || (!health_ok && available_models.is_empty());

        let ready = !loading && (health_ok || !available_models.is_empty());
        let error = if ready {
            None
        } else if loading {
            Some(format!(
                "llama.cpp is reachable at {} but the model is still loading or failed to start.",
                self.base_url
            ))
        } else {
            Some(format!(
                "llama.cpp at {} is not ready to serve a model.",
                self.base_url
            ))
        };

        EngineStatus {
            online: true,
            ready,
            backend: BackendKind::LlamaCpp.label().to_string(),
            requested_backend: self.mode.label().to_string(),
            endpoint: self.base_url.clone(),
            model: self.model.clone(),
            model_available: ready,
            available_models,
            error,
        }
    }

    pub async fn transcribe(&self, jpeg: &[u8]) -> Result<String, String> {
        let backend = self.detect().await?;
        match backend {
            BackendKind::LlamaCpp => self.transcribe_llama(jpeg).await,
            BackendKind::Ollama => self.transcribe_ollama(jpeg).await,
        }
    }

    async fn transcribe_llama(&self, jpeg: &[u8]) -> Result<String, String> {
        let image = STANDARD.encode(jpeg);
        let body = json!({
            "model": self.model,
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": self.prompt },
                    { "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{image}") } }
                ]
            }],
            "temperature": 0,
            "stream": false
        });
        let response = self
            .http
            .post(self.url("/v1/chat/completions"))
            .json(&body)
            .send()
            .await
            .map_err(|error| format!("Could not reach llama.cpp at {}: {error}", self.base_url))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| format!("Could not read llama.cpp response: {error}"))?;
        if !status.is_success() {
            return Err(format!(
                "llama.cpp returned HTTP {status}: {}",
                extract_error_body(&text)
            ));
        }
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|error| format!("llama.cpp returned invalid JSON: {error}"))?;
        if let Some(error) = parsed.get("error") {
            return Err(format!("llama.cpp error: {}", format_error_value(error)));
        }
        let content = parsed
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(|choice| choice.get("message"))
            .and_then(|message| message.get("content"));
        match content {
            Some(value) => Ok(extract_chat_content(value)),
            None => Err("llama.cpp returned no message content.".to_string()),
        }
    }

    async fn transcribe_ollama(&self, jpeg: &[u8]) -> Result<String, String> {
        let image = STANDARD.encode(jpeg);
        let body = json!({
            "model": self.model,
            "prompt": self.prompt,
            "images": [image],
            "stream": false,
            "options": { "temperature": 0 }
        });
        let response = self
            .http
            .post(self.url("/api/generate"))
            .json(&body)
            .send()
            .await
            .map_err(|error| format!("Could not reach Ollama at {}: {error}", self.base_url))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| format!("Could not read Ollama response: {error}"))?;
        if !status.is_success() {
            return Err(format!(
                "Ollama returned HTTP {status}: {}",
                extract_error_body(&text)
            ));
        }
        let parsed: OllamaGenerateResponse = serde_json::from_str(&text)
            .map_err(|error| format!("Ollama returned invalid JSON: {error}"))?;
        if let Some(error) = parsed.error {
            return Err(format!("Ollama error: {error}"));
        }
        Ok(parsed.response)
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.iter().any(|existing| existing == &value) {
        values.push(value);
    }
}

fn summarize_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "empty response".to_string()
    } else {
        trimmed.chars().take(300).collect()
    }
}

fn extract_error_body(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(value) if value.get("error").is_some() => format_error_value(&value["error"]),
        Ok(value) if value.get("message").is_some() => format_error_value(&value["message"]),
        _ => summarize_body(body),
    }
}

fn format_error_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(map) => map
            .get("message")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| summarize_body(&value.to_string())),
        other => summarize_body(&other.to_string()),
    }
}

fn extract_chat_content(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Match an Ollama model name, treating a missing tag the same as `:latest`.
pub fn ollama_model_matches(configured: &str, available: &str) -> bool {
    fn normalize(name: &str) -> String {
        let trimmed = name.trim();
        if trimmed.contains(':') {
            trimmed.to_string()
        } else {
            format!("{trimmed}:latest")
        }
    }
    normalize(configured) == normalize(available)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_backend_modes() {
        assert_eq!(BackendMode::parse("auto").unwrap(), BackendMode::Auto);
        assert_eq!(
            BackendMode::parse("llama.cpp").unwrap(),
            BackendMode::LlamaCpp
        );
        assert_eq!(
            BackendMode::parse("llama_cpp").unwrap(),
            BackendMode::LlamaCpp
        );
        assert_eq!(BackendMode::parse("ollama").unwrap(), BackendMode::Ollama);
        assert!(BackendMode::parse("other").is_err());
    }

    #[test]
    fn matches_ollama_latest_tags() {
        assert!(ollama_model_matches("glm-ocr", "glm-ocr:latest"));
        assert!(ollama_model_matches("glm-ocr:latest", "glm-ocr"));
        assert!(ollama_model_matches("glm-ocr:latest", "glm-ocr:latest"));
        assert!(!ollama_model_matches("glm-ocr:8b", "glm-ocr:latest"));
        assert!(!ollama_model_matches("glm-ocr", "other:latest"));
    }

    #[test]
    fn extracts_chat_content_shapes() {
        assert_eq!(extract_chat_content(&json!("hello")), "hello");
        assert_eq!(
            extract_chat_content(
                &json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}])
            ),
            "ab"
        );
        assert_eq!(extract_chat_content(&Value::Null), "");
    }
}
