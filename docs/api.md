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

#### Pull NDJSON Events

Errors before downloading begins (validation, missing engine/driver, source resolution failure) return a standard JSON `4xx`/`5xx` response. Once streaming starts (`application/x-ndjson`), each line is one JSON object with an `event` field:

- `{"event": "file_start", "path": "...", "size": 123, "sha256": "..."}`
- `{"event": "progress", "path": "...", "downloaded": 64, "total": 123}`
- `{"event": "file_done", "path": "...", "sha256": "...", "size": 123, "reused": false}`
- `{"event": "complete", "model": "...", "engine": "...", "engine_version": "...", "variant": "...", "package": "...", "package_version": "...", "driver"?: {"name", "version"}}`
- `{"event": "error", "message": "..."}`

## Inference API (`/v1`)

All inference routes except `POST /v1/audio/transcriptions` require a JSON object body containing a non-empty string `"model"` field. `POST /v1/audio/transcriptions` requires a `multipart/form-data` body with a non-empty `model` form field and forwards the original multipart payload and `Content-Type` unchanged. If the model is installed but not currently loaded, the server loads it automatically before forwarding. Upstream HTTP status codes and `Content-Type` headers (including `text/event-stream` for SSE and audio response types) are forwarded directly to the caller.

| Method & Path | Required Model Task | Upstream Protocol & Path | Notes |
| --- | --- | --- | --- |
| `POST /v1/chat/completions` | `chat` | `openai-http` -> `/v1/chat/completions` | Supports SSE streaming when `"stream": true`. |
| `POST /v1/embeddings` | `embedding` | `openai-http` -> `/v1/embeddings` | OpenAI-compatible embeddings payload. |
| `POST /v1/rerank` | `rerank` | `openai-http` -> `/v1/rerank` | Document reranking payload. |
| `POST /v1/audio/speech` | `tts` | `openai-http` -> `/v1/audio/speech` | JSON speech synthesis payload; upstream audio response bytes and `Content-Type` are forwarded. |
| `POST /v1/audio/transcriptions` | `asr` | `openai-http` -> `/v1/audio/transcriptions` | `multipart/form-data` with a non-empty `model` field and audio payload (for example `file`); original payload and `Content-Type` are forwarded. |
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
