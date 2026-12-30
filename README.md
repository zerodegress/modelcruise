# ModelCruise

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable (Edition 2024)](https://img.shields.io/badge/Rust-stable%20%28Edition%202024%29-orange.svg)](rust-toolchain.toml)

English | [中文](README_ZH.md)

ModelCruise is a multi-engine local/intranet model runtime written in Rust (`axum`, `tokio`, `clap`). Models, engines, and installable engine/driver packages are defined in strict TOML manifests and distributed through Git registries, with the filesystem as the single source of truth—no database required.

**Documentation:** [Architecture](docs/architecture.md) · [Configuration & Registry](docs/configuration.md) · [HTTP API](docs/api.md) · [Changelog](CHANGELOG.md) · [Agent Rules](AGENTS.md)

## Key Capabilities

- **Git registries & offline linting**: Manage Git registry sources (`mc source add/list/update/remove`), load a local registry (`--registry`, `MC_REGISTRY`, or `./registry.toml`), and validate registries offline with `mc source lint`.
- **Unified model sources & content-addressed blobs**: Pull weights from `hf://`, `ms://`, `https://`, and `file:///` URIs with glob filtering, SHA-256 verification, deduplicated blob storage, and reproducible `model.lock.json` locks.
- **Explicit engine & external driver packages**: Install, inspect, and remove engine and driver packages (`mc engine`, `mc driver`, `mc package`). Packages and weights are never downloaded implicitly during `load` or inference, and package removal is refused while referenced by a stored `model.lock.json`.
- **Hardened local API & downloads**: `mc serve` stays loopback-only and rejects cross-origin and DNS-rebinding requests; job artifact downloads use safe content types and headers; model blobs and package archives are verified with capped redirects, download sizes, and archive limits; human-readable CLI and streamed chat output are terminal-safe. API authentication is not implemented yet.
- **Process group supervision, startup env, & config templates**: Supervise engine and driver processes together with automatic cleanup on unload, crash, or shutdown; configure startup environment variables (`[exec.env]` for engines, `[env]` for drivers) with placeholder substitution; render strict MiniJinja config templates at runtime and pass them via `{config}`.
- **Idle unloading & concurrency limits**:
  - Optional `[lifecycle] idle_timeout_secs` (positive integer; disabled by default) automatically unloads idle models without interrupting in-flight requests, SSE streams, or active generation jobs, and reloads on the next inference request.
  - Optional `[lifecycle] max_in_flight` limits total concurrent inference requests per model across all tasks, returning HTTP `429 Too Many Requests` when reached.
- **Strict task & protocol gating**: Models must declare the requested task (HTTP `400` otherwise), and model tasks must match the engine's declared tasks and protocol at pull and load (HTTP `409` otherwise).
- **Unified inference, async generation jobs, & management APIs**:
  - Synchronous OpenAI-compatible inference over `openai-http`, including SSE streaming for chat, opaque extension-field passthrough without a default body limit for speech synthesis, raw multipart passthrough for audio transcriptions, and synchronous image generation.
  - Persistent async generation jobs for ComfyUI workflows (`comfyui-http`) and sd.cpp native generation (`sdcpp-http`), with SSE progress at `GET /v1/jobs/{id}/events`, cancellation, artifact downloads, restart recovery, and retention pruning.
  - System One decisions over `systemone-http` (`noul`, `choice`, `score`).
  - Full management API under `/api/v1`.

### Supported Protocols & Tasks

| Protocol | Supported Tasks | HTTP Endpoints | Execution Mode |
| --- | --- | --- | --- |
| `openai-http` | `chat`, `embedding`, `rerank`, `tts`, `asr`, `image_generation` | `POST /v1/chat/completions`, `/v1/embeddings`, `/v1/rerank`, `/v1/audio/speech`, `/v1/audio/transcriptions`, `/v1/images/generations` | Synchronous / SSE (`chat`) |
| `comfyui-http` | `image_generation`, `video_generation` | `POST /v1/comfyui/images/generations`, `/v1/comfyui/videos/generations` | Async job (`202 Accepted`) |
| `sdcpp-http` | `image_generation`, `video_generation` | `POST /v1/sdcpp/images/generations`, `/v1/sdcpp/videos/generations` | Async job (`202 Accepted`) |
| `systemone-http` | `decision` | `POST /v1/decisions` (alias `POST /v1/systemone`) | Synchronous |
| `cli` | — | — | Schema-only (not runnable) |

> Speech JSON requests (`POST /v1/audio/speech`) have no default request-body limit and forward upstream-specific extension fields unchanged; voice cloning and voice design depend on upstream engine and model support.

## Roadmap

ModelCruise is under active development. Upcoming milestones and current limitations:

- [ ] **Authentication & non-loopback serving**: Add API authentication so `mc serve` can safely bind beyond loopback (`127.0.0.1` / `::1`, currently enforced).
- [ ] **Broader protocol & engine support**: Implement runnable execution for the currently schema-only `cli` protocol and expand support for additional engine protocols.
- [ ] **Multi-task CLI execution**: Extend `mc run` beyond `chat` to additional tasks (non-chat tasks are currently HTTP-only).

## Quick Start

Supported on Unix-like systems. Building from source requires Rust stable (edition 2024, see [rust-toolchain.toml](rust-toolchain.toml)).

### Installation

Install the `mc` CLI and daemon via [cargo-binstall](https://github.com/cargo-bins/cargo-binstall) (prebuilt binary when available) or `cargo install`:

```sh
# Prebuilt binary via cargo-binstall
cargo binstall modelcruise-cli

# Or compile and install from crates.io
cargo install modelcruise-cli
```

To build from a local checkout instead:

```sh
cargo build --release -p modelcruise-cli
# Binary path: ./target/release/mc
```

### Start the Server

```sh
mc serve [--host 127.0.0.1] [--port 11434] [--registry path/to/registry]
```

### End-to-End Workflow

```sh
# 1. Register a Git registry (skip if using --registry or ./registry.toml)
mc source add example https://example.com/registry.git

# 2. Explicitly install the required engine (and driver, if the engine declares one)
mc engine install example-engine

# 3. Preview the resolution plan, then pull and lock model weights
mc pull example-model --dry-run
mc pull example-model

# 4. Load the model and run a single-turn chat (or call the HTTP API directly)
mc load example-model
mc run example-model --prompt "Hello"
```

### Environment Variables

| Variable | Applies To | Default | Description |
| --- | --- | --- | --- |
| `MC_HOME` | `mc serve` | Platform user data dir + `modelcruise` | Server data directory (sources, models, packages, blobs, jobs, logs, runtime configs). |
| `MC_SERVER` | CLI client commands | `http://127.0.0.1:11434` | Management and inference server base URL. |
| `MC_REGISTRY` | `mc serve` | `./registry.toml` in CWD if present | Local registry directory used when `--registry` is not passed. |
| `RUST_LOG` | `mc serve` | `info` | Tracing filter for server logs (written to stderr). |

## CLI Reference

Except for `mc serve` and offline `mc source lint`, all commands communicate with the running server via `MC_SERVER`. Most management, inspection, and lint commands accept `--json` for machine-readable output.

Human-readable output and streamed chat content replace terminal control characters with `?` to prevent terminal escape injection (streamed chat preserves newlines and tabs); `--json` output is unchanged.

### Registry Sources

```sh
mc source add <id> <git-url> [--ref <ref>] [--root <subdir>]
mc source list
mc source update [id]          # updates all sources when [id] is omitted
mc source remove <id>
mc source lint [path] [--json] # offline lint; path defaults to "."
```

### Engines, Drivers, and Packages

```sh
mc engine install <name> [--variant <variant>] [--engine-version <req>]
mc engine list
mc engine show <name>

mc driver install <name> [--version <semver-req>]
mc driver list
mc driver show <name>

mc package list
mc package remove <engine|driver> <name> <version>
```

### Models

```sh
mc pull <name> [--dry-run]     # dry-run prints the resolution plan without writing
mc create -f path/to/model.toml # register a local model.toml and pull its weights
mc list
mc show <name>
mc rm <name>
```

### Runtime and Chat

```sh
mc load <name>
mc ps
mc unload <name>
mc run <name> --prompt "hello" # single-turn chat
mc run <name>                  # interactive line-by-line SSE chat from stdin
```

### Generation Jobs

```sh
mc jobs list
mc jobs show <id>
mc jobs follow <id>            # stream progress snapshots until the job finishes
mc jobs cancel <id>
mc prune [--older-than <secs>] # prune terminal jobs using their retention or an explicit window
```

## Configuration Example

Configure lifecycle controls such as readiness probing, idle unloading, concurrency limits, and job retention in `engines/<name>/engine.toml`:

```toml
[lifecycle]
ready_path = "/health"
ready_timeout_secs = 120
shutdown_grace_secs = 10
max_in_flight = 4
idle_timeout_secs = 300
job_retention_secs = 86400
```

See [docs/configuration.md](docs/configuration.md) for the complete registry layout, TOML schemas (`registry.toml`, `model.toml`, `engine.toml`, `package.toml`, `sources.toml`), `model.lock.json`, version schemes, package resolution order, command placeholders, and MiniJinja config templates.

## HTTP API Overview

- **Health & status**: `GET /healthz`, `GET /api/v1/status`
- **Sources**: `GET/POST /api/v1/sources`, `POST /api/v1/sources/{id}/update`, `DELETE /api/v1/sources/{id}`
- **Engines & drivers**: `GET /api/v1/engines`, `GET /api/v1/engines/{name}`, `POST /api/v1/engines/{name}/install`, `GET /api/v1/drivers`, `GET /api/v1/drivers/{name}`, `POST /api/v1/drivers/{name}/install`
- **Packages**: `GET /api/v1/packages`, `DELETE /api/v1/packages/{kind}/{name}/{version}`
- **Models & processes**: `GET/POST /api/v1/models`, `GET/DELETE /api/v1/models/{name}`, `POST /api/v1/models/pull` (`?dry_run=true` or NDJSON stream), `POST /api/v1/models/{name}/load`, `POST /api/v1/models/{name}/unload`, `GET /api/v1/ps`
- **Inference**: `GET /v1/models`, `GET /v1/models/{model}`, `POST /v1/chat/completions`, `POST /v1/embeddings`, `POST /v1/rerank`, `POST /v1/audio/speech`, `POST /v1/audio/transcriptions`, `POST /v1/images/generations` (OpenAI-compatible synchronous passthrough), `POST /v1/decisions` (alias `POST /v1/systemone`)
- **Async generation & jobs**: `POST /v1/comfyui/images/generations`, `POST /v1/comfyui/videos/generations`, `POST /v1/sdcpp/images/generations`, `POST /v1/sdcpp/videos/generations`, `GET /v1/jobs`, `GET /v1/jobs/{id}`, `GET /v1/jobs/{id}/events` (SSE), `POST /v1/jobs/{id}/cancel`, `GET /v1/jobs/{id}/files/{index}`, `POST /api/v1/prune`

See [docs/api.md](docs/api.md) for request/response payloads, streaming event formats, upstream protocol contracts, and error status codes.

## Development and Testing

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

See [docs/architecture.md](docs/architecture.md) for the crate map and runtime design, and [AGENTS.md](AGENTS.md) for contributor and coding-agent rules.

## License

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE).
