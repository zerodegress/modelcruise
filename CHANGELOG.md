# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased

### Added

- Rust workspace with strict TOML schemas for model, engine, package, registry, source, and model lock definitions, plus engine package resolution.
- Offline registry linting with `mc source lint` (human-readable and JSON output).
- HTTP service `mc serve` with health and status endpoints.
- Unified model sources using `hf://`, `ms://`, `https://`, and `file:///` URIs, with file filtering, checksum verification, content-addressed blob storage, and model locks.
- Git registry source management with `mc source add`, `list`, `update`, and `remove`.
- Engine package installation and listing with `mc engine install` and `mc engine list`.
- Model management with `mc pull`, `mc create -f`, `mc list`, `mc show`, and `mc rm`.
- llama.cpp runtime management with `mc run`, `mc load`, `mc unload`, and `mc ps`.
- OpenAI-compatible `POST /v1/chat/completions` with SSE streaming when `stream` is `true`.
- Management API under `/api/v1` for sources, engines, models, and running processes.
- External driver package management with `mc driver install`, `mc driver list`, and `mc driver show`.
- Engine inspection with `mc engine show`, and installed package management with `mc package list` and `mc package remove`; removal is refused while a stored model lock references the package.
- Engine package installation now supports engines that require an external driver.
- Model pulls and locks include the selected driver package, and `mc pull`, `mc load`, and `mc ps` report driver details.
- Config templates declared by engine definitions and driver packages are rendered at runtime and passed to commands through the `{config}` placeholder.
- Driver and engine processes are supervised together and cleaned up on unload, failure, or shutdown.
- Per-model chat concurrency limits with `lifecycle.max_in_flight`; requests over the limit return HTTP 429.
- Management API routes for driver packages and installed packages under `/api/v1`.
