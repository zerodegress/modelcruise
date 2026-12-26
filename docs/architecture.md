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
| `modelcruise-runtime` | Supervised engine and driver process groups (`nix`), readiness probing, `max_in_flight` concurrency limiting, `idle_timeout_secs` unloading, and loopback HTTP inference proxying for JSON and raw multipart payloads. |
| `modelcruise-app` | Application `Service` coordinating catalog merging, package management, model pull/create/delete, task/protocol validation, and runtime lifecycle calls. |
| `modelcruise-api` | `axum` HTTP server mapping `/healthz`, `/api/v1/*`, and `/v1/*` routes to `modelcruise-app::Service`, including NDJSON and SSE streaming. |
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
├── jobs/                                     # Reserved directory for async jobs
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
  - `openai-http`: `chat` -> `/v1/chat/completions`, `embedding` -> `/v1/embeddings`, `rerank` -> `/v1/rerank`, `tts` -> `/v1/audio/speech` (JSON payloads), `asr` -> `/v1/audio/transcriptions` (`multipart/form-data`; the API extracts the `model` field for routing while forwarding the original body and `Content-Type` unchanged)
  - `systemone-http`: `decision` -> `/v1/systemone`
- **Concurrency (`max_in_flight`)**: When set on `[lifecycle]`, a per-model semaphore limits total concurrent inference requests across all tasks (`chat`, `embedding`, `rerank`, `tts`, `asr`, `decision`), returning `429 Too Many Requests` when full.
- **Idle unloading (`idle_timeout_secs`)**: Disabled by default. When set to a positive integer on `[lifecycle]`, a background reaper polls every 500ms and unloads models with zero active requests whose elapsed idle time exceeds the threshold. Because `InferenceGuard` stays alive for the full duration of streaming (SSE) responses, active streams are never interrupted; the next request after an idle unload automatically reloads the model.
