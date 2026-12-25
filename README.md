# ModelCruise

ModelCruise is a multi-engine model runtime written in Rust with axum and tokio. Model, engine, and package definitions are written in TOML.

## Status

M1 vertical slice. Only the following capabilities exist:

- Unified model source URIs: `hf://`, `ms://`, `https://`, and `file:///`.
- Git registry sources.
- Engine package install and list.
- Model pull with lock, list, show, create, and remove.
- llama.cpp engine runtime (load, unload, ps, run) and chat completions with SSE.
- Management API under `/api/v1`.

Non-loopback binding is refused until authentication exists. Driver packages are not installable yet.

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

Install and list engine packages:

```sh
./target/debug/mc engine install llama.cpp --variant cpu
./target/debug/mc engine list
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
- `/api/v1/models`: list, show, create, pull (NDJSON stream), load, unload, and remove models
- `GET /api/v1/ps`
- `POST /v1/chat/completions` (SSE when `stream` is `true`)

Run tests:

```sh
cargo test --workspace
```
