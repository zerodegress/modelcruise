# Architecture

[README](../README.md) · **Architecture** · [Configuration & Registry](configuration.md) · [HTTP API](api.md)

ModelCruise is a multi-engine local/intranet model runtime written in Rust (`axum`, `tokio`, `clap`). It uses the filesystem as its single source of truth—no database is required—and separates registry definitions, content-addressed model weight blobs, and installed engine/driver packages.

## Contents

- [Workspace Crates](#workspace-crates)
- [Data Directory Layout (`$MC_HOME`)](#data-directory-layout-mc_home)
- [Catalog Precedence](#catalog-precedence)
- [Lifecycle Flows](#lifecycle-flows)
- [Security and Isolation Invariants](#security-and-isolation-invariants)

## Workspace Crates

The workspace is organized as a strict bottom-up dependency DAG:

```text
modelcruise-core       modelcruise-store
  │          │                 │
  │          └────────┬────────┘
  ▼                   ▼
modelcruise-engines  modelcruise-sources
  │                   │
  ▼                   │
modelcruise-runtime   │
  │                   │
  └─────────┬─────────┘
            ▼
     modelcruise-app  (also depends on modelcruise-core, modelcruise-store)
            │
            ▼
     modelcruise-api
            │
            ▼
     modelcruise-cli  (also depends on modelcruise-app, modelcruise-sources)
```

| Crate | Direct Workspace Dependencies | Responsibility |
| --- | --- | --- |
| `modelcruise-core` | — | Pure domain schemas (`model`, `engine`, `package`, `registry`, `sources_config`, `lock`), strict TOML validation (`parse_toml`, `Validate`), version schemes (`semver`, `llama-build`), and engine/driver package resolution. No filesystem, network, or async I/O. |
| `modelcruise-store` | — | `$MC_HOME` directory initialization (`Store`), atomic file writes (`write_atomic`), and SHA-256 content-addressed blob storage (`BlobStore`). |
| `modelcruise-sources` | `core`, `store` | Offline registry loading and linting, Git source cloning/updating, model weight resolution/downloading (`hf://`, `ms://`, `https://`, `file:///`), and package archive extraction/installation (`zip`, `tar`, `tar.gz`, `tar.zst`). |
| `modelcruise-engines` | `core` | Command/argument/environment assembly, `{...}` placeholder substitution, typed parameter validation, and strict MiniJinja config template rendering. |
| `modelcruise-runtime` | `core`, `engines` | Supervised engine and driver process groups (`nix`), readiness probing, `max_in_flight` concurrency limiting, `idle_timeout_secs` unloading, loopback HTTP inference proxying (JSON and raw multipart), OpenAI-compatible image passthrough, and ComfyUI / sd.cpp job adapters. |
| `modelcruise-app` | `core`, `store`, `sources`, `runtime` | Application `Service` coordinating catalog merging, package management, model pull/create/delete, task/protocol validation, runtime lifecycle calls, protocol-aware generation jobs and background workers, and artifact retention cleanup. |
| `modelcruise-api` | `app` | Thin `axum` HTTP server mapping `/healthz`, `/api/v1/*`, and `/v1/*` routes to `modelcruise-app::Service`, handling NDJSON/SSE streaming, artifact downloads, and `AppError`-to-HTTP status translation. |
| `modelcruise-cli` | `api`, `app`, `sources` | `mc` CLI binary (`clap`). Runs `mc serve` and offline `mc source lint` directly; all other subcommands talk to `mc serve` over HTTP via `MC_SERVER`. |

## Data Directory Layout (`$MC_HOME`)

When `MC_HOME` is unset or empty, ModelCruise defaults to the platform user data directory (via `directories::ProjectDirs`) with a `modelcruise` subdirectory.

```text
$MC_HOME/
├── sources.toml                              # Configured Git registry sources
├── sources/<source-id>/                      # Cached Git registry clones
├── models/<model-name>/
│   ├── model.toml                            # Stored model manifest
│   └── model.lock.json                       # Resolved engine, driver, and blob lock
├── packages/<kind>/<name>/<version>/         # Installed engine or driver packages
│   ├── install.json                          # Package install metadata & archive SHA-256
│   ├── template                              # Optional copied driver config template
│   └── files/                                # Extracted package payload
├── blobs/sha256/<64-hex-digest>              # Content-addressed model weight files
├── definitions/                              # Reserved directory for definition snapshots
├── jobs/
│   └── <job-id>/
│       ├── job.json                          # Persisted async job record
│       └── files/<index>                     # Stored job artifact bytes
├── logs/
│   ├── <model-name>.log                      # Engine stdout/stderr log
│   └── <model-name>.driver.log               # Driver stdout/stderr log (when used)
└── run/
    └── <model-name>/
        ├── engine/<target>                   # Rendered engine config template
        └── driver/<target>                   # Rendered driver config template
```

## Catalog Precedence

When resolving models, engines, and packages, `modelcruise-app` merges registries in strict priority order:

1. Local registry directory, if provided via `--registry`, `MC_REGISTRY`, or an auto-detected `./registry.toml` in the server working directory.
2. Cached Git sources in the order listed in `$MC_HOME/sources.toml`.

First match wins for duplicate model names, engine names, and `(package_name, package_version)` pairs.

## Lifecycle Flows

### Pull and Lock

1. Load the model definition from the merged catalog (`definition = "catalog"`) or from `$MC_HOME/models/<name>/model.toml` (`definition = "stored"`, used by `mc create -f`).
2. Validate that every model task is declared by the engine and supported by its protocol (`409 Conflict` on mismatch).
3. Resolve the best matching engine package (and driver package, if required by the engine).
4. In non-dry-run mode, verify that the resolved engine package (and driver package, if required) is already installed with a digest matching the manifest's declared `sha256` (`409 Conflict` on mismatch)—pull never installs packages implicitly.
5. Resolve and fetch model files into `blobs/sha256/`, verifying existing blobs by SHA-256 before reuse (mismatching or non-regular blob targets fail the pull) and streaming progress events over NDJSON.
6. Atomically write `model.toml` (in catalog mode) and `model.lock.json`.

### Load, Process Supervision, and Shutdown

1. Verify `model.toml`, `model.lock.json`, task/protocol compatibility, referenced blobs, and installed engine/driver package digests.
2. Allocate loopback (`127.0.0.1`) port(s). When a driver is present, the engine and driver receive distinct ports; inference traffic targets the driver port, which wraps the engine port.
3. Render optional MiniJinja config templates into `$MC_HOME/run/<model>/engine/<target>` and `$MC_HOME/run/<model>/driver/<target>`.
4. Spawn the engine in its own process group with rendered `[exec.env]` overlaid onto the server environment and stdout/stderr redirected to `$MC_HOME/logs/<model>.log`, then wait for readiness (`lifecycle.ready_path` HTTP 2xx if configured, or TCP connect on the port; default timeout `60s`). `ready_path` must start with a single `/` without backslashes or control characters; the runtime probe URL must target `127.0.0.1:<port>` with no credentials, redirects are not followed, and a `3xx` response is not ready.
5. If a driver is required, spawn the driver in its own process group with rendered driver `[env]` overlaid onto the server environment (`$MC_HOME/logs/<model>.driver.log`) and wait for readiness while monitoring that the engine remains alive.
6. On unload, crash detection, or server shutdown, send `SIGTERM` to the process group via `killpg` and wait until both the group leader is reaped and the process group is empty, up to `shutdown_grace_secs` (default `10s`). When the grace period expires (or the leader remains unreaped), any remaining group members receive `SIGKILL` and the leader is killed and reaped if still running. Startup-failure cleanup (engine readiness failure, driver spawn failure, or driver readiness failure) instead sends `SIGKILL` to the process group immediately and reaps the leader, without waiting for `shutdown_grace_secs`. Driver and engine process groups are always cleaned up together so no orphan processes remain.
7. On `SIGINT` or `SIGTERM` to `mc serve`, `Service::shutdown` cancels active generation jobs, terminates all loaded engine and driver process groups, and aborts background job workers.

### Inference, Concurrency, and Idle Unloading

- **Task gating & auto-load**: Every `/v1/*` inference request verifies that the target model declares the requested task (`400 Bad Request` otherwise), auto-loads the model if it is not currently running (never downloading weights or packages), and routes the request over loopback (`127.0.0.1`) with proxy bypass (`reqwest::Client::builder().no_proxy()`). The runtime HTTP client also disables redirects entirely (`redirect(Policy::none())`); `3xx` responses from an engine or driver are never followed and are treated as upstream failures (or not-ready probe results).

| Protocol | Task | Public Route | Upstream Target |
| --- | --- | --- | --- |
| `openai-http` | `chat` | `POST /v1/chat/completions` | `/v1/chat/completions` (SSE when `"stream": true`) |
| `openai-http` | `embedding` | `POST /v1/embeddings` | `/v1/embeddings` |
| `openai-http` | `rerank` | `POST /v1/rerank` | `/v1/rerank` |
| `openai-http` | `tts` | `POST /v1/audio/speech` | `/v1/audio/speech` (JSON passthrough; no default body limit) |
| `openai-http` | `asr` | `POST /v1/audio/transcriptions` | `/v1/audio/transcriptions` (raw multipart passthrough; no default body limit) |
| `openai-http` | `image_generation` | `POST /v1/images/generations` | `/v1/images/generations` (synchronous passthrough) |
| `systemone-http` | `decision` | `POST /v1/decisions` / `/v1/systemone` | `/v1/systemone` |
| `comfyui-http` | `image_generation` | `POST /v1/comfyui/images/generations` | ComfyUI job API (`/prompt`, `/history/{id}`, `/queue`, `/view`, `/interrupt`) |
| `comfyui-http` | `video_generation` | `POST /v1/comfyui/videos/generations` | ComfyUI job API (`/prompt`, `/history/{id}`, `/queue`, `/view`, `/interrupt`) |
| `sdcpp-http` | `image_generation` | `POST /v1/sdcpp/images/generations` | sd.cpp job API (`/sdcpp/v1/img_gen`, `/sdcpp/v1/jobs/{id}`, `.../cancel`) |
| `sdcpp-http` | `video_generation` | `POST /v1/sdcpp/videos/generations` | sd.cpp job API (`/sdcpp/v1/vid_gen`, `/sdcpp/v1/jobs/{id}`, `.../cancel`) |

- **Concurrency (`max_in_flight`)**: When set on `[lifecycle]`, a per-model semaphore limits total concurrent inference requests across all tasks (`chat`, `embedding`, `rerank`, `tts`, `asr`, `image_generation`, `video_generation`, `decision`), returning `429 Too Many Requests` when full. Streaming responses, OpenAI image passthrough responses, and ComfyUI/sd.cpp jobs hold the same `InferenceGuard` (semaphore permit plus activity guard) for their entire lifetime.
- **Idle unloading (`idle_timeout_secs`)**: Disabled by default. When set to a positive integer on `[lifecycle]`, a background reaper polls every `500ms` and unloads models with zero active requests whose elapsed idle time exceeds the threshold. Because `InferenceGuard` stays alive for the full duration of SSE streams, synchronous responses, and active generation jobs, active work is never interrupted; the next request automatically reloads the model.

### Generation Jobs, Recovery, and Retention

1. A generation submission validates the model, task declaration, engine protocol, and route-specific body (`comfyui-http` requires a `workflow` object; `sdcpp-http` accepts a JSON object and strips the top-level routing `model` field). The service persists a `queued` job record atomically under `$MC_HOME/jobs/<id>/job.json` and spawns a background worker.
2. The worker auto-loads the model, transitions the job to `running`, submits the protocol-specific upstream job, and polls for completion. Advisory progress moves from `0.0` (`queued`) to `0.05`, then `0.25` after upstream submission, incorporates ComfyUI queue hints or sd.cpp stage/sampling hints when available, and reaches `1.0` on completion. ComfyUI artifacts are downloaded from `/view`, while sd.cpp image and video payloads are decoded from base64 results; artifacts are stored under `$MC_HOME/jobs/<id>/files/<index>` with SHA-256, byte size, and content type metadata.
3. Job state transitions are serialized under the job lock: progress updates, cancellation persistence, and SSE broadcasts happen while holding the lock, and terminal states cannot be overwritten by late worker progress. Job snapshots are broadcast to SSE subscribers (`GET /v1/jobs/{id}/events`), which receive an initial snapshot, coalesced updates, and a final terminal snapshot before the stream closes.
4. Cancellation marks the job `cancelled`, records `finished_at`, signals the worker, and attempts best-effort upstream cancellation (`POST /queue` and `POST /interrupt` for ComfyUI, or `POST /sdcpp/v1/jobs/{id}/cancel` for sd.cpp). Cancellation persists and broadcasts the terminal snapshot before releasing the job lock, so late worker completion or progress never overwrites it.
5. On server restart, persisted `queued` or `running` jobs are marked `failed` with `job interrupted by server restart`; jobs are not resumed automatically.
6. Terminal jobs (`completed`, `failed`, `cancelled`) are pruned with their artifact directory once older than `[lifecycle] job_retention_secs` (default `86400` seconds) measured from `finished_at` (or `created_at` when absent). Pruning runs lazily on job endpoints and explicitly via `POST /api/v1/prune` or `mc prune`. Non-terminal jobs are never pruned.

## Security and Isolation Invariants

- **Loopback-only server binding**: `mc serve` rejects non-loopback `--host` addresses until authentication is implemented.
- **Local request guard**: Every route rejects a request whose `Host` header is missing, duplicated, or not `localhost`/a loopback IP address (with an optional numeric port), an `Origin` header that is not an `http://` loopback origin (without credentials, path, query, or fragment), or `Sec-Fetch-Site: cross-site`, returning `403` with `{"error":"forbidden host"}` or `{"error":"forbidden origin"}`. Non-browser clients without `Origin` remain supported. This is not authentication, and non-loopback binding stays refused. Unexpected internal errors return a generic `500 {"error":"internal server error"}` while details are logged.
- **Job artifact download safety**: Artifact responses restrict `Content-Type` to an allowlist of common image, video, and audio types (`image/png`, `image/jpeg`, `image/webp`, `image/gif`, `image/bmp`, `video/mp4`, `video/webm`, `video/quicktime`, `video/x-matroska`, `video/x-msvideo`, `audio/mpeg`, `audio/wav`, `audio/ogg`); allowlisted types are served inline, and all others (for example `text/html` or `image/svg+xml`) are served as `application/octet-stream` with `Content-Disposition: attachment`. Every successful artifact download sets `X-Content-Type-Options: nosniff` and `Content-Security-Policy: default-src 'none'; sandbox`; stored job `content_type` metadata remains upstream-derived.
- **Blob integrity**: Reused blobs are SHA-256 verified, symlinks and other non-regular blob files are rejected, pre-existing publish targets are verified and mismatches fail, and model load verifies the primary weight blob before passing it to the engine (`409 Conflict` when missing or mismatched).
- **Download, archive, and package-source hardening**: Model and package HTTP clients follow at most five redirects and only `https://` targets; rejected redirects fail (HTTP `502` for model pulls and package downloads). Release URLs are built segment-wise from validated `github-release`/`forgejo-release` fields (`repo` as `owner/name`, non-empty `tag`/`asset` path segments without `.`/`..`, `?`, `#`, backslashes, or control characters); `forgejo-release` `server` must be an absolute `https://` URL without credentials, query, or fragment. Package downloads are capped at 4 GiB, and archive extraction allows at most 10,000 entries, 2 GiB per entry, and 4 GiB total uncompressed bytes. Installed package fast paths reuse an install only when its digest matches the declared manifest `sha256`; non-dry-run pull preflight returns `409 Conflict` on a digest mismatch. Git commands set `GIT_TERMINAL_PROMPT=0` and `GIT_ALLOW_PROTOCOL=file:git:http:https:ssh`, blocking `ext::` and other remote helpers.
- **Runtime network and process safety**: Runtime HTTP clients use `no_proxy()` and disable redirects (`Policy::none()`), so `3xx` responses from engine or driver processes are never followed. `ready_path` validation and loopback probe URL checks are enforced. Unload, crash detection, and server shutdown terminate process groups gracefully: `SIGTERM`, wait for leader reaping and an empty group up to `shutdown_grace_secs`, then `SIGKILL` any remaining members. Startup-failure cleanup sends `SIGKILL` to the process group immediately and reaps the leader. No child processes are orphaned.
- **Terminal-safe CLI output**: Human-readable CLI output and streamed chat content replace terminal control characters with `?` to prevent terminal escape injection; streamed chat preserves newlines and tabs, and `--json` output remains escaped JSON.
- **Serialized job state**: Job updates, cancellation persistence, and SSE broadcasts are serialized under the job lock so terminal state cannot be overwritten and persisted records, memory, and streamed snapshots stay consistent.
- **No implicit network downloads**: `load` and inference requests never install packages or download model weights.
- **Path traversal and symlink containment**: User-supplied identifiers are validated (`^[a-z0-9][a-z0-9._-]*$`, 1–100 chars) before being used in filesystem paths; archive extraction validates member paths, symlinks, and hard links against escaping the extraction root; template files, local package artifacts, and package entrypoints are canonicalized and verified to stay within their expected root directories.
- **Strict command & template rendering**: MiniJinja templates run with `UndefinedBehavior::Strict`, `AutoEscape::None`, and no template loader; command strings reject unknown `{...}` placeholders.
- **No `unsafe` code**: Every workspace crate inherits `[workspace.lints.rust] unsafe_code = "forbid"`.
