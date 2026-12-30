# Image to Text

A small home-server service that turns a stack of images into one downloadable text file. It serves a dark UI matching the home dashboard, accepts multiple images, sends them **one at a time** to a local OCR engine (**llama.cpp** by default, with optional Ollama support), and stitches the pages into Markdown and plain text.

Built with Rust: `axum` + `tokio` for the server, `image` for decode/resize preprocessing, `reqwest` for the OCR engine HTTP API, and [`similar`](https://github.com/mitsuhiko/similar) for overlap-aware page stitching.

## Features

- **Multi-image upload UI** with drag & drop, thumbnails, per-file validation, reorder (queue order = stitch order), and live progress.
- **Configurable OCR backend** with automatic detection: llama.cpp's OpenAI-compatible `/v1/chat/completions` endpoint (default) or Ollama's `/api/generate` endpoint (`stream: false`, temperature `0`). Only one job runs at a time so it fits an 8 GiB CPU-only home server.
- **Image preprocessing**: decodes JPEG/PNG/WebP/GIF/BMP/TIFF, flattens transparency onto white, downscales so the longest edge fits `IMAGE_MAX_DIMENSION` (Lanczos3, no upscaling), and re-encodes as JPEG for the model.
- **Stitching with `similar`**: compares the end of each page with the start of the next page using a character-level diff, tolerating whitespace, case, punctuation, and minor OCR differences. Matching lines are trimmed from the following page and reported in the UI. Single short repeated lines (headings) are not trimmed, and changed page numbers such as "Chapter 1" → "Chapter 2" are never treated as overlap.
- **Downloadable output**: Markdown (`.md`, with per-page headings) and plain text (`.txt`), plus a copy-to-clipboard button. Partial output is available as soon as the first page finishes.
- **Partial failures don't lose the job**: a bad image or one failed engine call is marked failed and skipped; the remaining pages are still stitched and downloadable.
- **Engine health panel** shows the detected backend (`llama.cpp` or `ollama`), whether it is reachable, which model is configured, whether it is available, and the active pipeline settings.
- **In-memory job history**: the last 12 jobs are kept so a browser refresh restores the latest job. Jobs are lost on server restart by design (no database or volume needed).

## Quick start (local)

1. Start an OCR engine. The default setup uses llama.cpp with `ggml-org/GLM-OCR-GGUF:Q8_0` on host port 8081 (container port 8080):

   ```bash
   docker run -d --name llama-ocr -p 127.0.0.1:8081:8080 \
     -v "$PWD/llama-cache:/root/.cache/llama.cpp" \
     -e LLAMA_CACHE=/root/.cache/llama.cpp \
     ghcr.io/ggml-org/llama.cpp:server \
     -hf ggml-org/GLM-OCR-GGUF:Q8_0 \
     --host 0.0.0.0 --port 8080 --threads 4 --temp 0.02 -c 4096
   ```

   Any llama.cpp server model that accepts OpenAI-style `image_url` content can be used via `OCR_MODEL`. Ollama is also supported (for example `glm-ocr:latest` or a vision model such as `qwen3.5:4b`); either set `OCR_BACKEND=ollama`, or leave `OCR_BACKEND=auto` and point `OCR_URL` at Ollama on port 11434. The service probes `/api/tags` and llama.cpp's `/v1/models`, `/props`, and `/health` to detect which backend is serving.

2. Run the service:

   ```bash
   cargo run --release
   ```

3. Open <http://localhost:8766>.

### Docker

On Linux, the standalone Compose file uses `network_mode: host` so the container can reach llama.cpp on `127.0.0.1:8081`:

```bash
docker compose up -d --build
```

For a bridge-network container (including Docker Desktop on macOS/Windows), point `OCR_URL` at the host gateway and include the port:

```bash
docker build -t image-to-text:latest .
docker run -d --name image-to-text -p 8766:8766 \
  -e OCR_URL=http://host.docker.internal:8081 \
  -e OCR_MODEL=ggml-org/GLM-OCR-GGUF:Q8_0 \
  image-to-text:latest
```

The Dockerfile defaults to `OCR_URL=http://host.docker.internal:8081` and `OCR_BACKEND=auto`. On Linux with a bridge network, add `--add-host=host.docker.internal:host-gateway` (or use host networking). Note that `127.0.0.1` inside a bridge-network container refers to the container itself, not the host. Override `OCR_URL`, `OCR_BACKEND`, `OCR_MODEL`, `IMAGE_MAX_DIMENSION`, etc. with environment variables or a `.env` file.

## Configuration

| Variable | Default | Description |
|---|---|---|
| `PORT` | `8766` | HTTP listen port (all interfaces). |
| `STATIC_DIR` | `static` | Directory containing `index.html`, `style.css`, `app.js`. |
| `OCR_BACKEND` | `auto` | Backend protocol: `auto` (detect from the URL), `llama` (llama.cpp), or `ollama`. |
| `OCR_URL` | `http://127.0.0.1:8081` | OCR engine base URL. The Docker image defaults to `http://host.docker.internal:8081`. Generic `OCR_URL` takes precedence; `LLAMA_URL` and legacy `OLLAMA_URL` are accepted as fallbacks. |
| `OCR_MODEL` | `ggml-org/GLM-OCR-GGUF:Q8_0` | Model name/spec sent to the engine. `LLAMA_MODEL` and legacy `OLLAMA_MODEL` are accepted as fallbacks. For llama.cpp this is the `-hf` model spec (or loaded model alias); for Ollama it is the model name and `:latest` is matched automatically. |
| `OCR_TIMEOUT_SECS` | `600` | Per-image inference timeout (10–3600). Legacy `OLLAMA_TIMEOUT_SECS` is also accepted. |
| `OCR_PROMPT` | built-in OCR prompt | Override the transcription instructions sent to the model. |
| `IMAGE_MAX_DIMENSION` | `1600` | Longest edge after preprocessing (256–4096). Larger images are downscaled, never upscaled. |
| `MAX_IMAGES` | `20` | Maximum images per job (1–50). |
| `MAX_FILE_MB` | `20` | Maximum size per image (1–100). |
| `MAX_TOTAL_MB` | `100` | Maximum total upload size per job (at least `MAX_FILE_MB`, up to 400). |
| `RUST_LOG` | `image_to_text=info` | Tracing filter. |

In `auto` mode the service probes the configured URL on each status/transcription check: Ollama is detected via `/api/tags` with a `models` array; llama.cpp is detected via `/v1/models`, `/props`, or `/health`. The selected backend is reported in `/api/status` as `engine.backend`.

The built-in prompt asks the model to transcribe all readable text exactly, preserve reading order, paragraphs, lists, headings, and tables (as Markdown tables), avoid commentary/code fences, and return an empty response when there is no readable text.

## API

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/health` | Liveness probe: `{"status":"ok",...}`. Does not require the OCR engine. |
| `GET` | `/api/status` | Engine health (`online`, `ready`, `backend`, `endpoint`, `model`, `model_available`, `available_models`), settings, active job id. |
| `GET` | `/api/jobs?limit=12` | Recent jobs, newest first (summaries only). |
| `POST` | `/api/jobs` | Upload images (`multipart/form-data`, field `images`, repeated). Requires `X-Requested-With: image-to-text`. Returns `202` with the queued job, or `409` with `active_job_id` if a job is already running. |
| `GET` | `/api/jobs/{id}` | Full job: status, per-image state, live stitched result. |
| `GET` | `/api/jobs/{id}/download?format=md\|txt` | Download the stitched document as an attachment. |

```bash
# Start a job
JOB=$(curl -sS -X POST http://localhost:8766/api/jobs \
  -H 'X-Requested-With: image-to-text' \
  -F 'images=@page-1.png' \
  -F 'images=@page-2.jpg' | jq -r .id)

# Poll progress
curl -sS "http://localhost:8766/api/jobs/$JOB" | jq '{status, completed, failed, current_index}'

# Download the stitched output
curl -sS -OJ "http://localhost:8766/api/jobs/$JOB/download?format=md"
curl -sS -OJ "http://localhost:8766/api/jobs/$JOB/download?format=txt"
```

Job statuses: `queued`, `running`, `completed` (at least one page succeeded; check `failed` for partial failures), `failed` (all images failed). Per-image statuses: `queued`, `preprocessing`, `transcribing`, `done`, `failed`.

## How stitching works

1. Model output is cleaned: line endings normalized, control characters removed, trailing spaces stripped, blank-line runs collapsed, and a response wrapped entirely in a code fence is unwrapped.
2. For each new page, the previous non-empty page's trailing lines are compared with the new page's leading lines, trying the largest overlap first (up to 40 lines).
3. Lines are normalized (whitespace collapsed, lowercased). Exact matches are accepted; near matches are accepted only when they are long enough, differ in length by at most 20%, are at least 93% similar under `similar`'s character diff, and are not just a changed page number.
4. The matched lines are removed from the new page; the trimmed count is shown per page and in the stats row.
5. Markdown and plain-text documents are regenerated after every page so the UI can show partial output while the job is still running. Downloads contain only the continuous stitched text, with no per-page markers or filenames.

## Project layout

```text
src/
  main.rs        # axum router, upload/download/job/status handlers, shutdown
  config.rs      # environment configuration and defaults
  jobs.rs        # in-memory job store and the sequential per-image worker
  preprocess.rs  # image decode, alpha flattening, resize, JPEG encoding
  engine.rs      # configurable reqwest client: llama.cpp /v1/chat/completions + Ollama /api/generate, auto-detection
  stitch.rs      # cleanup, similar-based overlap detection, MD/TXT rendering
static/
  index.html     # single-page UI
  style.css      # home-dashboard dark theme
  app.js         # upload queue, polling, progress, result preview
Dockerfile
docker-compose.yml
```

## Tests

```bash
cargo test
```

Unit tests cover preprocessing (resize, aspect ratio, transparency flattening, invalid input), backend mode parsing, Ollama model matching, chat-content extraction, output cleanup, overlap detection (exact, fuzzy, changed page numbers, short headings), and Markdown/plain-text rendering.

## Notes and limits

- This is a LAN service with no authentication, like the rest of the home-server UIs. Do not expose it directly to the internet; use a VPN for remote access.
- Jobs live in memory, so a server restart clears history. Downloads are generated from the in-memory result.
- One job runs at a time and images within it are strictly sequential. This matches the single-model llama.cpp server setup and avoids loading multiple model requests into 8 GiB of RAM.
- OCR quality and speed depend on the model and quantization. `ggml-org/GLM-OCR-GGUF` on CPU can take time per dense page; the default 600 s per-image timeout is deliberately generous.
