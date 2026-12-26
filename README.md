# ModelCruise

ModelCruise is a multi-engine model runtime written in Rust with axum and tokio. Model, engine, and package definitions are written in TOML.

## Status

M3 vertical slice. Only the following capabilities exist:

- Unified model source URIs: `hf://`, `ms://`, `https://`, and `file:///`.
- Git registry sources.
- External driver and engine package management with `mc engine install/list/show`, `mc driver install/list/show`, and `mc package list/remove`.
- Model pull with lock, list, show, create, and remove.
- Supervised driver and engine processes with cleanup on unload, failure, or shutdown, managed by `mc run`, `mc load`, `mc unload`, and `mc ps`.
- Idle model unloading: when an engine sets `[lifecycle] idle_timeout_secs` (seconds, must be positive; disabled by default), an idle model is unloaded automatically; in-flight and streaming inference requests are not interrupted, and the next inference request auto-loads the model again.
- Config templates declared by engine definitions and driver packages, rendered at runtime and passed to commands through the `{config}` placeholder.
- Driver details in `mc load`, `mc ps`, and `mc pull` output.
- Chat completions at `POST /v1/chat/completions` with SSE, embeddings at `POST /v1/embeddings`, and rerank at `POST /v1/rerank`.
- System One decisions at `POST /v1/decisions` (alias `POST /v1/systemone`) with `state` and `questions` (`noul`, `choice`, `score`) returning `answers`.
- Task gating: a model must declare the requested task or the request returns HTTP 400; model tasks must be supported by the engine tasks and protocol at pull and load.
- A per-model `max_in_flight` limit applies to all inference requests and is shared across chat, embedding, rerank, and decision, returning HTTP 429 when reached.
- Structured tasks are available over HTTP only; `mc run` remains chat-only.
- Management API under `/api/v1`.

Non-loopback binding is refused until authentication exists. The runtime supports `openai-http` (`chat`, `embedding`, `rerank`) and `systemone-http` (`decision`); other protocols and tasks are not yet supported. Package removal is refused while a stored model lock references the package.

## Usage

Build:

```sh
cargo build -p mc-cli
```

Show CLI help:

```sh
./target/debug/mc --help
```

Environment:

- `MC_HOME`: data directory for the server.
- `MC_SERVER`: management server base URL for CLI client commands (default `http://127.0.0.1:11434`).

Start the server (default `127.0.0.1:11434`):

```sh
./target/debug/mc serve [--host 127.0.0.1] [--port 11434] [--registry path/to/registry]
```

Manage git registry sources:

```sh
./target/debug/mc source add example https://example.com/example/registry.git
./target/debug/mc source list
./target/debug/mc source update example
./target/debug/mc source remove example
```

Lint a local registry (PATH defaults to the current directory):

```sh
./target/debug/mc source lint path/to/registry
```

Install, show, and list engine packages:

```sh
./target/debug/mc engine install llama.cpp --variant cpu
./target/debug/mc engine list
./target/debug/mc engine show llama.cpp
```

Install, list, and show driver packages:

```sh
./target/debug/mc driver install example-driver --version 1.0.0
./target/debug/mc driver list
./target/debug/mc driver show example-driver
```

Manage installed packages:

```sh
./target/debug/mc package list
./target/debug/mc package remove driver example-driver 1.0.0
```

Manage models (model sources use `hf://`, `ms://`, `https://`, or `file:///` URIs):

```sh
./target/debug/mc pull example-model
./target/debug/mc pull example-model --dry-run
./target/debug/mc create -f path/to/model.toml
./target/debug/mc list
./target/debug/mc show example-model
./target/debug/mc rm example-model
```

Run and manage loaded models:

```sh
./target/debug/mc run example-model --prompt "hello"
./target/debug/mc load example-model
./target/debug/mc ps
./target/debug/mc unload example-model
```

Configure idle unloading in an engine definition:

```toml
[lifecycle]
idle_timeout_secs = 300
```

HTTP API:

- `GET /healthz`, `GET /api/v1/status`
- `/api/v1/sources`: list, add, update, and remove git registry sources
- `/api/v1/engines`: list, show, and install engine packages
- `/api/v1/drivers`: list, show, and install driver packages
- `/api/v1/packages`: list and remove installed packages
- `/api/v1/models`: list, show, create, pull (NDJSON stream), load, unload, and remove models
- `GET /api/v1/ps`
- `POST /v1/chat/completions` (requires the model's `chat` task; SSE when `stream` is `true`)
- `POST /v1/embeddings` (requires the model's `embedding` task; forwarded to an `openai-http` upstream `/v1/embeddings`)
- `POST /v1/rerank` (requires the model's `rerank` task; forwarded to an `openai-http` upstream `/v1/rerank`)
- `POST /v1/decisions` and `POST /v1/systemone` (alias; requires the model's `decision` task; forwarded to a `systemone-http` upstream `/v1/systemone`)
- Inference requests for a task the model does not declare return HTTP 400; HTTP 429 is returned when the model's `max_in_flight` limit is reached.

Run tests:

```sh
cargo test --workspace
```
