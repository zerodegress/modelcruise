# ModelCruise

ModelCruise is a multi-engine model runtime written in Rust with axum and tokio. Model, engine, and package definitions are written in TOML.

## Status

M2 vertical slice. Only the following capabilities exist:

- Unified model source URIs: `hf://`, `ms://`, `https://`, and `file:///`.
- Git registry sources.
- External driver and engine package management with `mc engine install/list/show`, `mc driver install/list/show`, and `mc package list/remove`.
- Model pull with lock, list, show, create, and remove.
- Supervised driver and engine processes with cleanup on unload, failure, or shutdown, managed by `mc run`, `mc load`, `mc unload`, and `mc ps`.
- Config templates declared by engine definitions and driver packages, rendered at runtime and passed to commands through the `{config}` placeholder.
- Driver details in `mc load`, `mc ps`, and `mc pull` output.
- Chat completions with SSE and a per-model `max_in_flight` limit that returns HTTP 429 when reached.
- Management API under `/api/v1`.

Non-loopback binding is refused until authentication exists. Only the `openai-http` protocol is supported by the runtime. Package removal is refused while a stored model lock references the package.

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

HTTP API:

- `GET /healthz`, `GET /api/v1/status`
- `/api/v1/sources`: list, add, update, and remove git registry sources
- `/api/v1/engines`: list, show, and install engine packages
- `/api/v1/drivers`: list, show, and install driver packages
- `/api/v1/packages`: list and remove installed packages
- `/api/v1/models`: list, show, create, pull (NDJSON stream), load, unload, and remove models
- `GET /api/v1/ps`
- `POST /v1/chat/completions` (SSE when `stream` is `true`; HTTP 429 when `max_in_flight` is reached)

Run tests:

```sh
cargo test --workspace
```
