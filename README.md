# ModelCruise

ModelCruise is a multi-engine model runtime written in Rust with axum and tokio. Model, engine, and package definitions are written in TOML.

## Status

Initial development (M0 foundation). Only the following capabilities exist:

- Rust workspace with strict TOML configuration schemas and parser for `model.toml`, `engine.toml`, `package.toml`, `registry.toml`, `sources.toml`, and model lock types.
- Offline local registry lint via `mc source lint [PATH] [--json]`.
- Minimal HTTP service via `mc serve [--host <IP>] [--port <PORT>]` (default `127.0.0.1:11434`), exposing `GET /healthz` and `GET /api/v1/status`. Non-loopback binding is refused until authentication exists.

## Usage

Build:

```sh
cargo build -p mc-cli
```

Show CLI help:

```sh
./target/debug/mc --help
```

Lint a local registry (PATH defaults to the current directory):

```sh
./target/debug/mc source lint <PATH>
./target/debug/mc source lint <PATH> --json
```

Start the HTTP service:

```sh
./target/debug/mc serve [--host 127.0.0.1] [--port 11434]
```

Run tests:

```sh
cargo test --workspace
```
