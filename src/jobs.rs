use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use tracing::{info, warn};
use uuid::Uuid;

use crate::engine::EngineClient;
use crate::preprocess::{self, ProcessedImage};
use crate::stitch::{JobResult, StitchAccumulator, clean_model_output};

#[derive(Debug)]
pub struct Upload {
    pub filename: String,
    pub bytes: Bytes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Failed,
}

impl JobStatus {
    pub fn is_active(self) -> bool {
        matches!(self, JobStatus::Queued | JobStatus::Running)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Queued,
    Preprocessing,
    Transcribing,
    Done,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
pub struct JobItem {
    /// 1-based position in the uploaded queue.
    pub index: usize,
    pub filename: String,
    pub size_bytes: usize,
    pub status: ItemStatus,
    pub original_width: Option<u32>,
    pub original_height: Option<u32>,
    pub processed_width: Option<u32>,
    pub processed_height: Option<u32>,
    pub characters: Option<usize>,
    pub duration_ms: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub id: String,
    pub status: JobStatus,
    pub model: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub total: usize,
    pub completed: usize,
    pub failed: usize,
    /// 1-based index of the image currently being processed.
    pub current_index: Option<usize>,
    pub items: Vec<JobItem>,
    /// Present as soon as at least one page has been transcribed; updated live.
    pub result: Option<JobResult>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct JobSummary {
    pub id: String,
    pub status: JobStatus,
    pub model: String,
    pub created_at: String,
    pub finished_at: Option<String>,
    pub total: usize,
    pub completed: usize,
    pub failed: usize,
    pub characters: Option<usize>,
}

struct StoreInner {
    jobs: VecDeque<Job>,
    active_job_id: Option<String>,
}

pub struct JobStore {
    inner: Mutex<StoreInner>,
    max_jobs: usize,
}

impl JobStore {
    pub fn new(max_jobs: usize) -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                jobs: VecDeque::new(),
                active_job_id: None,
            }),
            max_jobs: max_jobs.max(1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, StoreInner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Create a queued job. Returns the active job id in `Err` when busy.
    pub fn create(&self, uploads: &[Upload], model: &str) -> Result<Job, String> {
        let mut inner = self.lock();
        if let Some(active_id) = inner.active_job_id.clone() {
            let still_active = inner
                .jobs
                .iter()
                .any(|job| job.id == active_id && job.status.is_active());
            if still_active {
                return Err(active_id);
            }
            inner.active_job_id = None;
        }

        while inner.jobs.len() >= self.max_jobs {
            let active_id = inner.active_job_id.as_deref();
            let Some(position) = inner
                .jobs
                .iter()
                .position(|job| !job.status.is_active() && active_id != Some(job.id.as_str()))
            else {
                break;
            };
            inner.jobs.remove(position);
        }

        let id = Uuid::new_v4().simple().to_string();
        let items = uploads
            .iter()
            .enumerate()
            .map(|(position, upload)| JobItem {
                index: position + 1,
                filename: upload.filename.clone(),
                size_bytes: upload.bytes.len(),
                status: ItemStatus::Queued,
                original_width: None,
                original_height: None,
                processed_width: None,
                processed_height: None,
                characters: None,
                duration_ms: None,
                error: None,
            })
            .collect::<Vec<_>>();

        let job = Job {
            id: id.clone(),
            status: JobStatus::Queued,
            model: model.to_string(),
            created_at: now_iso(),
            started_at: None,
            finished_at: None,
            total: uploads.len(),
            completed: 0,
            failed: 0,
            current_index: None,
            items,
            result: None,
            error: None,
        };
        inner.active_job_id = Some(id);
        inner.jobs.push_back(job.clone());
        Ok(job)
    }

    pub fn get(&self, id: &str) -> Option<Job> {
        self.lock().jobs.iter().find(|job| job.id == id).cloned()
    }

    pub fn active_job_id(&self) -> Option<String> {
        let inner = self.lock();
        let active_id = inner.active_job_id.clone()?;
        inner
            .jobs
            .iter()
            .any(|job| job.id == active_id && job.status.is_active())
            .then_some(active_id)
    }

    /// Newest jobs first.
    pub fn list(&self, limit: usize) -> Vec<JobSummary> {
        let inner = self.lock();
        inner
            .jobs
            .iter()
            .rev()
            .take(limit)
            .map(|job| JobSummary {
                id: job.id.clone(),
                status: job.status,
                model: job.model.clone(),
                created_at: job.created_at.clone(),
                finished_at: job.finished_at.clone(),
                total: job.total,
                completed: job.completed,
                failed: job.failed,
                characters: job.result.as_ref().map(|result| result.characters),
            })
            .collect()
    }

    pub fn stored(&self) -> usize {
        self.lock().jobs.len()
    }

    pub fn update<F>(&self, id: &str, update: F)
    where
        F: FnOnce(&mut Job),
    {
        let mut inner = self.lock();
        if let Some(job) = inner.jobs.iter_mut().find(|job| job.id == id) {
            update(job);
        }
    }

    fn finish(
        &self,
        id: &str,
        status: JobStatus,
        error: Option<String>,
        completed: usize,
        failed: usize,
    ) {
        let mut inner = self.lock();
        if let Some(job) = inner.jobs.iter_mut().find(|job| job.id == id) {
            job.status = status;
            job.completed = completed;
            job.failed = failed;
            job.current_index = None;
            job.finished_at = Some(now_iso());
            job.error = error;
        }
        if inner.active_job_id.as_deref() == Some(id) {
            inner.active_job_id = None;
        }
    }
}

/// Process one job from start to finish: images are handled strictly one by one,
/// in queue order, and the stitched result is updated after every page.
pub async fn run_job(
    store: Arc<JobStore>,
    engine: EngineClient,
    job_id: String,
    uploads: Vec<Upload>,
    max_dimension: u32,
) {
    let job_started = Instant::now();
    let total = uploads.len();
    let model = store
        .get(&job_id)
        .map(|job| job.model)
        .unwrap_or_else(|| engine.model().to_string());

    store.update(&job_id, |job| {
        job.status = JobStatus::Running;
        job.started_at = Some(now_iso());
    });
    info!(job_id = %job_id, images = total, model = %model, "job started");

    let mut accumulator = StitchAccumulator::new(model.clone());
    let mut completed = 0usize;
    let mut failed = 0usize;

    for (position, upload) in uploads.into_iter().enumerate() {
        let index = position + 1;
        let item_started = Instant::now();
        let filename = upload.filename.clone();

        store.update(&job_id, |job| {
            job.current_index = Some(index);
            if let Some(item) = job.items.get_mut(position) {
                item.status = ItemStatus::Preprocessing;
                item.error = None;
            }
        });

        let bytes = upload.bytes;
        let preprocessed = tokio::task::spawn_blocking(move || {
            preprocess::preprocess_image(&bytes, max_dimension)
        })
        .await;

        let processed = match preprocessed {
            Ok(Ok(processed)) => processed,
            Ok(Err(error)) => {
                failed += 1;
                fail_item(
                    &store,
                    &job_id,
                    position,
                    index,
                    error,
                    item_started.elapsed(),
                    (completed, failed),
                );
                continue;
            }
            Err(error) => {
                failed += 1;
                fail_item(
                    &store,
                    &job_id,
                    position,
                    index,
                    format!("Image preprocessing task failed: {error}"),
                    item_started.elapsed(),
                    (completed, failed),
                );
                continue;
            }
        };

        let ProcessedImage {
            jpeg,
            original_width,
            original_height,
            width,
            height,
        } = processed;
        store.update(&job_id, |job| {
            if let Some(item) = job.items.get_mut(position) {
                item.original_width = Some(original_width);
                item.original_height = Some(original_height);
                item.processed_width = Some(width);
                item.processed_height = Some(height);
                item.status = ItemStatus::Transcribing;
            }
        });

        let raw = match engine.transcribe(&jpeg).await {
            Ok(text) => text,
            Err(error) => {
                failed += 1;
                fail_item(
                    &store,
                    &job_id,
                    position,
                    index,
                    error,
                    item_started.elapsed(),
                    (completed, failed),
                );
                continue;
            }
        };

        let cleaned = clean_model_output(&raw);
        let overlap = accumulator.push(index, filename.clone(), &cleaned);
        let page_characters = accumulator
            .last_page()
            .map(|page| page.characters)
            .unwrap_or(0);
        completed += 1;
        let result = accumulator.to_result();
        let duration_ms = elapsed_ms(item_started.elapsed());

        store.update(&job_id, |job| {
            job.completed = completed;
            job.failed = failed;
            if let Some(item) = job.items.get_mut(position) {
                item.status = ItemStatus::Done;
                item.characters = Some(page_characters);
                item.duration_ms = Some(duration_ms);
            }
            job.result = Some(result);
        });
        info!(
            job_id = %job_id,
            page = index,
            filename = %filename,
            characters = page_characters,
            overlap_lines_removed = overlap,
            duration_ms,
            "page transcribed"
        );
    }

    let (status, error) = if completed > 0 {
        (JobStatus::Completed, None)
    } else {
        (
            JobStatus::Failed,
            Some(format!(
                "All {total} image(s) failed. Check that the OCR engine is running and model '{model}' is available."
            )),
        )
    };
    store.finish(&job_id, status, error, completed, failed);
    info!(
        job_id = %job_id,
        completed,
        failed,
        elapsed_ms = elapsed_ms(job_started.elapsed()),
        "job finished"
    );
}

fn fail_item(
    store: &JobStore,
    job_id: &str,
    position: usize,
    index: usize,
    error: String,
    elapsed: Duration,
    progress: (usize, usize),
) {
    let (completed, failed) = progress;
    warn!(job_id = %job_id, page = index, error = %error, "image failed");
    let duration_ms = elapsed_ms(elapsed);
    store.update(job_id, |job| {
        job.completed = completed;
        job.failed = failed;
        if let Some(item) = job.items.get_mut(position) {
            item.status = ItemStatus::Failed;
            item.error = Some(error);
            item.duration_ms = Some(duration_ms);
        }
    });
}

fn elapsed_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}
