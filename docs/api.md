# HTTP API Reference

By default, `mc serve` listens on `http://127.0.0.1:11434`. Non-loopback bindings are refused until authentication is implemented.

## Error Format and Status Codes

Non-streaming errors return JSON:

```json
{ "error": "human-readable message" }
```

| HTTP Status | Meaning |
| --- | --- |
| `400 Bad Request` | Malformed request body/query, invalid TOML, or model does not declare the requested inference task. |
| `404 Not Found` | Resource does not exist or path identifier is invalid. |
| `409 Conflict` | Resolution failure, missing installed engine/driver, digest mismatch, task/protocol mismatch, or package still referenced by a model lock. |
| `429 Too Many Requests` | Model `lifecycle.max_in_flight` concurrency limit reached. |
| `502 Bad Gateway` | Upstream remote source or inference engine error. |
| `503 Service Unavailable` | Engine/driver failed to start, timed out waiting for readiness, or crashed. |
| `500 Internal Server Error` | Unexpected server/filesystem error. |

## Health and Status

| Method & Path | Description |
| --- | --- |
| `GET /healthz` | Returns `200 OK` with `{"status": "ok"}`. |
| `GET /api/v1/status` | Returns `{"service": "modelcruise", "version": "...", "api_version": 1}`. |

## Management API (`/api/v1`)

### Registry Sources

| Method & Path | Body / Query | Response |
| --- | --- | --- |
| `GET /api/v1/sources` | — | `200` `{"sources": [SourceSummary]}` |
| `POST /api/v1/sources` | `{"id", "git", "ref"?, "root"?}` | `201` `{"source": SourceSummary}` |
| `POST /api/v1/sources/{id}/update` | — | `200` `{"source": SourceSummary}` |
| `DELETE /api/v1/sources/{id}` | — | `200` `{"removed": "<id>"}` |

### Engines, Drivers, and Packages

| Method & Path | Body / Query | Response |
| --- | --- | --- |
| `GET /api/v1/engines` | — | `200` `{"engines": [InstalledPackage]}` |
| `GET /api/v1/engines/{name}` | — | `200` `{"engine": EngineDefinition, "installed": [InstalledPackage]}` |
| `POST /api/v1/engines/{name}/install` | optional `{"variant"?, "version"?}` | `200` `{"engine", "engine_version", "already_installed", "package"}` |
| `GET /api/v1/drivers` | — | `200` `{"drivers": [InstalledPackage]}` |
| `GET /api/v1/drivers/{name}` | — | `200` `{"driver": "<name>", "installed": [InstalledPackage]}` |
| `POST /api/v1/drivers/{name}/install` | optional `{"version"?}` | `200` `{"driver", "already_installed", "package"}` |
| `GET /api/v1/packages` | — | `200` `{"packages": [InstalledPackage]}` |
| `DELETE /api/v1/packages/{kind}/{name}/{version}` | `kind` is `engine` or `driver` | `200` `{"removed": "<kind>/<name>/<version>"}` (`409` if referenced by a model lock) |

### Models and Running Processes

| Method & Path | Body / Query | Response |
| --- | --- | --- |
| `GET /api/v1/models` | — | `200` `{"models": [ModelSummary]}` |
| `POST /api/v1/models` | Raw UTF-8 `model.toml` body | `200` `{"name": "<model>"}` (stores `model.toml` and clears any stale lock) |
| `GET /api/v1/models/{name}` | — | `200` `{"name", "installed", "definition", "lock"}` |
| `DELETE /api/v1/models/{name}` | — | `200` `{"removed": "<name>"}` |
| `POST /api/v1/models/pull` | `{"name", "definition"?: "catalog" \| "stored"}`; query `?dry_run=true\|false` | Dry run: `200` JSON pull plan. Normal: `200` `application/x-ndjson` event stream. |
| `POST /api/v1/models/{name}/load` | — | `200` `{"model", "pid", "port", "driver"?: {"name", "version", "pid", "port"}}` |
| `POST /api/v1/models/{name}/unload` | — | `200` `{"unloaded": "<name>"}` |
| `GET /api/v1/ps` | — | `200` `{"models": [ProcessSummary]}` |
| `POST /api/v1/prune` | optional `{"older_than_secs"?: positive integer}` | `200` `{"removed": ["<job-id>", ...]}` (prunes terminal jobs and their artifacts; `400` when `older_than_secs` is `0`) |

#### Pull NDJSON Events

Errors before downloading begins (validation, missing engine/driver, source resolution failure) return a standard JSON `4xx`/`5xx` response. Once streaming starts (`application/x-ndjson`), each line is one JSON object with an `event` field:

- `{"event": "file_start", "path": "...", "size": 123, "sha256": "..."}`
- `{"event": "progress", "path": "...", "downloaded": 64, "total": 123}`
- `{"event": "file_done", "path": "...", "sha256": "...", "size": 123, "reused": false}`
- `{"event": "complete", "model": "...", "engine": "...", "engine_version": "...", "variant": "...", "package": "...", "package_version": "...", "driver"?: {"name", "version"}}`
- `{"event": "error", "message": "..."}`

## Inference API (`/v1`)

All inference routes except `POST /v1/audio/transcriptions` require a JSON object body containing a non-empty string `"model"` field. `POST /v1/audio/transcriptions` requires a `multipart/form-data` body with a non-empty `model` form field and forwards the original multipart payload and `Content-Type` unchanged. The image and video generation routes also require an object `"workflow"` field, which is submitted to ComfyUI as `prompt`. If the model is installed but not currently loaded, the server loads it automatically before forwarding. Upstream HTTP status codes and `Content-Type` headers (including `text/event-stream` for SSE and audio response types) are forwarded directly for `openai-http` and `systemone-http` routes; generation routes return the job responses documented below.

| Method & Path | Required Model Task | Upstream Protocol & Path | Notes |
| --- | --- | --- | --- |
| `POST /v1/chat/completions` | `chat` | `openai-http` -> `/v1/chat/completions` | Supports SSE streaming when `"stream": true`. |
| `POST /v1/embeddings` | `embedding` | `openai-http` -> `/v1/embeddings` | OpenAI-compatible embeddings payload. |
| `POST /v1/rerank` | `rerank` | `openai-http` -> `/v1/rerank` | Document reranking payload. |
| `POST /v1/audio/speech` | `tts` | `openai-http` -> `/v1/audio/speech` | JSON speech synthesis payload; upstream audio response bytes and `Content-Type` are forwarded. |
| `POST /v1/audio/transcriptions` | `asr` | `openai-http` -> `/v1/audio/transcriptions` | `multipart/form-data` with a non-empty `model` field and audio payload (for example `file`); original payload and `Content-Type` are forwarded. |
| `POST /v1/images/generations` | `image_generation` | `comfyui-http` job workflow | Requires a `workflow` object. Synchronous by default; `Prefer: respond-async` returns `202` with a job and `Location`. |
| `POST /v1/videos/generations` | `video_generation` | `comfyui-http` job workflow | Requires a `workflow` object. Always returns `202` with a job and `Location`. |
| `POST /v1/decisions` | `decision` | `systemone-http` -> `/v1/systemone` | System One decisions (`state` + `questions` of kind `noul`, `choice`, `score` -> `answers`). |
| `POST /v1/systemone` | `decision` | `systemone-http` -> `/v1/systemone` | Alias of `POST /v1/decisions`. |

Example speech synthesis request (`POST /v1/audio/speech`):

```json
{ "model": "example-tts", "input": "Hello", "voice": "alloy", "response_format": "mp3" }
```

For `POST /v1/audio/transcriptions`, send `multipart/form-data` with a non-empty `model` field such as `example-asr` and the audio `file` field; the upstream response body is forwarded unchanged.

Example System One decision request (`state` may be any text or JSON value; `questions` is an object keyed by question id):

```json
{
  "model": "example-decision",
  "state": "The service returned 503.",
  "questions": {
    "is_error": { "type": "noul", "instructions": "Is this a failure?" },
    "severity": {
      "type": "choice",
      "instructions": "How severe is the failure?",
      "criteria": { "low": "minor issue", "high": "major outage" }
    },
    "urgency": {
      "type": "score",
      "instructions": "How urgent is this?",
      "criteria": ["can wait", "this week", "today", "right now"]
    }
  }
}
```

Example System One response (illustrative values):

```json
{
  "model": "example-decision",
  "answers": {
    "is_error": { "type": "noul", "noul": 0.5 },
    "severity": {
      "type": "choice",
      "choice": "high",
      "probabilities": { "low": 0.4, "high": 0.6 },
      "confidence": 0.2
    },
    "urgency": {
      "type": "score",
      "score": 1.5,
      "legend": { "0": "can wait", "1": "this week", "2": "today", "3": "right now" },
      "probabilities": { "0": 0.25, "1": 0.25, "2": 0.25, "3": 0.25 },
      "confidence": 0.1
    }
  },
  "usage": { "input_tokens": 443, "output_tokens": 0 }
}
```

## Image and Video Generation

### Request and Responses

Example image generation request:

```json
{
  "model": "example-image",
  "workflow": {
    "1": { "class_type": "ExampleNode", "inputs": {} }
  }
}
```

`POST /v1/images/generations` is synchronous by default: the server waits for the job to finish and returns `200 OK` on completion:

```json
{
  "created": 1730000000,
  "model": "example-image",
  "job": "job-example",
  "data": [
    {
      "url": "/v1/jobs/job-example/files/0",
      "filename": "example.png",
      "content_type": "image/png",
      "size": 12345,
      "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    }
  ]
}
```

`created` is the job creation time in Unix seconds, and each `data` entry describes one stored artifact. A synchronous request returns `502 Bad Gateway` with the job error when the job fails and `409 Conflict` when the job is cancelled.

Send a `Prefer: respond-async` header (a case-insensitive token, optionally combined with other comma-separated preferences such as `wait=5`) to receive `202 Accepted`, a `Location: /v1/jobs/<id>` header, and the initial Job JSON. `POST /v1/videos/generations` accepts the same body shape and always responds `202 Accepted` with `Location` and the initial Job JSON. Use the job endpoints below to follow asynchronous work.

### Job Object and Statuses

Example completed job:

```json
{
  "id": "job-example",
  "model": "example-image",
  "task": "image_generation",
  "status": "completed",
  "progress": 1.0,
  "created_at": 1730000000,
  "started_at": 1730000001,
  "finished_at": 1730000004,
  "retention_secs": 86400,
  "files": [
    {
      "index": 0,
      "filename": "example.png",
      "content_type": "image/png",
      "size": 12345,
      "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
      "url": "/v1/jobs/job-example/files/0"
    }
  ]
}
```

- `id`, `model`, `task`: job identity and the requested generation task (`image_generation` or `video_generation`).
- `status`: one of `queued`, `running`, `completed`, `failed`, or `cancelled`.
- `progress`: normalized advisory progress from `0.0` to `1.0` (`1.0` only when completed). Running progress starts at `0.05`, moves to `0.25` once the ComfyUI prompt is submitted, and may use queue hints before completion.
- `created_at`, `started_at`, `finished_at`: Unix timestamps in seconds. `started_at`, `finished_at`, and `error` are omitted when unset.
- `error`: human-readable failure message for failed jobs.
- `retention_secs`: effective retention window used for pruning this job.
- `files`: stored artifacts, each with `index`, original `filename`, `content_type`, `size` in bytes, `sha256`, and the download `url`. `content_type` comes from the ComfyUI download response, falling back to the filename extension when the upstream type is missing or `application/octet-stream`.

Job records are persisted atomically under `$MC_HOME/jobs/<id>/job.json` and artifacts under `$MC_HOME/jobs/<id>/files/<index>`. When the server restarts, any persisted `queued` or `running` job is marked `failed` with the error `job interrupted by server restart`; generation jobs are not resumed or retried automatically.

### Job Endpoints

| Method & Path | Description |
| --- | --- |
| `GET /v1/jobs` | `200` `{"jobs": [Job, ...]}` ordered by newest creation time first. |
| `GET /v1/jobs/{id}` | `200` Job JSON, or `404` when the job does not exist. |
| `GET /v1/jobs/{id}/events` | `200` `text/event-stream` with Job JSON snapshots until the job reaches a terminal status. |
| `POST /v1/jobs/{id}/cancel` | Requests cancellation and returns `200` Job JSON. Cancelling an already terminal job is idempotent and returns its current record. |
| `GET /v1/jobs/{id}/files/{index}` | Returns the raw artifact bytes with its `Content-Type` and an `inline` `Content-Disposition`; `404` for an unknown job or file index. |

#### Job SSE Events

`GET /v1/jobs/{id}/events` sends an initial `data: <Job JSON>` frame with the current snapshot, then further frames as the job changes, and closes the stream after the terminal frame:

```text
data: {"id":"job-example","model":"example-image","task":"image_generation","status":"queued","progress":0.0,"created_at":1730000000,"retention_secs":86400,"files":[]}

data: {"id":"job-example","model":"example-image","task":"image_generation","status":"running","progress":0.6,"created_at":1730000000,"started_at":1730000001,"retention_secs":86400,"files":[]}

data: {"id":"job-example","model":"example-image","task":"image_generation","status":"completed","progress":1.0,"created_at":1730000000,"started_at":1730000001,"finished_at":1730000004,"retention_secs":86400,"files":[{"index":0,"filename":"example.png","content_type":"image/png","size":12345,"sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","url":"/v1/jobs/job-example/files/0"}]}

```

Intermediate updates may be coalesced for a slow consumer, but the stream always ends with the terminal snapshot. For a job that is already terminal, the stream contains that single snapshot and ends.

#### Cancellation

`POST /v1/jobs/{id}/cancel` marks an active job `cancelled`, records `finished_at`, signals the worker to stop polling, and attempts to cancel the upstream ComfyUI prompt. The worker does not overwrite a cancelled job if it finishes later. Upstream cancellation is best effort: the server calls `POST /queue` with `{"delete":[prompt_id]}` and `POST /interrupt` with `{"prompt_id": prompt_id}`; an error is reported only when both requests fail at the network level.

### ComfyUI Upstream Workflow

A `comfyui-http` engine is expected to expose a loopback HTTP API compatible with ComfyUI workflows:

- `POST /prompt` receives `{"prompt": <workflow>}` and returns a JSON object with a non-empty string `"prompt_id"`.
- `GET /history/{prompt_id}` returns an object keyed by the prompt id. A missing entry means the prompt is still running. `status.status_str == "error"` marks failure, using the latest `exception_message` from `status.messages` (or the entry `"error"` string) when available. `status.completed == false` also means running. Otherwise, the server scans every array item in `outputs` for objects with `filename`, `subfolder` (default `""`), and `type` (default `"output"`). A completed entry without output files fails the job.
- `GET /queue` is optional and supplies progress hints: `0.6` when the prompt id is in `queue_running`, `0.2` when it is in `queue_pending`, and `0.25` otherwise. Failures or missing `/queue` are ignored.
- `GET /view?filename=<filename>&subfolder=<subfolder>&type=<type>` downloads an output artifact.
- Cancellation uses best-effort `POST /queue` and `POST /interrupt` requests as described above.

While a job runs, it counts toward the model's `max_in_flight` concurrency limit and keeps the model from being idle-unloaded until polling and artifact downloads finish.

### Job Retention and Pruning

The effective retention window is the engine's optional `[lifecycle] job_retention_secs` setting, defaulting to `86400` seconds (one day). Each job records that value at submission. Terminal jobs (`completed`, `failed`, `cancelled`) older than their retention window—measured from `finished_at`, or `created_at` when `finished_at` is absent—are deleted together with their artifact directory. Queued and running jobs are never pruned. Expired terminal jobs are also cleaned lazily when job endpoints are used.

`POST /api/v1/prune` accepts an optional JSON body; an empty body or `{}` uses each job's own `retention_secs`, while `{"older_than_secs": N}` overrides the threshold with a positive number of seconds (`0` returns `400 Bad Request`). It returns `{"removed": ["<job-id>", ...]}`.

