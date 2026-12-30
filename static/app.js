const $ = (id) => document.getElementById(id);

const ALLOWED_IMAGE_TYPES = new Set([
  "image/jpeg",
  "image/jpg",
  "image/png",
  "image/webp",
  "image/gif",
  "image/bmp",
  "image/x-ms-bmp",
  "image/tiff",
]);

const state = {
  settings: {
    max_images: 20,
    max_file_mb: 20,
    max_total_mb: 100,
    max_dimension: 1600,
    request_timeout_sec: 600,
    prompt: "",
  },
  engine: null,
  ready: false,
  queue: [],
  nextQueueId: 1,
  currentJob: null,
  starting: false,
  loadingJobId: null,
  healthTimer: null,
  pollTimer: null,
};

function escapeHtml(value) {
  return String(value ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function setText(id, text) {
  const el = $(id);
  if (el) el.textContent = text;
}

function formatBytes(bytes) {
  const value = Number(bytes) || 0;
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(value < 10240 ? 1 : 0)} KB`;
  return `${(value / (1024 * 1024)).toFixed(1)} MB`;
}

function formatNumber(value) {
  return Number(value || 0).toLocaleString();
}

function formatDuration(ms) {
  const value = Number(ms);
  if (!Number.isFinite(value) || value < 0) return "--";
  if (value < 1000) return `${Math.round(value)} ms`;
  if (value < 60000) return `${(value / 1000).toFixed(1)} s`;
  const minutes = Math.floor(value / 60000);
  const seconds = Math.round((value % 60000) / 1000);
  return `${minutes}m ${seconds}s`;
}

function isJobActive(job) {
  return !!job && (job.status === "queued" || job.status === "running");
}

function isBusy() {
  return state.starting || isJobActive(state.currentJob);
}

function setBar(id, percent, colorClass) {
  const el = $(id);
  if (!el) return;
  const clamped = Math.max(0, Math.min(100, Number(percent) || 0));
  el.style.width = `${clamped}%`;
  el.classList.remove("good", "info", "warn", "crit");
  el.classList.add(colorClass || "info");
}

async function readJson(response) {
  const text = await response.text();
  if (!text) return {};
  try {
    return JSON.parse(text);
  } catch (_) {
    return { error: text.trim().slice(0, 500) };
  }
}

async function fetchJson(url, options) {
  const response = await fetch(url, options);
  const data = await readJson(response);
  if (!response.ok) {
    const error = new Error(data.error || `Request failed (HTTP ${response.status})`);
    error.status = response.status;
    error.data = data;
    throw error;
  }
  return data;
}

/* ---------- Engine status ---------- */

function renderEngine(engine, settings, payload) {
  const pill = $("engine-pill");
  const dot = $("engine-dot");
  const badge = $("engine-badge");
  const chip = $("engine-chip");
  const note = $("engine-note");

  const engineName =
    engine.backend && engine.backend !== "auto" ? engine.backend : "OCR engine";
  let pillClass = "stopped";
  let pillText = `${engineName} offline`;
  let badgeClass = "stopped";
  let badgeText = "Offline";
  let chipClass = "stopped";
  let chipText = "Offline";
  let noteClass = "note-box error";
  let noteText = engine.error || `Could not reach ${engineName} at ${engine.endpoint}.`;
  let modelStatus = "Unknown";

  if (engine.ready) {
    pillClass = "ready";
    pillText = `${engineName} ready`;
    badgeClass = "running";
    badgeText = "Ready";
    chipClass = "ready";
    chipText = "Ready";
    noteClass = "note-box good";
    noteText = `Model '${engine.model}' is available. Images are transcribed one at a time.`;
    modelStatus = "Available";
  } else if (engine.online) {
    pillClass = "degraded";
    pillText = `${engineName} not ready`;
    badgeClass = "degraded";
    badgeText = "Not ready";
    chipClass = "degraded";
    chipText = "Not ready";
    noteClass = "note-box warn";
    noteText =
      engine.error ||
      `Model '${engine.model}' is not available. Check the ${engineName} service in the sidebar.`;
    modelStatus = "Not ready";
  }

  pill.className = `status-pill ${pillClass}`;
  dot.className = `status-dot ${pillClass}`;
  setText("engine-pill-text", pillText);
  badge.className = `badge ${badgeClass}`;
  badge.textContent = badgeText;
  chip.className = `uptime-chip ${chipClass}`;
  chip.textContent = chipText;
  note.className = noteClass;
  note.textContent = noteText;

  setText("engine-title", engineName);
  setText("engine-endpoint", engine.endpoint || "--");
  setText("engine-model", engine.model || "--");
  setText("engine-model-status", modelStatus);
  const models = Array.isArray(engine.available_models) ? engine.available_models : [];
  const modelsEl = $("engine-models");
  modelsEl.textContent = models.length ? models.join(", ") : engine.online ? "none" : "--";
  modelsEl.title = models.join(", ");

  applySettings(settings);
  if (payload && payload.active_job_id && !state.currentJob && !state.loadingJobId) {
    trackJob(payload.active_job_id);
  }
}

function renderEngineFailure(message) {
  $("engine-pill").className = "status-pill stopped";
  $("engine-dot").className = "status-dot stopped";
  setText("engine-pill-text", "API unreachable");
  $("engine-badge").className = "badge stopped";
  $("engine-badge").textContent = "Unreachable";
  $("engine-chip").className = "uptime-chip stopped";
  $("engine-chip").textContent = "Error";
  const note = $("engine-note");
  note.className = "note-box error";
  note.textContent = `Could not reach the Image to Text API: ${message}`;
  setText("engine-model-status", "Unknown");
}

function applySettings(settings) {
  state.settings = { ...state.settings, ...(settings || {}) };
  const current = state.settings;
  setText("max-dimension", `${current.max_dimension} px`);
  setText("upload-limit", `${current.max_file_mb} MB`);
  setText("max-images", `${current.max_images} images`);
  setText("request-timeout", `${current.request_timeout_sec} s`);
  setText(
    "dropzone-sub",
    `JPEG, PNG, WebP, GIF, BMP, TIFF · up to ${current.max_images} images · ${current.max_file_mb} MB each · ${current.max_total_mb} MB total`
  );
  if (current.prompt) setText("prompt-text", current.prompt);
}

async function refreshHealth() {
  clearTimeout(state.healthTimer);
  state.healthTimer = null;
  const button = $("refresh-btn");
  const originalLabel = button.textContent;
  button.disabled = true;
  button.textContent = "↻ Checking…";
  try {
    const data = await fetchJson("/api/status", { cache: "no-store" });
    state.engine = data.engine;
    state.ready = !!data.engine.ready;
    renderEngine(data.engine, data.settings, data);
  } catch (error) {
    state.engine = null;
    state.ready = false;
    renderEngineFailure(error.message || String(error));
  } finally {
    button.disabled = false;
    button.textContent = originalLabel;
    updateStartButton();
    renderQueue();
    state.healthTimer = setTimeout(() => refreshHealth(), 15000);
  }
}

/* ---------- Queue ---------- */

function isImageFile(file) {
  const type = String(file.type || "").toLowerCase();
  if (ALLOWED_IMAGE_TYPES.has(type)) return true;
  if (type && type !== "application/octet-stream") return false;
  return /\.(jpe?g|png|webp|gif|bmp|tiff?)$/i.test(file.name || "");
}

function showQueueError(message) {
  const el = $("queue-error");
  el.textContent = message;
  el.hidden = false;
}

function hideQueueError() {
  const el = $("queue-error");
  el.textContent = "";
  el.hidden = true;
}

function addFiles(fileList) {
  if (isBusy()) {
    showQueueError("A job is running. Wait for it to finish before adding more images.");
    return;
  }
  const files = Array.from(fileList || []);
  if (!files.length) return;

  const settings = state.settings;
  const maxImages = settings.max_images || 20;
  const maxFileBytes = (settings.max_file_mb || 20) * 1024 * 1024;
  const maxTotalBytes = (settings.max_total_mb || 100) * 1024 * 1024;
  const errors = [];
  let totalBytes = state.queue.reduce((sum, item) => sum + item.file.size, 0);

  for (const file of files) {
    if (state.queue.length >= maxImages) {
      errors.push(`Only ${maxImages} images fit in one job; skipped the rest.`);
      break;
    }
    if (!isImageFile(file)) {
      errors.push(`"${file.name}" is not a supported image.`);
      continue;
    }
    if (file.size === 0) {
      errors.push(`"${file.name}" is empty.`);
      continue;
    }
    if (file.size > maxFileBytes) {
      errors.push(`"${file.name}" is ${formatBytes(file.size)}; the limit is ${settings.max_file_mb} MB per image.`);
      continue;
    }
    if (totalBytes + file.size > maxTotalBytes) {
      errors.push(`Skipped "${file.name}": the queue would exceed the ${settings.max_total_mb} MB total limit.`);
      continue;
    }
    state.queue.push({
      id: state.nextQueueId++,
      file,
      url: URL.createObjectURL(file),
    });
    totalBytes += file.size;
  }

  if (errors.length) showQueueError(errors.join(" "));
  else hideQueueError();
  renderQueue();
}

function clearQueue({ hideError = true } = {}) {
  for (const item of state.queue) URL.revokeObjectURL(item.url);
  state.queue = [];
  if (hideError) hideQueueError();
  renderQueue();
}

function removeQueueItem(id) {
  if (isBusy()) return;
  const index = state.queue.findIndex((item) => item.id === id);
  if (index === -1) return;
  URL.revokeObjectURL(state.queue[index].url);
  state.queue.splice(index, 1);
  hideQueueError();
  renderQueue();
}

function moveQueueItem(id, direction) {
  if (isBusy()) return;
  const index = state.queue.findIndex((item) => item.id === id);
  const target = index + direction;
  if (index === -1 || target < 0 || target >= state.queue.length) return;
  [state.queue[index], state.queue[target]] = [state.queue[target], state.queue[index]];
  renderQueue();
}

function renderQueue() {
  const queue = state.queue;
  const busy = isBusy();
  const wrap = $("queue-wrap");
  const list = $("queue-list");
  const clearButton = $("clear-queue-btn");
  const dropzone = $("dropzone");

  clearButton.disabled = busy || queue.length === 0;
  wrap.hidden = queue.length === 0;
  dropzone.classList.toggle("disabled", busy);
  dropzone.setAttribute("aria-disabled", busy ? "true" : "false");

  const totalBytes = queue.reduce((sum, item) => sum + item.file.size, 0);
  $("queue-summary").textContent = `${queue.length} image${queue.length === 1 ? "" : "s"} · ${formatBytes(totalBytes)}`;

  list.innerHTML = queue
    .map((item, index) => {
      const name = escapeHtml(item.file.name);
      const typeLabel = escapeHtml(item.file.type || "image");
      return `
        <li class="queue-item" data-id="${item.id}">
          <span class="queue-position">${index + 1}</span>
          <img class="queue-thumb" src="${item.url}" alt="" loading="lazy">
          <div class="queue-info">
            <span class="queue-name" title="${name}">${name}</span>
            <span class="queue-meta">${formatBytes(item.file.size)} · ${typeLabel}</span>
          </div>
          <div class="queue-actions">
            <button type="button" class="icon-btn" data-action="up" aria-label="Move ${name} up" title="Move up" ${index === 0 || busy ? "disabled" : ""}>↑</button>
            <button type="button" class="icon-btn" data-action="down" aria-label="Move ${name} down" title="Move down" ${index === queue.length - 1 || busy ? "disabled" : ""}>↓</button>
            <button type="button" class="icon-btn remove" data-action="remove" aria-label="Remove ${name}" title="Remove" ${busy ? "disabled" : ""}>✕</button>
          </div>
        </li>`;
    })
    .join("");

  updateStartButton();
}

function updateStartButton() {
  const button = $("start-btn");
  const hint = $("start-hint");
  const count = state.queue.length;

  if (state.starting) {
    button.disabled = true;
    button.textContent = "Uploading…";
    hint.textContent = "Sending images to the server…";
    return;
  }

  button.textContent = "Extract Text →";
  const job = state.currentJob;

  if (isJobActive(job)) {
    button.disabled = true;
    const finished = job.completed + job.failed;
    hint.textContent =
      job.status === "queued"
        ? "A job is queued — waiting to start…"
        : `Job in progress (${finished}/${job.total}). Wait for it to finish before starting another.`;
    return;
  }

  if (!count) {
    button.disabled = true;
    hint.textContent = state.engine
      ? state.ready
        ? "Add at least one image to begin."
        : "Engine is not ready — check the OCR engine and model in the sidebar."
      : "Checking the OCR engine…";
    return;
  }

  if (!state.engine) {
    button.disabled = true;
    hint.textContent = "Checking the OCR engine…";
    return;
  }

  if (!state.ready) {
    button.disabled = true;
    hint.textContent = "Engine is not ready — check the engine service and configured model, then refresh.";
    return;
  }

  button.disabled = false;
  hint.textContent = `${count} image${count === 1 ? "" : "s"} queued · processed one at a time.`;
}

/* ---------- Jobs ---------- */

async function startJob() {
  if (state.starting || isBusy() || state.queue.length === 0 || !state.ready) return;

  hideQueueError();
  const items = state.queue.slice();
  const form = new FormData();
  items.forEach((item) => form.append("images", item.file, item.file.name));

  state.starting = true;
  renderQueue();
  updateStartButton();

  try {
    const job = await fetchJson("/api/jobs", {
      method: "POST",
      headers: { "X-Requested-With": "image-to-text" },
      body: form,
    });
    state.starting = false;
    clearQueue();
    state.currentJob = job;
    renderJob(job);
    schedulePoll(250);
  } catch (error) {
    state.starting = false;
    if (error.status === 409 && error.data && error.data.active_job_id) {
      clearQueue();
      showQueueError("Another job is already running — showing its progress instead.");
      await trackJob(error.data.active_job_id);
    } else {
      showQueueError(error.message || String(error));
    }
  } finally {
    state.starting = false;
    renderQueue();
    updateStartButton();
  }
}

function schedulePoll(delay) {
  clearTimeout(state.pollTimer);
  state.pollTimer = setTimeout(pollJob, delay);
}

async function pollJob() {
  state.pollTimer = null;
  const id = state.currentJob && state.currentJob.id;
  if (!id) return;

  try {
    const job = await fetchJson(`/api/jobs/${encodeURIComponent(id)}`, { cache: "no-store" });
    if (!state.currentJob || state.currentJob.id !== id) return;
    state.currentJob = job;
    renderJob(job);
    if (isJobActive(job)) {
      schedulePoll(700);
    } else {
      refreshHealth();
    }
  } catch (error) {
    if (!state.currentJob || state.currentJob.id !== id) return;
    setText("progress-label", `Connection problem while checking the job: ${error.message}. Retrying…`);
    schedulePoll(2000);
  }
}

async function trackJob(id) {
  if (!id || state.loadingJobId === id) return;
  if (state.currentJob && state.currentJob.id === id && isJobActive(state.currentJob)) {
    schedulePoll(0);
    return;
  }
  state.loadingJobId = id;
  try {
    const job = await fetchJson(`/api/jobs/${encodeURIComponent(id)}`, { cache: "no-store" });
    state.currentJob = job;
    renderJob(job);
    if (isJobActive(job)) schedulePoll(700);
  } catch (error) {
    if (!state.currentJob) {
      showQueueError(`Could not load the job: ${error.message || String(error)}`);
    }
  } finally {
    state.loadingJobId = null;
    updateStartButton();
  }
}

async function restoreLatestJob() {
  if (state.currentJob || state.starting) return;
  try {
    const data = await fetchJson("/api/jobs?limit=1", { cache: "no-store" });
    if (state.currentJob || state.starting) return;
    const latest = Array.isArray(data.jobs) ? data.jobs[0] : null;
    if (latest) await trackJob(latest.id);
  } catch (_) {
    // The health poll will report API connectivity problems.
  }
}

function renderJob(job) {
  if (!job) return;
  const finished = job.completed + job.failed;
  const percent = job.total > 0 ? (finished / job.total) * 100 : 0;
  const active = isJobActive(job);

  let barClass = "info";
  if (job.status === "failed") barClass = "crit";
  else if (job.status === "completed") barClass = job.failed > 0 ? "warn" : "good";

  $("progress-panel").hidden = false;
  $("empty-state").hidden = true;
  setBar("progress-bar", percent, barClass);
  setBar("pipeline-bar", percent, barClass);
  $("progress-count").textContent = `${finished} / ${job.total}`;

  let readout = "Idle";
  if (job.status === "queued") readout = "Queued";
  else if (job.status === "running") readout = `${finished} / ${job.total}`;
  else if (job.status === "completed") readout = job.failed > 0 ? "Warnings" : "Done";
  else if (job.status === "failed") readout = "Failed";
  $("pipeline-readout").textContent = readout;

  let label = "";
  const activeIndex = job.current_index;
  const activeItem = activeIndex ? job.items[activeIndex - 1] : null;
  if (job.status === "queued") {
    label = "Queued — waiting for the worker to pick up this job…";
  } else if (job.status === "running") {
    if (activeItem && activeItem.status === "preprocessing") {
      label = `Preparing image ${activeIndex} of ${job.total} · ${activeItem.filename}`;
    } else if (activeItem && activeItem.status === "transcribing") {
      label = `Transcribing image ${activeIndex} of ${job.total} · ${activeItem.filename} — the OCR engine is generating text…`;
    } else {
      label = `Working on image ${activeIndex || Math.min(finished + 1, job.total)} of ${job.total}…`;
    }
  } else if (job.status === "completed") {
    label =
      job.failed > 0
        ? `Finished with warnings — ${job.completed} of ${job.total} pages extracted; ${job.failed} failed.`
        : `Finished — ${job.completed} page${job.completed === 1 ? "" : "s"} extracted and stitched.`;
  } else {
    label = job.error || "Job failed.";
  }
  $("progress-label").textContent = label;

  renderJobPill(job);
  $("job-items").innerHTML = job.items.map(renderJobItem).join("");
  renderResult(job);
  updateStartButton();
  if (!active) renderQueue();
}

function renderJobPill(job) {
  const pill = $("job-pill");
  const finished = job.completed + job.failed;
  pill.hidden = false;
  pill.title = `Job ${job.id}`;

  if (job.status === "queued") {
    pill.className = "status-pill running";
    pill.textContent = `Queued · ${job.total} image${job.total === 1 ? "" : "s"}`;
  } else if (job.status === "running") {
    pill.className = "status-pill running";
    pill.textContent = `Running · ${finished}/${job.total}`;
  } else if (job.status === "completed" && job.failed > 0) {
    pill.className = "status-pill degraded";
    pill.textContent = `Done with warnings · ${job.completed}/${job.total}`;
  } else if (job.status === "completed") {
    pill.className = "status-pill ready";
    pill.textContent = `Done · ${job.completed}/${job.total}`;
  } else {
    pill.className = "status-pill stopped";
    pill.textContent = "Job failed";
  }
}

function renderJobItem(item) {
  const badges = {
    queued: ["unknown", "Queued"],
    preprocessing: ["info", "Preparing"],
    transcribing: ["info", "Transcribing"],
    done: ["running", "Done"],
    failed: ["stopped", "Failed"],
  };
  const [badgeClass, badgeLabel] = badges[item.status] || ["unknown", item.status];

  const meta = [formatBytes(item.size_bytes)];
  if (item.original_width && item.original_height) {
    let dims = `${item.original_width}×${item.original_height}`;
    if (
      item.processed_width &&
      item.processed_height &&
      (item.processed_width !== item.original_width || item.processed_height !== item.original_height)
    ) {
      dims += ` → ${item.processed_width}×${item.processed_height}`;
    }
    meta.push(dims);
  }
  if (item.characters !== null && item.characters !== undefined) {
    meta.push(`${formatNumber(item.characters)} chars`);
  }
  if (item.duration_ms !== null && item.duration_ms !== undefined) {
    meta.push(formatDuration(item.duration_ms));
  }

  const stateClass = item.status === "done" || item.status === "failed" ? item.status : "";
  return `
    <li class="job-item ${stateClass}">
      <span class="job-index">${item.index}</span>
      <div class="job-file">
        <span class="job-name" title="${escapeHtml(item.filename)}">${escapeHtml(item.filename)}</span>
        <span class="job-meta">${escapeHtml(meta.join(" · "))}</span>
      </div>
      <span class="badge ${badgeClass}">${badgeLabel}</span>
      ${item.error ? `<div class="job-error">${escapeHtml(item.error)}</div>` : ""}
    </li>`;
}

function renderResult(job) {
  const result = job.result;
  if (!result || !Array.isArray(result.pages) || result.pages.length === 0) {
    $("result-panel").hidden = true;
    return;
  }

  $("result-panel").hidden = false;
  const shortId = String(job.id || "").slice(0, 8);
  const mdLink = $("download-md");
  const txtLink = $("download-txt");
  mdLink.href = `/api/jobs/${encodeURIComponent(job.id)}/download?format=md`;
  mdLink.setAttribute("download", `image-to-text-${shortId}.md`);
  txtLink.href = `/api/jobs/${encodeURIComponent(job.id)}/download?format=txt`;
  txtLink.setAttribute("download", `image-to-text-${shortId}.txt`);

  const pageCount = result.pages.length;
  const stats = [
    `<span class="stat-chip"><strong>${pageCount}</strong> page${pageCount === 1 ? "" : "s"}</span>`,
    `<span class="stat-chip"><strong>${formatNumber(result.characters)}</strong> characters</span>`,
    result.overlaps_removed > 0
      ? `<span class="stat-chip"><strong>${result.overlaps_removed}</strong> duplicate line${result.overlaps_removed === 1 ? "" : "s"} trimmed at <strong>${result.overlap_joins}</strong> join${result.overlap_joins === 1 ? "" : "s"}</span>`
      : `<span class="stat-chip"><strong>0</strong> overlaps trimmed</span>`,
    `<span class="stat-chip">model <strong>${escapeHtml(result.model || job.model)}</strong></span>`,
  ];
  $("result-stats").innerHTML = stats.join("");

  const alert = $("result-alert");
  if (job.failed > 0) {
    alert.hidden = false;
    alert.className = "alert warn";
    alert.textContent = isJobActive(job)
      ? `${job.failed} image${job.failed === 1 ? "" : "s"} failed so far; processing continues for the remaining images.`
      : `${job.failed} image${job.failed === 1 ? "" : "s"} failed and ${job.failed === 1 ? "is" : "are"} not included in this output. The ${pageCount} successful page${pageCount === 1 ? "" : "s"} ${pageCount === 1 ? "is" : "are"} stitched below.`;
  } else {
    alert.hidden = true;
    alert.textContent = "";
  }

  $("result-pages").innerHTML = result.pages
    .map((page) => {
      const badges = [];
      if (page.overlap_lines_removed > 0) {
        badges.push(
          `<span class="badge info" title="Repeated lines from the previous page were trimmed">−${page.overlap_lines_removed} overlap line${page.overlap_lines_removed === 1 ? "" : "s"}</span>`
        );
      }
      badges.push(
        `<span class="badge neutral">${page.characters > 0 ? `${formatNumber(page.characters)} chars` : "empty"}</span>`
      );
      const body = page.text
        ? `<pre class="result-text">${escapeHtml(page.text)}</pre>`
        : `<pre class="result-text empty">No readable text detected.</pre>`;
      return `
        <article class="result-page">
          <div class="result-page-head">
            <div class="result-page-id">
              <span class="result-page-title">Page ${page.index}</span>
              <span class="result-page-file" title="${escapeHtml(page.filename)}">${escapeHtml(page.filename)}</span>
            </div>
            <div class="result-page-badges">${badges.join("")}</div>
          </div>
          ${body}
        </article>`;
    })
    .join("");
}

/* ---------- Clipboard ---------- */

async function copyText(text) {
  if (navigator.clipboard && window.isSecureContext) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch (_) {
      // Fall through to the legacy path below.
    }
  }
  try {
    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.top = "-1000px";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.focus();
    textarea.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(textarea);
    return ok;
  } catch (_) {
    return false;
  }
}

async function copyResult() {
  const text = state.currentJob && state.currentJob.result ? state.currentJob.result.text : "";
  if (!text) return;
  const button = $("copy-btn");
  const ok = await copyText(text);
  button.textContent = ok ? "Copied!" : "Copy failed";
  setTimeout(() => {
    button.textContent = "Copy text";
  }, 1400);
}

/* ---------- Wiring ---------- */

function bindEvents() {
  $("refresh-btn").addEventListener("click", () => refreshHealth());
  $("start-btn").addEventListener("click", () => startJob());
  $("clear-queue-btn").addEventListener("click", () => {
    if (!isBusy()) clearQueue();
  });
  $("copy-btn").addEventListener("click", () => copyResult());

  const dropzone = $("dropzone");
  const fileInput = $("file-input");

  dropzone.addEventListener("click", () => {
    if (isBusy()) {
      showQueueError("A job is running. Wait for it to finish before adding more images.");
      return;
    }
    fileInput.click();
  });

  dropzone.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" && event.key !== " ") return;
    event.preventDefault();
    if (!isBusy()) fileInput.click();
  });

  fileInput.addEventListener("change", () => {
    addFiles(fileInput.files);
    fileInput.value = "";
  });

  dropzone.addEventListener("dragenter", (event) => {
    event.preventDefault();
    if (!isBusy()) dropzone.classList.add("dragging");
  });
  dropzone.addEventListener("dragover", (event) => {
    event.preventDefault();
    if (!isBusy()) dropzone.classList.add("dragging");
  });
  dropzone.addEventListener("dragleave", (event) => {
    if (!dropzone.contains(event.relatedTarget)) dropzone.classList.remove("dragging");
  });
  dropzone.addEventListener("drop", (event) => {
    event.preventDefault();
    dropzone.classList.remove("dragging");
    if (isBusy()) {
      showQueueError("A job is running. Wait for it to finish before adding more images.");
      return;
    }
    addFiles(event.dataTransfer ? event.dataTransfer.files : []);
  });

  // Prevent dropping a file outside the dropzone from navigating the page away.
  window.addEventListener("dragover", (event) => {
    if (event.dataTransfer && Array.from(event.dataTransfer.types || []).includes("Files")) {
      event.preventDefault();
    }
  });
  window.addEventListener("drop", (event) => {
    if (event.dataTransfer && Array.from(event.dataTransfer.types || []).includes("Files")) {
      event.preventDefault();
    }
  });

  $("queue-list").addEventListener("click", (event) => {
    const button = event.target.closest("button[data-action]");
    if (!button || button.disabled) return;
    const item = button.closest(".queue-item");
    if (!item) return;
    const id = Number(item.dataset.id);
    const action = button.dataset.action;
    if (action === "remove") removeQueueItem(id);
    else if (action === "up") moveQueueItem(id, -1);
    else if (action === "down") moveQueueItem(id, 1);
  });

  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) refreshHealth();
  });
}

function init() {
  bindEvents();
  renderQueue();
  updateStartButton();
  restoreLatestJob();
  refreshHealth();
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", init);
} else {
  init();
}
