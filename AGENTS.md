# AGENTS.md

Rules and engineering constraints for coding agents working in `modelcruise`.

## 1. Project Scope and Principles

- ModelCruise is a local/intranet multi-engine model runtime written in Rust (`axum`, `tokio`, `clap`) where models, engines, and packages are defined in TOML and distributed via Git registries.
- **Filesystem is the source of truth**: do not introduce a database. Persist state under `$MC_HOME` using atomic writes and content-addressed blobs.
- **Keep the three source concepts distinct**:
  - Registry sources: Git repositories holding TOML definitions and config templates (no weights or binaries).
  - Model sources: Weight files fetched via `hf://`, `ms://`, `https://`, or `file:///`.
  - Package sources: Engine and driver artifacts (`github-release`, `forgejo-release`, `https`, `local`).
- **Explicit installation**: never trigger implicit network downloads of packages or weights during `load` or inference requests.
- **Security baseline**: refuse non-loopback bind addresses in `mc serve` until authentication is implemented.
- **Optional dependencies**: do not pull external drivers or in-process ONNX runtimes into default workspace dependencies.
- **Ignored workspace scratch**: `.scratch/` is gitignored working material. Never commit it, and never reference `.scratch/` paths from tracked source code or documentation.

## 2. Workspace Architecture and Crate Boundaries

Respect the strict bottom-up crate DAG. Never introduce reverse or cyclic dependencies:

```text
modelcruise-core   modelcruise-store
        │                  │
        ├─────────┬────────┘
        ▼         ▼
modelcruise-sources   modelcruise-engines (depends on modelcruise-core only)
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
            modelcruise-cli (depends on modelcruise-api, modelcruise-app, modelcruise-sources)
```

Crate responsibilities:

- `modelcruise-core`: Pure domain schemas (`model`, `engine`, `package`, `registry`, `sources_config`, `lock`), validation (`Validate`, `parse_toml`), version schemes (`semver`, `llama-build`), and engine/driver resolution (`resolver`). **No filesystem, network, or async I/O.**
- `modelcruise-store`: `$MC_HOME` directory layout (`Store`), atomic file writes (`write_atomic`), and SHA-256 content-addressed storage (`BlobStore`). **No dependency on `modelcruise-core`.**
- `modelcruise-sources`: Offline registry loading and linting (`registry`), Git source cloning/updating (`sources`), model URI resolution/downloading (`models`), and package archive extraction/installation (`packages`).
- `modelcruise-engines`: Engine/driver command assembly, placeholder substitution, parameter validation (`command`), and strict MiniJinja config template rendering (`template`).
- `modelcruise-runtime`: Supervised engine and driver process groups (`nix`), readiness probing, per-model `max_in_flight` concurrency limiting, `idle_timeout_secs` unloading, and HTTP inference proxying.
- `modelcruise-app`: Application `Service` orchestrating catalog merge, package installation/removal, model pull/create/lock/delete, task/protocol preflight checks, and runtime calls.
- `modelcruise-api`: Thin `axum` HTTP layer mapping routes to `modelcruise-app::Service`, serializing JSON/NDJSON/SSE responses, and translating `AppError` to HTTP status codes. Keep business logic in `modelcruise-app`, not in route handlers.
- `modelcruise-cli`: `mc` binary (`clap`). Except for `mc serve` and offline `mc source lint`, all CLI commands must talk to the running daemon over HTTP via `ApiClient` (`MC_SERVER`).

When a feature spans multiple layers, implement and verify bottom-up: `modelcruise-core` -> `modelcruise-store`/`modelcruise-sources`/`modelcruise-engines` -> `modelcruise-runtime` -> `modelcruise-app` -> `modelcruise-api` -> `modelcruise-cli` -> docs.

## 3. Rust, Style, and Error-Handling Rules

- **Toolchain**: Rust `stable` (`rust-toolchain.toml`), edition `2024`, workspace `resolver = "3"`.
- **No unsafe**: `[workspace.lints.rust] unsafe_code = "forbid"` applies to every crate. Every crate `Cargo.toml` must keep `[lints] workspace = true`; never add `unsafe` blocks or weaken lints.
- **Dependencies**: declare shared dependencies in root `[workspace.dependencies]` and inherit them with `.workspace = true`.
- **Typed errors**: define crate-level errors with `thiserror::Error`. In `modelcruise-app`, map failures to `AppError` variants consistently, as `modelcruise-api` maps them directly to HTTP status codes:
  - `AppError::Invalid` -> `400 Bad Request`
  - `AppError::NotFound` -> `404 Not Found`
  - `AppError::Conflict` -> `409 Conflict`
  - `AppError::Busy` -> `429 Too Many Requests`
  - `AppError::Upstream` -> `502 Bad Gateway`
  - `AppError::Unavailable` -> `503 Service Unavailable`
  - `AppError::Internal` -> `500 Internal Server Error`
- **Language and comments**: write all identifiers, error messages, doc comments, and commit messages in English. Avoid noisy inline comments; keep doc comments concise (1-2 lines).

## 4. Schema, Storage, and Resolution Invariants

- **Strict TOML schemas**:
  - Every configuration document must require `schema = 1`, derive `#[serde(deny_unknown_fields)]`, implement `modelcruise_core::config::Validate`, and be parsed through `modelcruise_core::config::parse_toml`.
  - Report nested validation errors with dotted/indexed paths (e.g. `engine.version`, `provides[0].engine`, `params.ctx_size.min`).
- **Identifiers**: length `1..=100`, matching `^[a-z0-9][a-z0-9._-]*$`. Validate all user-supplied names (models, engines, drivers, sources, variants, params, template targets) before using them in filesystem paths.
- **Path safety**:
  - Reject NUL bytes, backslashes (`\`), absolute paths, Windows drive prefixes, `.` and `..` segments for relative paths (config templates, package entrypoints, archive entries).
  - Canonicalize and verify containment within the expected root directory before reading templates or executing package entrypoints.
- **Atomic writes and locks**:
  - Persist manifests, `sources.toml`, and `model.lock.json` via `modelcruise_store::write_atomic`.
  - Store downloaded model files in `BlobStore` (`$MC_HOME/blobs/sha256/<hex>`) and verify SHA-256 digests when declared.
  - Refuse removing any installed engine or driver package that is still referenced by a stored `model.lock.json`.
- **Deterministic resolution**:
  - Preserve resolver priority: explicit model `variant` > `engine.prefer` order > highest engine version (in `engine.version_scheme`) > highest package SemVer > package name.
  - Preserve catalog precedence: local registry (`--registry` / `MC_REGISTRY` / `./registry.toml`) > `sources.toml` order (first wins for duplicate models, engines, and `(name, version)` packages).
- **Task and protocol gating**:
  - Check model tasks against `engine.tasks` and `engine.protocol.supports(task)` at pull and load (`409 Conflict` on mismatch).
  - Check that the target model declares the requested task on every inference request (`400 Bad Request` if missing).
  - Supported protocol/task pairs live in `modelcruise_core::engine::Protocol::supports` and `modelcruise_runtime::runtime::resolve_endpoint`; keep them strictly aligned.

## 5. Runtime and Process Supervision Invariants

- Spawn engine and driver processes in dedicated process groups and terminate via `killpg`, escalating to `SIGKILL` after `shutdown_grace_secs` (default `10s`).
- Never leave orphan processes: if engine readiness times out, driver spawn fails, driver readiness times out, a process dies, a model is unloaded, or the server shuts down, terminate both driver and engine process groups.
- Hold `InferenceGuard` (which owns both the `max_in_flight` semaphore permit and the `ActivityTracker` guard) for the entire duration of streaming responses (including SSE) so concurrency limits and `idle_timeout_secs` accurately reflect in-flight streams.
- Keep `modelcruise-engines` template rendering strict (`UndefinedBehavior::Strict`, `AutoEscape::None`, no template loader) and reject unknown `{...}` placeholders in command/arg strings.
- Route inference traffic exclusively over loopback (`127.0.0.1`) with `reqwest::Client::builder().no_proxy()`.

## 6. Testing and Verification Rules

Run all workspace checks before considering any code change complete:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Testing rules:

- **Offline and isolated**: tests must never require live internet access or touch real user home directories. Use `tempfile` for `$MC_HOME` and registries, `wiremock` for HTTP endpoints, and `tower::ServiceExt` for `modelcruise-api` router tests.
- **Neutral fixtures**: use neutral names (`example`, `example.com`, `tiny-chat`, etc.). Never include personal paths, private domains, or real tokens/credentials.
- **Environment isolation in CLI tests**: explicitly set or remove `MC_HOME`, `MC_SERVER`, `MC_REGISTRY`, and `RUST_LOG` when spawning `mc`.
- **Coverage**: add or update integration tests in the affected crate's `tests/` directory whenever changing schemas, resolution, storage, runtime supervision, HTTP routes, or CLI commands.

## 7. Documentation and VCS Rules

- **Accuracy over aspiration**: document only capabilities that exist in the current implementation. Clearly distinguish unsupported protocols, tasks, or endpoints as unimplemented.
- **Keep docs synchronized**: whenever changing CLI flags/subcommands, environment variables, HTTP routes/status codes, TOML schemas, or runtime lifecycle behavior, update all affected docs in the same task:
  - `README.md` and `README_ZH.md` (keep both in parity)
  - `docs/configuration.md`, `docs/api.md`, `docs/architecture.md`
  - `CHANGELOG.md` (under `## Unreleased`, following Keep a Changelog 1.1.0)
- **Commit messages**: use English Conventional Commits (`feat(scope): ...`, `fix(scope): ...`, `test(scope): ...`, `refactor(scope): ...`, `build(deps): ...`, `docs: ...`), where `scope` is the crate short name (`core`, `store`, `sources`, `engines`, `runtime`, `app`, `api`, `cli`) when scoped to a crate.
- **VCS hygiene**: `.jj` and `.git` are co-located in this repo. Do not run destructive VCS commands (`reset --hard`, `push --force`, `abandon`, etc.) unless explicitly requested by the user.
