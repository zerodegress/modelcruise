# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased

### Added

- **OpenAI-compatible model listing**: Added `GET /v1/models` and `GET /v1/models/{model}` returning OpenAI-style model list and model object payloads for installed models with a valid `model.lock.json` (`id`, `object`, `created`, `owned_by`).
- **Startup environment variables for engines and drivers**: Added optional `[exec.env]` on `engine.toml` and `[env]` on driver `package.toml` manifests (disallowed on engine packages), persisted in driver `install.json` and exposed on `InstalledPackage` (omitted when empty). Environment variable keys must match `^[A-Za-z_][A-Za-z0-9_]*$`, values disallow NUL bytes and support `{...}` placeholders, and rendered variables overlay the server environment when spawning engine and driver processes.

### Changed

- **Speech synthesis extension fields**: `POST /v1/audio/speech` accepts large JSON payloads without the default request-body limit and forwards upstream-specific extension fields unchanged, including vendor voice-cloning/voice-design fields and saved custom-voice objects such as `{"id": "voice_example"}`. Voice cloning and voice design still depend on the upstream engine and model.

## [0.2.0] - 2026-12-26

### Added

- **Speech synthesis and transcription tasks**: `openai-http` engines can run `tts` and `asr` models through `POST /v1/audio/speech` (JSON) and `POST /v1/audio/transcriptions` (`multipart/form-data`), forwarding upstream audio responses and sharing per-model concurrency limits and idle unloading with other inference tasks.
- **OpenAI-compatible image generation**: `openai-http` engines can run `image_generation` models through `POST /v1/images/generations`, forwarding the OpenAI-compatible request to the upstream engine and returning its status, content type, and body unchanged.
- **ComfyUI and sd.cpp generation jobs**: `comfyui-http` engines can run `image_generation` and `video_generation` workflow jobs through `POST /v1/comfyui/images/generations` and `POST /v1/comfyui/videos/generations`; `sdcpp-http` engines can run native sd.cpp image and video jobs through `POST /v1/sdcpp/images/generations` and `POST /v1/sdcpp/videos/generations` using sd.cpp's `/sdcpp/v1/img_gen`, `/sdcpp/v1/vid_gen`, job status, and cancellation APIs.
- **Async generation jobs**: persistent job records and artifacts under `$MC_HOME/jobs` shared by ComfyUI workflow and sd.cpp native jobs, job listing and inspection at `GET /v1/jobs` and `GET /v1/jobs/{id}`, SSE progress events at `GET /v1/jobs/{id}/events`, cancellation at `POST /v1/jobs/{id}/cancel`, artifact downloads at `GET /v1/jobs/{id}/files/{index}`, restart recovery that marks interrupted jobs failed, and retention cleanup through `[lifecycle] job_retention_secs` and `POST /api/v1/prune`.
- **Job CLI**: `mc jobs list`, `mc jobs show`, `mc jobs follow`, `mc jobs cancel`, and `mc prune [--older-than <secs>]`, with `--json` output where applicable.

## [0.1.0] - 2026-12-26

### Added

- **Core schemas & resolution**: Rust workspace (`modelcruise-core`, `modelcruise-store`, `modelcruise-sources`, `modelcruise-engines`, `modelcruise-runtime`, `modelcruise-app`, `modelcruise-api`, `modelcruise-cli`) with strict `schema = 1` TOML manifests (`registry`, `model`, `engine`, `package`, `sources`, and `model.lock.json`), `semver` and `llama-build` version schemes, and deterministic engine/driver package resolution.
- **Registry sources & linting**: Git registry source management (`mc source add`, `list`, `update`, `remove`) and offline registry validation (`mc source lint` with human-readable and `--json` output).
- **Model sources & storage**: Unified model source URIs (`hf://`, `ms://`, `https://`, `file:///`) with glob filtering, SHA-256 verification, atomic writes, content-addressed blob storage, and model locks (`mc pull`, `mc create -f`, `mc list`, `mc show`, `mc rm`).
- **Engine, driver, and package management**: Install, inspect, and remove engine and driver packages (`mc engine install/list/show`, `mc driver install/list/show`, `mc package list/remove`); package removal is refused while referenced by a stored model lock, and `mc pull`, `mc load`, and `mc ps` include driver details.
- **Config templates & process supervision**: MiniJinja config templates declared by engine definitions and driver packages rendered at runtime via `{config}`, with supervised driver and engine process groups cleaned up on unload, failure, or shutdown (`mc load`, `mc unload`, `mc ps`, `mc run`).
- **Lifecycle controls**:
  - Per-model concurrency limiting via `[lifecycle] max_in_flight`, shared across all inference tasks (`chat`, `embedding`, `rerank`, `decision`), returning HTTP `429` when reached.
  - Automatic idle model unloading via optional `[lifecycle] idle_timeout_secs` (disabled by default) without interrupting in-flight or streaming requests, with automatic reload on the next inference request.
- **HTTP server & APIs**:
  - `mc serve` with loopback-only enforcement, `GET /healthz`, `GET /api/v1/status`, and management routes under `/api/v1` (including NDJSON pull streaming and `?dry_run=true`).
  - Inference endpoints: `POST /v1/chat/completions` (with SSE when `stream` is `true`), `POST /v1/embeddings`, `POST /v1/rerank` over `openai-http`, and `POST /v1/decisions` (alias `POST /v1/systemone`) over `systemone-http` for `noul`, `choice`, and `score` questions.
  - Strict task/protocol validation at pull and load (`409 Conflict`) and per-request task gating at inference (`400 Bad Request`).
- **Project documentation**: Rule-based `AGENTS.md` and reference documentation in `docs/architecture.md`, `docs/configuration.md`, and `docs/api.md`.
- **License and packaging metadata**: Apache-2.0 license at the repository root with Cargo package metadata (`license`, `repository`, `readme`, descriptions, and versioned internal dependencies) for GitHub releases and crates.io packaging.
