# Architecture

ModelCruise is a multi-engine local/intranet model runtime written in Rust (`axum`, `tokio`, `clap`). It uses the filesystem as its source of truth—no database is required—and separates registry metadata, model weight blobs, and installed engine/driver packages.

## Workspace Crates

The workspace is organized as a strict bottom-up dependency DAG:

```text
modelcruise-core   modelcruise-store
        │                  │
        ├─────────┬────────┘
        ▼         ▼
modelcruise-sources   modelcruise-engines
        │                    │
        │                    ▼
        │            modelcruise-runtime
        │                    │
        └──────────┬─────────┘
                   ▼
            modelcruise-app
                   │
                   ▼
            modelcruise-api
                   │
                   ▼
            modelcruise-cli
```

| Crate | Responsibility |
| --- | --- |
| `modelcruise-core` | Pure domain schemas (`model`, `engine`, `package`, `registry`, `sources_config`, `lock`), strict TOML validation (`parse_toml`, `Validate`), version schemes (`semver`, `llama-build`), and engine/driver package resolution. No I/O. |
| `modelcruise-store` | `$MC_HOME` directory initialization (`Store`), atomic file writes (`write_atomic`), and SHA-256 content-addressed blob storage (`BlobStore`). |
| `modelcruise-sources` | Offline registry loading and linting, Git source cloning/updating, model weight resolution/downloading (`hf://`, `ms://`, `https://`, `file:///`), and package archive installation (`zip`, `tar`, `tar.gz`, `tar.zst`). |
| `modelcruise-engines` | Command/argument assembly, `{...}` placeholder rendering, typed parameter validation, and strict MiniJinja config template rendering. |
| `modelcruise-runtime` | Supervised engine and driver process groups (`nix`), readiness probing, `max_in_flight` concurrency limiting, `idle_timeout_secs` unloading, loopback HTTP inference proxying for JSON and raw multipart payloads, OpenAI-compatible image passthrough, and ComfyUI workflow and sd.cpp native job submission, polling, artifact handling, and cancellation. |
| `modelcruise-app` | Application `Service` coordinating catalog merging, package management, model pull/create/delete, task/protocol validation, runtime lifecycle calls, protocol-aware generation jobs and unified background workers, and artifact retention cleanup. |
| `modelcruise-api` | `axum` HTTP server mapping `/healthz`, `/api/v1/*`, and `/v1/*` routes to `modelcruise-app::Service`, including NDJSON and SSE streaming and artifact downloads. |
| `modelcruise-cli` | `mc` CLI binary (`clap`). Runs `mc serve` and offline `mc source lint` directly; all other commands talk to `mc serve` over HTTP (`MC_SERVER`). |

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
│   ├── install.json                          # Package install metadata & digest
│   ├── template                              # Optional copied config template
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

When resolving models, engines, and packages, `modelcruise-app` merges registries in order:

1. Local registry directory, if provided via `--registry`, `MC_REGISTRY`, or an auto-detected `./registry.toml` in the server working directory.
2. Cached Git sources in the order listed in `$MC_HOME/sources.toml`.

First match wins for duplicate model names, engine names, and `(package_name, package_version)` pairs.

## Lifecycle Flows

### Pull and Lock

1. Load the model definition from the merged catalog (`definition = "catalog"`) or from `$MC_HOME/models/<name>/model.toml` (`definition = "stored"`, used by `mc create -f`).
2. Validate that every model task is declared by the engine and supported by its protocol.
3. Resolve the best matching engine package (and driver package, if required by the engine).
4. In non-dry-run mode, require the resolved engine package (and driver package) to already be installed—pull never installs packages implicitly.
5. Resolve and fetch model files into `blobs/sha256/`, reusing existing verified blobs, streaming progress events over NDJSON.
6. Atomically write `model.toml` (in catalog mode) and `model.lock.json`.

### Load and Process Supervision

1. Verify `model.toml`, `model.lock.json`, task/protocol compatibility, referenced blobs, and installed engine/driver package digests.
2. Allocate loopback (`127.0.0.1`) port(s). When a driver is present, the engine and driver receive distinct ports; inference traffic goes to the driver port, which wraps the engine port.
3. Render optional MiniJinja config templates into `$MC_HOME/run/<model>/engine/<target>` and `$MC_HOME/run/<model>/driver/<target>`.
4. Spawn the engine in its own process group, wait for readiness (`lifecycle.ready_path` if configured, or TCP connect on the port; default timeout `60s`).
5. If a driver is required, spawn the driver in its own process group and wait for readiness while monitoring that the engine stays alive.
6. On unload, crash detection, startup failure, or server shutdown (`SIGINT`/`SIGTERM`), send `SIGTERM` to the process group and escalate to `SIGKILL` after `shutdown_grace_secs` (default `10s`). Both driver and engine groups are always cleaned up together.

### Inference, Concurrency, and Idle Unloading

- **Task gating**: Every `/v1/*` inference request checks that the model declares the requested task (`400 Bad Request` otherwise), auto-loads the model if it is not currently running, and forwards the payload to the upstream loopback endpoint:
  - `openai-http`: `chat` -> `/v1/chat/completions`, `embedding` -> `/v1/embeddings`, `rerank` -> `/v1/rerank`, `tts` -> `/v1/audio/speech` (JSON payloads; extension fields are forwarded unchanged, and speech has no default request-body limit), `asr` -> `/v1/audio/transcriptions` (`multipart/form-data`; the API extracts the `model` field for routing while forwarding the original body and `Content-Type` unchanged), `image_generation` -> `/v1/images/generations` (synchronous OpenAI-compatible passthrough; no workflow job)
  - `systemone-http`: `decision` -> `/v1/systemone`
  - `comfyui-http`: `image_generation` and `video_generation` -> ComfyUI job workflow (`POST /prompt`, `GET /history/{prompt_id}`, optional `GET /queue` progress hints, and `GET /view` artifact downloads); exposed at `POST /v1/comfyui/images/generations` and `POST /v1/comfyui/videos/generations`, both returning `202` with a job
  - `sdcpp-http`: `image_generation` and `video_generation` -> sd.cpp native async job API (`POST /sdcpp/v1/img_gen` or `POST /sdcpp/v1/vid_gen`, `GET /sdcpp/v1/jobs/{id}`, and `POST /sdcpp/v1/jobs/{id}/cancel`), with base64 artifacts decoded and stored; exposed at `POST /v1/sdcpp/images/generations` and `POST /v1/sdcpp/videos/generations`, both returning `202` with a job
- **Concurrency (`max_in_flight`)**: When set on `[lifecycle]`, a per-model semaphore limits total concurrent inference requests across all tasks (`chat`, `embedding`, `rerank`, `tts`, `asr`, `image_generation`, `video_generation`, `decision`), returning `429 Too Many Requests` when full. OpenAI image responses and ComfyUI/sd.cpp jobs hold the same `InferenceGuard` (semaphore permit plus activity guard) for their entire lifetime.
- **Idle unloading (`idle_timeout_secs`)**: Disabled by default. When set to a positive integer on `[lifecycle]`, a background reaper polls every 500ms and unloads models with zero active requests whose elapsed idle time exceeds the threshold. Because `InferenceGuard` stays alive for the full duration of streaming (SSE) responses, OpenAI image passthrough responses, and active generation jobs, active work is never interrupted; the next request after an idle unload automatically reloads the model.

### Generation Jobs, Recovery, and Retention

1. A generation submission validates the model, task declaration, engine protocol, and route-specific body: `comfyui-http` submissions require a `workflow` object, while `sdcpp-http` submissions require a JSON object from which the top-level routing `model` field is stripped. The worker persists a `queued` job record under `$MC_HOME/jobs/<id>/job.json` and starts a background worker.
2. The worker auto-loads the model, marks the job `running`, submits the protocol-specific upstream job, and polls for completion. Progress moves from `0.0` (`queued`) to `0.05`, then `0.25` after upstream submission, using ComfyUI queue hints or sd.cpp progress hints when available, and `1.0` on completion. ComfyUI artifacts are downloaded from `/view`, while sd.cpp image and video payloads are decoded from base64 results; stored artifacts live under `$MC_HOME/jobs/<id>/files/<index>` with SHA-256, size, and content type metadata.
3. Job snapshots are broadcast to SSE subscribers (`GET /v1/jobs/{id}/events`), which receive an initial snapshot, coalesced updates, and a final terminal snapshot before the stream closes.
4. Cancellation marks the job `cancelled`, records `finished_at`, signals the worker, and attempts best-effort upstream cancellation (`POST /queue` and `POST /interrupt` for ComfyUI, or `POST /sdcpp/v1/jobs/{id}/cancel` for sd.cpp). A late worker completion never overwrites a terminal job.
5. On server restart, persisted `queued` or `running` jobs are marked `failed` with `job interrupted by server restart`; they are not resumed automatically.
6. Terminal jobs (`completed`, `failed`, `cancelled`) are pruned with their artifact directory once older than `[lifecycle] job_retention_secs` (default `86400` seconds) from `finished_at` (or `created_at` if absent). Pruning runs lazily on job access and through `POST /api/v1/prune` / `mc prune`, optionally with an explicit `older_than_secs`. Non-terminal jobs are never pruned.
