mod config;
mod jobs;
mod engine;
mod preprocess;
mod stitch;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use bytes::Bytes;
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tower_http::services::ServeDir;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use config::Config;
use jobs::{JobStore, JobSummary, Upload, run_job};
use engine::{BackendMode, EngineClient, EngineStatus};

#[derive(Clone)]
struct AppState {
    config: Arc<Config>,
    engine: EngineClient,
    store: Arc<JobStore>,
}

#[derive(Serialize)]
struct SettingsView {
    max_images: usize,
    max_file_mb: usize,
    max_total_mb: usize,
    max_dimension: u32,
    request_timeout_sec: u64,
    requested_backend: String,
    stitch_engine: &'static str,
    prompt: String,
}

#[derive(Serialize)]
struct StatusResponse {
    service: &'static str,
    version: &'static str,
    server_time: String,
    engine: EngineStatus,
    settings: SettingsView,
    active_job_id: Option<String>,
    jobs_stored: usize,
    max_jobs: usize,
}

#[derive(Serialize)]
struct JobsListResponse {
    jobs: Vec<JobSummary>,
    active_job_id: Option<String>,
}

#[derive(Deserialize)]
struct ListQuery {
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct DownloadQuery {
    format: Option<String>,
}

fn json_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

async fn api_health() -> Json<serde_json::Value> {
    Json(json!({
        "status": "ok",
        "service": "image-to-text",
        "version": env!("CARGO_PKG_VERSION")
    }))
}

async fn api_status(State(state): State<AppState>) -> Json<StatusResponse> {
    let engine = state.engine.status().await;
    let active_job_id = state.store.active_job_id();
    Json(StatusResponse {
        service: "image-to-text",
        version: env!("CARGO_PKG_VERSION"),
        server_time: now_iso(),
        engine,
        settings: SettingsView {
            max_images: state.config.max_images,
            max_file_mb: state.config.max_file_bytes / (1024 * 1024),
            max_total_mb: state.config.max_total_bytes / (1024 * 1024),
            max_dimension: state.config.max_dimension,
            request_timeout_sec: state.config.engine_timeout.as_secs(),
            requested_backend: state.config.engine_backend.clone(),
            stitch_engine: "similar (line overlap diff)",
            prompt: state.config.ocr_prompt.clone(),
        },
        active_job_id,
        jobs_stored: state.store.stored(),
        max_jobs: state.config.max_jobs,
    })
}

async fn api_list_jobs(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Json<JobsListResponse> {
    let limit = query.limit.unwrap_or(12).clamp(1, 50);
    Json(JobsListResponse {
        jobs: state.store.list(limit),
        active_job_id: state.store.active_job_id(),
    })
}

async fn api_get_job(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.get(&id) {
        Some(job) => Json(job).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "Job not found."),
    }
}

async fn api_create_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    if headers
        .get("x-requested-with")
        .and_then(|value| value.to_str().ok())
        != Some("image-to-text")
    {
        return json_error(
            StatusCode::FORBIDDEN,
            "Missing X-Requested-With: image-to-text header.",
        );
    }

    let mut uploads: Vec<Upload> = Vec::new();
    let mut total_bytes = 0usize;

    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                return upload_error(
                    &state.config,
                    format!("Could not read the upload: {error}"),
                );
            }
        };

        let field_name = field.name().unwrap_or_default().to_string();
        if field_name != "images" {
            continue;
        }
        if uploads.len() >= state.config.max_images {
            return json_error(
                StatusCode::BAD_REQUEST,
                format!(
                    "Too many images. This service accepts at most {} images per job.",
                    state.config.max_images
                ),
            );
        }

        let raw_filename = field.file_name().unwrap_or_default().to_string();
        let filename = sanitize_filename(&raw_filename, uploads.len() + 1);
        let data: Bytes = match field.bytes().await {
            Ok(data) => data,
            Err(error) => {
                return upload_error(
                    &state.config,
                    format!("Could not read '{filename}': {error}"),
                );
            }
        };

        if data.is_empty() {
            return json_error(
                StatusCode::BAD_REQUEST,
                format!("'{filename}' is empty."),
            );
        }
        if data.len() > state.config.max_file_bytes {
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "'{filename}' is {:.1} MB. The per-image limit is {} MB.",
                    data.len() as f64 / (1024.0 * 1024.0),
                    state.config.max_file_bytes / (1024 * 1024)
                ),
            );
        }
        total_bytes = total_bytes.saturating_add(data.len());
        if total_bytes > state.config.max_total_bytes {
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "The upload exceeds the {} MB total limit for one job.",
                    state.config.max_total_bytes / (1024 * 1024)
                ),
            );
        }

        uploads.push(Upload {
            filename,
            bytes: data,
        });
    }

    if uploads.is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Select at least one image (multipart field 'images').",
        );
    }

    match state.store.create(&uploads, state.engine.model()) {
        Ok(job) => {
            let job_id = job.id.clone();
            let store = Arc::clone(&state.store);
            let engine = state.engine.clone();
            let max_dimension = state.config.max_dimension;
            tokio::spawn(async move {
                run_job(store, engine, job_id, uploads, max_dimension).await;
            });
            (StatusCode::ACCEPTED, Json(job)).into_response()
        }
        Err(active_job_id) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "Another extraction job is already running. Wait for it to finish, then try again.",
                "active_job_id": active_job_id
            })),
        )
            .into_response(),
    }
}

async fn api_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Response {
    let Some(job) = state.store.get(&id) else {
        return json_error(StatusCode::NOT_FOUND, "Job not found.");
    };
    let Some(result) = job.result else {
        return json_error(
            StatusCode::CONFLICT,
            "No text is available to download yet. Wait until at least one image has been transcribed.",
        );
    };

    let format = query.format.unwrap_or_else(|| "md".to_string()).to_lowercase();
    let (extension, content_type, body) = match format.as_str() {
        "md" | "markdown" => ("md", "text/markdown; charset=utf-8", result.markdown),
        "txt" | "text" => ("txt", "text/plain; charset=utf-8", result.text),
        _ => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "Unsupported download format. Use 'md' or 'txt'.",
            );
        }
    };

    let short_id: String = job.id.chars().take(8).collect();
    let disposition = format!("attachment; filename=\"image-to-text-{short_id}.{extension}\"");
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    (headers, body).into_response()
}

fn upload_error(config: &Config, message: String) -> Response {
    let lower = message.to_lowercase();
    let looks_too_large = lower.contains("length limit")
        || lower.contains("too large")
        || lower.contains("body limit")
        || lower.contains("exceeded");
    let status = if looks_too_large {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        StatusCode::BAD_REQUEST
    };
    json_error(
        status,
        format!(
            "{message} Limits: {} MB per image, {} MB total, {} images.",
            config.max_file_bytes / (1024 * 1024),
            config.max_total_bytes / (1024 * 1024),
            config.max_images
        ),
    )
}

fn sanitize_filename(raw: &str, position: usize) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let cleaned: String = base
        .chars()
        .map(|ch| if ch.is_control() || ch == '`' { ' ' } else { ch })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches('.').trim();
    if trimmed.is_empty() {
        return format!("image-{position}");
    }
    trimmed.chars().take(120).collect()
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("Shutdown signal received");
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("image_to_text=info")),
        )
        .init();

    let config = Config::from_env();
    if !std::path::Path::new(&config.static_dir).is_dir() {
        warn!(
            "Static directory '{}' was not found; the API will work but the UI will not load.",
            config.static_dir
        );
    }

    let backend_mode = match BackendMode::parse(&config.engine_backend) {
        Ok(mode) => mode,
        Err(error) => {
            error!("{error}");
            return;
        }
    };
    let engine = match EngineClient::new(
        config.engine_url.clone(),
        backend_mode,
        config.engine_model.clone(),
        config.ocr_prompt.clone(),
        config.engine_timeout,
    ) {
        Ok(client) => client,
        Err(error) => {
            error!("{error}");
            return;
        }
    };
    let store = Arc::new(JobStore::new(config.max_jobs));
    let port = config.port;
    let static_dir = config.static_dir.clone();
    let body_limit = config.body_limit_bytes();

    info!(
        "Image to Text {} using {} backend at {} (model: {}, max image edge: {}px, timeout: {}s)",
        env!("CARGO_PKG_VERSION"),
        backend_mode.label(),
        engine.endpoint(),
        engine.model(),
        config.max_dimension,
        engine.timeout().as_secs()
    );

    let state = AppState {
        config: Arc::new(config),
        engine,
        store,
    };

    let app = Router::new()
        .route("/api/health", get(api_health))
        .route("/api/status", get(api_status))
        .route("/api/jobs", get(api_list_jobs).post(api_create_job))
        .route("/api/jobs/{id}", get(api_get_job))
        .route("/api/jobs/{id}/download", get(api_download))
        .layer(DefaultBodyLimit::max(body_limit))
        .fallback_service(ServeDir::new(static_dir).append_index_html_on_directories(true))
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(error) => {
            error!("Failed to bind {addr}: {error}");
            return;
        }
    };
    info!("Image to Text listening on http://{addr}");

    if let Err(error) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        error!("Server error: {error}");
    }
}
