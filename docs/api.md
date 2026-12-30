# HTTP API Reference

[README](../README.md) · [Architecture](architecture.md) · [Configuration & Registry](configuration.md) · **HTTP API**

By default, `mc serve` listens on `http://127.0.0.1:11434`. Non-loopback bindings are refused until authentication is implemented.

## Contents

- [Error Format and Status Codes](#error-format-and-status-codes)
- [Health and Status](#health-and-status)
- [Management API (`/api/v1`)](#management-api-apiv1)
- [Inference API (`/v1`)](#inference-api-v1)
  - [Speech Synthesis & Extension Fields](#speech-extension-fields)
  - [System One Decisions](#system-one-decisions)
- [Image and Video Generation](#image-and-video-generation)
  - [OpenAI-Compatible Image Generation](#openai-compatible-image-generation)
  - [ComfyUI Workflow Generation](#comfyui-workflow-generation)
  - [sd.cpp Native Generation](#sdcpp-native-generation)
  - [Job Object, Endpoints, SSE, & Cancellation](#job-object-and-statuses)
  - [Upstream Contracts (ComfyUI & sd.cpp)](#comfyui-upstream-workflow)
  - [Job Retention and Pruning](#job-retention-and-pruning)

## Error Format and Status Codes

Non-streaming errors (including unknown routes) return JSON:

```json
{ "error": "human-readable message" }
```

| HTTP Status | Meaning |
| --- | --- |
| `400 Bad Request` | Malformed request body/query, invalid TOML, invalid `older_than_secs`, invalid package source/archive metadata or entrypoint, unsupported package kind, or model does not declare the requested inference task. |
| `403 Forbidden` | Request rejected by the local `Host`/`Origin`/`Sec-Fetch-Site` guard: `{"error":"forbidden host"}` or `{"error":"forbidden origin"}`. |
| `404 Not Found` | Resource or route does not exist, or path identifier is invalid. |
| `409 Conflict` | Resolution failure, missing installed engine/driver, installed package digest mismatch, blob digest mismatch, task/protocol mismatch, duplicate source id, or package still referenced by a model lock. |
| `429 Too Many Requests` | Model `[lifecycle] max_in_flight` concurrency limit reached. |
| `502 Bad Gateway` | Upstream remote source (Git/HF/ModelScope/HTTP) error, rejected redirect or non-HTTPS redirect target, package download or checksum failure, or inference engine error (including redirect responses from an engine). |
| `503 Service Unavailable` | Engine/driver failed to start, timed out waiting for readiness, or crashed. |
| `500 Internal Server Error` | Unexpected server/filesystem error. The response body is the generic `{"error":"internal server error"}`; details are only logged server-side. |

All routes enforce a local-request guard. A request must carry exactly one `Host` header naming `localhost` (case-insensitive) or a loopback IP address (`127.0.0.0/8` or `[::1]`), with an optional numeric port; otherwise it fails with `403` `{"error":"forbidden host"}`. If an `Origin` header is present, it must be an `http://` loopback origin without credentials, path, query, or fragment (for example `http://127.0.0.1:11434` or `http://localhost`); `Sec-Fetch-Site: cross-site` is also rejected. Either fails with `403` `{"error":"forbidden origin"}`. Non-browser clients that omit `Origin` continue to work. This guard mitigates cross-origin and DNS-rebinding access; it is not authentication, and `mc serve` remains loopback-only.

## Health and Status

| Method & Path | Description |
| --- | --- |
| `GET /healthz` | Returns `200 OK` with `{"status": "ok"}`. |
| `GET /api/v1/status` | Returns `200 OK` with `{"service": "modelcruise", "version": "...", "api_version": 1}`. |

## Management API (`/api/v1`)

All JSON management request bodies reject unknown fields.

### Registry Sources

| Method & Path | Body / Query | Response |
| --- | --- | --- |
| `GET /api/v1/sources` | — | `200` `{"sources": [SourceSummary]}` |
| `POST /api/v1/sources` | `{"id", "git", "ref"?, "root"?}` | `201` `{"source": SourceSummary}` (clones the repository immediately) |
| `POST /api/v1/sources/{id}/update` | — | `200` `{"source": SourceSummary}` |
| `DELETE /api/v1/sources/{id}` | — | `200` `{"removed": "<id>"}` |

`SourceSummary` fields: `id`, `git`, `ref`, `root`, `cached` (boolean), `commit`.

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

`InstalledPackage` fields: `kind`, `name`, `version`, `variant`, `provides`, `protocol`, `wraps`, `entrypoint`, `args`, `env` (omitted when empty), `lifecycle`, `template_target`, `digest`.

Package installation errors map as follows: invalid `[source]` definitions, archive extraction or size-limit failures, missing entrypoints, and unsupported package kinds return `400 Bad Request`; download failures (including rejected redirects and download size limits) and checksum mismatches return `502 Bad Gateway`; other package failures return `500 Internal Server Error`. Installing an engine or driver reuses an existing installation only when its recorded digest matches the manifest's declared `sha256` (when present) and its other installed metadata matches; otherwise it downloads and reinstalls the package (`already_installed: false`).

### Models and Running Processes

| Method & Path | Body / Query | Response |
| --- | --- | --- |
| `GET /api/v1/models` | — | `200` `{"models": [ModelSummary]}` (installed models with a valid lock) |
| `POST /api/v1/models` | Raw UTF-8 `model.toml` body | `200` `{"name": "<model>"}` (stores `model.toml` and clears any stale lock) |
| `GET /api/v1/models/{name}` | — | `200` `{"name", "installed", "definition", "lock"}` (works for both installed and uninstalled catalog models) |
| `DELETE /api/v1/models/{name}` | — | `200` `{"removed": "<name>"}` (removes the model directory; shared blobs are kept) |
| `POST /api/v1/models/pull` | `{"name", "definition"?: "catalog" \| "stored"}` (defaults to `"catalog"`); query `?dry_run=true\|false` | Dry run: `200` JSON pull plan. Normal: `200` `application/x-ndjson` event stream. |
| `POST /api/v1/models/{name}/load` | — | `200` `{"model", "pid", "port", "driver"?: {"name", "version", "pid", "port"}}` |
| `POST /api/v1/models/{name}/unload` | — | `200` `{"unloaded": "<name>"}` |
| `GET /api/v1/ps` | — | `200` `{"models": [ProcessSummary]}` |
| `POST /api/v1/prune` | optional `{"older_than_secs"?: positive integer}` | `200` `{"removed": ["<job-id>", ...]}` (prunes terminal jobs and their artifacts; `400` when `older_than_secs` is `0`) |

- `ModelSummary` fields: `name`, `engine`, `engine_version`, `variant`, `package`, `package_version`.
- `ProcessSummary` fields: `name`, `pid`, `port`, `engine`, `engine_version`, `variant`, `package`, `package_version`, and optional `driver` (`{"name", "version", "pid", "port"}`).

Normal (non-dry-run) `POST /api/v1/models/pull` verifies that the resolved engine package (and driver package, if required) is installed and that its digest matches the manifest's declared `sha256`; a digest mismatch fails with `409 Conflict` before downloading or writing model state. Dry-run reports such a package as not installed.

#### Pull NDJSON Events

Errors before downloading begins (validation, missing installed engine/driver, task/protocol mismatch, source resolution failure) return a standard JSON `4xx`/`5xx` response. Once streaming starts (`application/x-ndjson`), each line is one JSON object with an `event` field:

- `{"event": "file_start", "path": "...", "size": 123, "sha256": "..."}`
- `{"event": "progress", "path": "...", "downloaded": 64, "total": 123}`
- `{"event": "file_done", "path": "...", "sha256": "...", "size": 123, "reused": false}`
- `{"event": "complete", "model": "...", "engine": "...", "engine_version": "...", "variant": "...", "package": "...", "package_version": "...", "driver"?: {"name", "version"}}`
- `{"event": "error", "message": "..."}`

## Inference API (`/v1`)

### OpenAI-Compatible Model Listing

| Method & Path | Response |
| --- | --- |
| `GET /v1/models` | `200` `{"object": "list", "data": [{"id": "<model>", "object": "model", "created": 1730000000, "owned_by": "modelcruise"}]}` (installed models with a valid lock, sorted by `id`) |
| `GET /v1/models/{model}` | `200` `{"id": "<model>", "object": "model", "created": 1730000000, "owned_by": "modelcruise"}`, or `404` when the identifier is invalid or the model is not installed |

`created` is the Unix timestamp (seconds) of the model's `model.lock.json` modification time (falling back to `0`).

All `POST` inference routes except `POST /v1/audio/transcriptions` require a JSON object body containing a non-empty string `"model"` field. `POST /v1/audio/transcriptions` requires a `multipart/form-data` body with a non-empty `model` form field and forwards the original multipart payload and `Content-Type` unchanged. The default Axum request-body limit is disabled for `POST /v1/audio/transcriptions` and `POST /v1/audio/speech`; upstream limits still apply.

If the target model is installed but not currently loaded, the server loads it automatically before forwarding (without implicitly downloading packages or weights). Upstream HTTP status codes and `Content-Type` headers (including `text/event-stream` for SSE, audio response types, and OpenAI image responses) are forwarded directly for `openai-http` and `systemone-http` routes; ComfyUI and sd.cpp generation routes return the job responses documented below.

| Method & Path | Required Model Task | Upstream Protocol & Path | Notes |
| --- | --- | --- | --- |
| `POST /v1/chat/completions` | `chat` | `openai-http` -> `/v1/chat/completions` | Supports SSE streaming when `"stream": true`. |
| `POST /v1/embeddings` | `embedding` | `openai-http` -> `/v1/embeddings` | OpenAI-compatible embeddings payload. |
| `POST /v1/rerank` | `rerank` | `openai-http` -> `/v1/rerank` | Document reranking payload. |
| `POST /v1/audio/speech` | `tts` | `openai-http` -> `/v1/audio/speech` | JSON speech synthesis payload; only `model` is read for routing and stays in the forwarded body. All additional JSON fields, including a `voice` object and upstream-specific fields, are forwarded unchanged. Upstream audio response bytes and `Content-Type` are forwarded. |
| `POST /v1/audio/transcriptions` | `asr` | `openai-http` -> `/v1/audio/transcriptions` | `multipart/form-data` with a non-empty `model` field and audio payload (for example `file`); original payload and `Content-Type` are forwarded. |
| `POST /v1/images/generations` | `image_generation` | `openai-http` -> `/v1/images/generations` | OpenAI-compatible image request (`model` plus upstream fields such as `prompt`, `size`, `n`). Synchronous passthrough of the upstream status, `Content-Type`, and body; no job is created and `Prefer` is not interpreted. |
| `POST /v1/comfyui/images/generations` | `image_generation` | `comfyui-http` job workflow | Requires a `workflow` object. Returns `202 Accepted` with a Job and `Location: /v1/jobs/<id>`. |
| `POST /v1/comfyui/videos/generations` | `video_generation` | `comfyui-http` job workflow | Requires a `workflow` object. Returns `202 Accepted` with a Job and `Location: /v1/jobs/<id>`. |
| `POST /v1/sdcpp/images/generations` | `image_generation` | `sdcpp-http` -> `/sdcpp/v1/img_gen` | `model` plus sd.cpp native image fields. The top-level `model` is stripped before forwarding; returns `202 Accepted` with a Job and `Location: /v1/jobs/<id>`. |
| `POST /v1/sdcpp/videos/generations` | `video_generation` | `sdcpp-http` -> `/sdcpp/v1/vid_gen` | `model` plus sd.cpp native video fields. The top-level `model` is stripped before forwarding; returns `202 Accepted` with a Job and `Location: /v1/jobs/<id>`. |
| `POST /v1/decisions` | `decision` | `systemone-http` -> `/v1/systemone` | System One decisions (`state` + `questions` of kind `noul`, `choice`, `score` -> `answers`). |
| `POST /v1/systemone` | `decision` | `systemone-http` -> `/v1/systemone` | Alias of `POST /v1/decisions`. |

For `POST /v1/audio/transcriptions`, send `multipart/form-data` with a non-empty `model` field (such as `example-asr`) and the audio `file` field; the upstream response body is forwarded unchanged.

Example speech synthesis request (`POST /v1/audio/speech`):

```json
{ "model": "example-tts", "input": "Hello", "voice": "alloy", "response_format": "mp3" }
```

### Speech extension fields

Only the top-level `model` field is read for routing, and it remains in the forwarded JSON body. Every other JSON field is opaque passthrough: ModelCruise does not validate, filter, rename, or type-coerce it, and nested objects and arrays are preserved. There is no portable cross-vendor schema for inline voice cloning or voice design; whether a request works depends on the upstream engine and model supporting the exact fields. Voice creation, registration, and storage are upstream responsibilities.

For example, OpenAI's Speech API accepts `voice` as a built-in voice name or a saved custom-voice object:

```json
{ "model": "example-tts", "input": "Hello", "voice": { "id": "voice_example" } }
```

ModelCruise does not provide OpenAI's `POST /v1/audio/voices` voice-creation API. In OpenAI's API, `instructions` is style/delivery control, not voice design; some upstreams reuse `instructions` with a model-specific `task_type`.

The following are upstream-specific examples, not ModelCruise standards. vLLM-Omni and SGLang-Omni Qwen3-TTS deployments use a top-level `task_type`: a `Base` checkpoint can accept reference audio for voice cloning:

```json
{
  "model": "example-tts",
  "input": "Hello",
  "task_type": "Base",
  "ref_audio": "https://example.com/reference.wav",
  "ref_text": "Reference transcript"
}
```

`ref_audio` may be an HTTPS URL or a data URL where the upstream supports it. Voice design uses `task_type` `"VoiceDesign"` with `instructions` as the voice description and requires a VoiceDesign checkpoint:

```json
{
  "model": "example-tts",
  "input": "Hello",
  "task_type": "VoiceDesign",
  "instructions": "A calm, low-pitched narrator."
}
```

Other upstreams use different, non-interchangeable field names, such as `speaker_ref_b64` and `speaker_ref_text` in llama.cpp or `input_references` in OpenRouter. With the Python OpenAI SDK, extra fields can be supplied through the `extra_body` argument and are sent as top-level JSON fields on the wire; `extra_body` itself is not an HTTP JSON field. Multipart-only upstream voice-cloning endpoints cannot be used through this JSON route; reference audio must be supplied inside the JSON payload (an HTTPS URL or base64/data URL where the upstream supports it). The default request-body limit is disabled for `POST /v1/audio/speech`, so large JSON payloads are accepted; upstream size limits still apply.

### System One decisions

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

ModelCruise separates the OpenAI-compatible image API, ComfyUI workflow jobs, and sd.cpp native jobs so each route has one upstream protocol and request shape.

### OpenAI-Compatible Image Generation

`POST /v1/images/generations` is a synchronous passthrough for `openai-http` engines. The JSON object body contains `"model"` for ModelCruise routing plus the upstream OpenAI-compatible image fields, such as `prompt` and `size`. ModelCruise forwards the body to the upstream `POST /v1/images/generations` and returns the upstream status code, `Content-Type`, and response body unchanged. No ModelCruise job is created, and `Prefer` headers are not interpreted.

Example request:

```json
{
  "model": "example-openai-image",
  "prompt": "a lovely cat",
  "size": "512x512"
}
```

Example response:

```json
{
  "created": 1730000000,
  "output_format": "png",
  "data": [
    { "b64_json": "iVBORw0KGgo..." }
  ]
}
```

The exact fields and response shape are defined by the upstream OpenAI-compatible engine. Upstream error responses are forwarded with their original status code and body. A model whose engine protocol is not `openai-http`, or does not support `image_generation`, is rejected with `409 Conflict`.

### ComfyUI Workflow Generation

`POST /v1/comfyui/images/generations` and `POST /v1/comfyui/videos/generations` submit a ComfyUI workflow to a `comfyui-http` engine and immediately return `202 Accepted`, a `Location: /v1/jobs/<id>` header, and the initial Job JSON. The request body contains `"model"` and a JSON object `"workflow"`:

```json
{
  "model": "example-comfyui",
  "workflow": {
    "1": { "class_type": "ExampleNode", "inputs": {} }
  }
}
```

A missing or non-object `workflow` returns `400 Bad Request`, as does a model that does not declare the route's task. A model whose engine protocol is not `comfyui-http` returns `409 Conflict`. Follow the job endpoints below for progress, cancellation, and artifacts.

### sd.cpp Native Generation

`POST /v1/sdcpp/images/generations` and `POST /v1/sdcpp/videos/generations` submit a native sd.cpp job to a `sdcpp-http` engine and immediately return `202 Accepted`, a `Location: /v1/jobs/<id>` header, and the initial Job JSON. The body contains the top-level ModelCruise `"model"` field plus sd.cpp native request fields. ModelCruise removes the top-level `"model"` field and forwards the remaining JSON object to `POST /sdcpp/v1/img_gen` or `POST /sdcpp/v1/vid_gen` respectively.

Example image request:

```json
{
  "model": "example-sdcpp",
  "prompt": "a lovely cat",
  "width": 512,
  "height": 512,
  "sample_params": { "sample_steps": 4 }
}
```

Because the top-level `model` field is reserved for ModelCruise routing, sd.cpp's native top-level `model` model-selection object cannot be supplied through this route; the upstream uses its current server model. A missing `model`, a non-object JSON body, or a model that does not declare the route's task returns `400 Bad Request`. A model whose engine protocol is not `sdcpp-http` returns `409 Conflict`. Follow the job endpoints below for progress, cancellation, and artifacts.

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
- `progress`: normalized advisory progress from `0.0` to `1.0` (`1.0` only when completed). Running progress starts at `0.05`, moves to `0.25` once the upstream job is submitted, and then follows adapter hints: ComfyUI queue/history state, or sd.cpp stage and sampling counts. Progress is advisory.
- `created_at`, `started_at`, `finished_at`: Unix timestamps in seconds. `started_at`, `finished_at`, and `error` are omitted when unset.
- `error`: human-readable failure message for failed jobs.
- `retention_secs`: effective retention window used for pruning this job.
- `files`: stored artifacts, each with `index`, `filename`, `content_type`, `size` in bytes, `sha256`, and the download `url`. For ComfyUI artifacts, `content_type` comes from the `/view` download response, falling back to the filename extension when the upstream type is missing or `application/octet-stream`. For sd.cpp artifacts, `content_type` comes from `result.mime_type` for videos when present and otherwise from `result.output_format`; images are stored as `image-<index>.<ext>` and videos as `video-0.<ext>`.

Job records are persisted atomically under `$MC_HOME/jobs/<id>/job.json` and artifacts under `$MC_HOME/jobs/<id>/files/<index>`. When the server restarts, any persisted `queued` or `running` job is marked `failed` with the error `job interrupted by server restart`; generation jobs are not resumed or retried automatically.

### Job Endpoints

| Method & Path | Description |
| --- | --- |
| `GET /v1/jobs` | `200` `{"jobs": [Job, ...]}` ordered by newest creation time first. |
| `GET /v1/jobs/{id}` | `200` Job JSON, or `404` when the job does not exist. |
| `GET /v1/jobs/{id}/events` | `200` `text/event-stream` with Job JSON snapshots until the job reaches a terminal status. |
| `POST /v1/jobs/{id}/cancel` | Requests cancellation and returns `200` Job JSON. Cancelling an already terminal job is idempotent and returns its current record. |
| `GET /v1/jobs/{id}/files/{index}` | Returns the raw artifact bytes; `404` for an unknown job or file index. Successful responses include `X-Content-Type-Options: nosniff` and `Content-Security-Policy: default-src 'none'; sandbox`. |

Artifact download responses normalize `Content-Type` to the bare lowercase media type. The allowlist is `image/png`, `image/jpeg`, `image/webp`, `image/gif`, `image/bmp`, `video/mp4`, `video/webm`, `video/quicktime`, `video/x-matroska`, `video/x-msvideo`, `audio/mpeg`, `audio/wav`, and `audio/ogg`; allowlisted types (with or without parameters in the stored type) are served with `Content-Disposition: inline; filename="<sanitized>"`. Every other stored type, such as `text/html` or `image/svg+xml`, is served as `application/octet-stream` with `Content-Disposition: attachment; filename="<sanitized>"`. The stored job file `content_type` metadata remains the upstream-derived value; only the download response is normalized. Every artifact download response (`200`) carries `X-Content-Type-Options: nosniff` and `Content-Security-Policy: default-src 'none'; sandbox`.

#### Job SSE Events

`GET /v1/jobs/{id}/events` sends an initial `data: <Job JSON>` frame with the current snapshot, then further frames as the job changes, and closes the stream after the terminal frame:

```text
data: {"id":"job-example","model":"example-image","task":"image_generation","status":"queued","progress":0.0,"created_at":1730000000,"retention_secs":86400,"files":[]}

data: {"id":"job-example","model":"example-image","task":"image_generation","status":"running","progress":0.6,"created_at":1730000000,"started_at":1730000001,"retention_secs":86400,"files":[]}

data: {"id":"job-example","model":"example-image","task":"image_generation","status":"completed","progress":1.0,"created_at":1730000000,"started_at":1730000001,"finished_at":1730000004,"retention_secs":86400,"files":[{"index":0,"filename":"example.png","content_type":"image/png","size":12345,"sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","url":"/v1/jobs/job-example/files/0"}]}

```

Intermediate updates may be coalesced for a slow consumer, but the stream always ends with the terminal snapshot. For a job that is already terminal, the stream contains that single snapshot and ends.

#### Cancellation

`POST /v1/jobs/{id}/cancel` marks an active job `cancelled`, records `finished_at`, signals the worker to stop polling, and attempts to cancel the upstream job. Terminal states are final: late worker progress updates are ignored, and persisted job records and SSE snapshots remain consistent with the terminal state. Upstream cancellation is best effort. For ComfyUI, the server calls `POST /queue` with `{"delete":[prompt_id]}` and `POST /interrupt` with `{"prompt_id": prompt_id}` (an error is reported only when both requests fail at the network level). For sd.cpp, the server calls `POST /sdcpp/v1/jobs/{id}/cancel` with no request body; failures do not revert the cancelled Job.

### ComfyUI Upstream Workflow

A `comfyui-http` engine is expected to expose a loopback HTTP API compatible with ComfyUI workflows:

- `POST /prompt` receives `{"prompt": <workflow>}` and returns a JSON object with a non-empty string `"prompt_id"`.
- `GET /history/{prompt_id}` returns an object keyed by the prompt id. A missing entry means the prompt is still running. `status.status_str == "error"` marks failure, using the latest `exception_message` from `status.messages` (or the entry `"error"` string) when available. `status.completed == false` also means running. Otherwise, the server scans every array item in `outputs` for objects with `filename`, `subfolder` (default `""`), and `type` (default `"output"`). A completed entry without output files fails the job.
- `GET /queue` is optional and supplies progress hints: `0.6` when the prompt id is in `queue_running`, `0.2` when it is in `queue_pending`, and `0.25` otherwise. Failures or missing `/queue` are ignored.
- `GET /view?filename=<filename>&subfolder=<subfolder>&type=<type>` downloads an output artifact.
- Cancellation uses best-effort `POST /queue` and `POST /interrupt` requests as described above.

While a job runs, it counts toward the model's `max_in_flight` concurrency limit and keeps the model from being idle-unloaded until polling and artifact downloads finish.

### sd.cpp Native Upstream Workflow

A `sdcpp-http` engine is expected to expose the sd.cpp native API under `/sdcpp/v1`:

- `POST /sdcpp/v1/img_gen` and `POST /sdcpp/v1/vid_gen` accept native generation request bodies without ModelCruise's routing `model` field. A successful submission returns `202 Accepted` with a JSON object containing a non-empty string `id` (typically alongside `kind`, `status`, `created`, and `poll_url`).
- `GET /sdcpp/v1/jobs/{id}` returns the current job status. ModelCruise treats `queued` and `generating` as running, `completed` as success, `failed` as failure using `error.message` (falling back to `error.code` or the string form), and `cancelled` as cancellation. Unknown statuses fail the job.
- Running jobs may include a `progress` object with fields such as `stage`, `completed`, and `total`. ModelCruise maps hints to advisory progress values: `queued`/`waiting` -> `0.02`; `preparing`/`conditioning`/`vae_encode` -> `0.05`; `sampling` -> `0.1 + 0.7 * completed / total`, or `0.25` without counts; `vae_decode`/`audio_decode`/`upscaling`/`adetailer` -> `0.9`; `encoding` -> `0.95`.
- Completed image results contain `result.output_format` and `result.images[]` entries with `b64_json`; artifacts are stored as `image-<index>.<ext>`. Completed video results contain `result.output_format`, optional `result.mime_type`, and `result.b64_json`; the artifact is stored as `video-0.<ext>`. Missing or invalid base64 data, or a completed job without result artifacts, fails the job.
- Cancellation calls `POST /sdcpp/v1/jobs/{id}/cancel` with no request body.

While an sd.cpp job runs, it counts toward the model's `max_in_flight` concurrency limit and keeps the model from being idle-unloaded until polling and artifact decoding finish.

sd.cpp also exposes OpenAI-compatible `/v1/...` and Stable Diffusion WebUI `/sdapi/v1/...` APIs alongside the native `/sdcpp/v1/...` API. An `openai-http` engine can target sd.cpp's OpenAI-compatible `/v1/images/generations` for the synchronous route; the `sdcpp-http` protocol uses the native asynchronous API so ModelCruise can provide persistent jobs, progress, cancellation, and video artifacts.

### Job Retention and Pruning

The effective retention window is the engine's optional `[lifecycle] job_retention_secs` setting, defaulting to `86400` seconds (one day). Each job records that value at submission. Terminal jobs (`completed`, `failed`, `cancelled`) older than their retention window—measured from `finished_at`, or `created_at` when `finished_at` is absent—are deleted together with their artifact directory. Queued and running jobs are never pruned. Expired terminal jobs are also cleaned lazily when job endpoints are used.

`POST /api/v1/prune` accepts an optional JSON body; an empty body or `{}` uses each job's own `retention_secs`, while `{"older_than_secs": N}` overrides the threshold with a positive number of seconds (`0` returns `400 Bad Request`). It returns `{"removed": ["<job-id>", ...]}`.
