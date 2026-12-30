use std::env;
use std::time::Duration;
use tracing::warn;

pub const DEFAULT_OCR_PROMPT: &str = "You are an OCR engine. Transcribe every readable piece of text in this image exactly as written. Preserve the reading order, line breaks, paragraphs, lists, headings, and table structure (use Markdown tables when the image contains a table). Do not translate, summarize, explain, or add commentary. Do not wrap the answer in code fences. If the image has no readable text, return an empty response.";

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub static_dir: String,
    pub engine_url: String,
    pub engine_backend: String,
    pub engine_model: String,
    pub engine_timeout: Duration,
    pub ocr_prompt: String,
    pub max_dimension: u32,
    pub max_images: usize,
    pub max_file_bytes: usize,
    pub max_total_bytes: usize,
    pub max_jobs: usize,
}

impl Config {
    pub fn from_env() -> Self {
        let port = env_parse("PORT", 8766u16).max(1);
        let static_dir = env::var("STATIC_DIR").unwrap_or_else(|_| "static".to_string());
        let engine_url = env_first(&["OCR_URL", "LLAMA_URL", "OLLAMA_URL"])
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8081".to_string());
        let engine_backend = env_first(&["OCR_BACKEND", "LLAMA_BACKEND"])
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "auto".to_string());
        let engine_model = env_first(&["OCR_MODEL", "LLAMA_MODEL", "OLLAMA_MODEL"])
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "ggml-org/GLM-OCR-GGUF:Q8_0".to_string());
        let ocr_prompt = env::var("OCR_PROMPT")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_OCR_PROMPT.to_string());

        let max_images = env_parse("MAX_IMAGES", 20usize).clamp(1, 50);
        let max_file_mb = env_parse("MAX_FILE_MB", 20usize).clamp(1, 100);
        let max_total_mb = env_parse("MAX_TOTAL_MB", 100usize).clamp(max_file_mb, 400);
        let max_dimension = env_parse("IMAGE_MAX_DIMENSION", 1600u32).clamp(256, 4096);
        let timeout_name = if env::var("OCR_TIMEOUT_SECS").is_ok() {
            "OCR_TIMEOUT_SECS"
        } else {
            "OLLAMA_TIMEOUT_SECS"
        };
        let timeout_secs = env_parse(timeout_name, 600u64).clamp(10, 3600);

        Self {
            port,
            static_dir,
            engine_url,
            engine_backend,
            engine_model,
            engine_timeout: Duration::from_secs(timeout_secs),
            ocr_prompt,
            max_dimension,
            max_images,
            max_file_bytes: max_file_mb * 1024 * 1024,
            max_total_bytes: max_total_mb * 1024 * 1024,
            max_jobs: 12,
        }
    }

    /// Extra room for multipart boundaries and headers on top of the image bytes.
    pub fn body_limit_bytes(&self) -> usize {
        self.max_total_bytes.saturating_add(2 * 1024 * 1024)
    }
}

fn env_first(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

fn env_parse<T>(name: &str, default: T) -> T
where
    T: std::str::FromStr,
{
    match env::var(name) {
        Ok(raw) => match raw.trim().parse::<T>() {
            Ok(value) => value,
            Err(_) => {
                warn!("Ignoring invalid {name}={raw:?}; using default");
                default
            }
        },
        Err(_) => default,
    }
}
