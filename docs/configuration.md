# Configuration and Registry Reference

[README](../README.md) · [Architecture](architecture.md) · **Configuration & Registry** · [HTTP API](api.md)

## Contents

- [Global Schema Rules](#global-schema-rules)
- [Registry Layout & Offline Linting](#registry-layout--offline-linting)
- [`registry.toml`](#registrytoml)
- [`model.toml`](#modeltoml)
- [`engine.toml`](#enginetoml)
- [`package.toml`](#packagetoml)
- [Package Resolution Order](#package-resolution-order)
- [Command Placeholders and Config Templates](#command-placeholders-and-config-templates)
- [`$MC_HOME/sources.toml`](#mc_homesourcestoml)
- [`model.lock.json`](#modellockjson)

## Global Schema Rules

All ModelCruise configuration manifests enforce strict TOML validation:

- `schema = 1` is required on every manifest.
- Unknown fields are rejected (`deny_unknown_fields`).
- Identifiers (`name`, `alias`, `variant`, parameter keys, `source.id`, `template.target`, optional registry `name`) must be 1–100 ASCII characters matching `^[a-z0-9][a-z0-9._-]*$`.
- SHA-256 digests must be 64 ASCII hexadecimal characters.
- Relative file paths (such as `template.file`, package `entrypoint`, and `local` package paths) must not contain NUL bytes, backslashes (`\`), leading `/`, Windows drive prefixes, or `.`/`..` traversal segments.

## Registry Layout & Offline Linting

A registry (local directory or Git repository) uses the following directory layout. Only `registry.toml` is strictly required; `models/`, `engines/`, and `packages/` directories are optional when empty.

```text
<registry-root>/
├── registry.toml
├── models/
│   └── <model-name>/
│       └── model.toml
├── engines/
│   └── <engine-name>/
│       ├── engine.toml
│       └── <optional-template-file>
└── packages/
    ├── engine/
    │   └── <package-name>/
    │       └── <semver>.toml
    └── driver/
        └── <package-name>/
            ├── <semver>.toml
            └── <optional-template-file>
```

Validate a registry offline with `mc source lint [PATH] [--json]` (defaults to `.`):

- Verifies `registry.toml` and every manifest against its strict `schema = 1` rules.
- Verifies that directory names match `name` in `model.toml`, `engine.toml`, and package manifests.
- Verifies that `packages/engine/` contains `kind = "engine"` manifests, `packages/driver/` contains `kind = "driver"` manifests, and each package filename matches `<version>.toml` (SemVer).
- Emits a warning (not an error) when a package uses `source.kind = "local"`, because local paths are machine-specific and not portable.

## `registry.toml`

```toml
schema = 1
name = "example"
description = "Example ModelCruise registry"
```

- `schema` (required): `1`.
- `name` (optional): valid identifier.
- `description` (optional): non-blank string.

## `model.toml`

```toml
schema = 1
name = "qwen2.5-7b-instruct-q4"
description = "Qwen2.5 7B Instruct GGUF"
tasks = ["chat"]
aliases = ["qwen"]

[engine]
name = "llama.cpp"
version = ">=b4500, <b6000"
variant = "cuda"

[engine.config]
ctx_size = 8192
n_gpu_layers = 999

[source]
uri = "hf://Qwen/Qwen2.5-7B-Instruct-GGUF"
revision = "main"
include = ["*q4_k_m.gguf"]
exclude = ["*.md"]

[defaults]
temperature = 0.7
top_p = 0.8
top_k = 40
repeat_penalty = 1.1
max_tokens = 4096
stop = ["<|im_end|>"]

[prompt]
system = "You are a helpful assistant."

[resources]
gpu = "auto"
min_vram = "4GiB"
```

### Fields

- `tasks` (required, non-empty, unique): values in `chat`, `embedding`, `rerank`, `tts`, `asr`, `image_generation`, `video_generation`, `decision`.
  - Runnable protocol/task combinations:
    - `openai-http`: `chat`, `embedding`, `rerank`, `tts`, `asr`, `image_generation`
    - `comfyui-http`: `image_generation`, `video_generation`
    - `sdcpp-http`: `image_generation`, `video_generation`
    - `systemone-http`: `decision`
- `aliases` (optional): unique identifiers, none equal to `name`.
- `[engine]`:
  - `name` (required): engine identifier.
  - `version` (optional): version requirement parsed according to the engine's `version_scheme`.
  - `variant` (optional): pins a specific engine package variant.
  - `config` (optional table): key/value overrides validated at load time against the engine's `[params.<key>]` declarations (unknown keys are rejected).
- `[source]`: unified `uri` supporting four schemes:
  - `hf://<repo>`: Hugging Face repository. Optional `revision` (defaults to `"main"`), `include` (glob list), `exclude` (glob list); `sha256` is not allowed.
  - `ms://<repo>`: ModelScope repository. Optional `revision` (defaults to `"master"`), `include` (glob list), `exclude` (glob list); `sha256` is not allowed.
  - `https://<url>`: direct file download. Optional `sha256`; `revision`, `include`, and `exclude` are not allowed.
  - `file:///<path>`: local regular file. Optional `sha256`; `revision`, `include`, and `exclude` are not allowed.
  - Glob filtering (`hf://` and `ms://`): when `include` is non-empty, a file must match at least one `include` pattern; any file matching an `exclude` pattern is skipped; at least one file must match or pull fails.
- HTTP model fetches (`hf://`, `ms://`, and `https://`) follow at most five redirects and only to `https://` targets; a rejected redirect fails the operation (HTTP `502` for pull). Existing content-addressed blobs are SHA-256 verified before reuse, and a mismatch fails the pull.
- `[defaults]` (optional): `temperature` (`>= 0`, finite), `top_p` (`0..=1`), `top_k` (`> 0`), `repeat_penalty` (`>= 0`), `max_tokens` (`> 0`), `stop` (non-blank strings).
- `[prompt]` (optional): `system`, `template_file`.
- `[resources]` (optional): `gpu` (`auto` | `required` | `off`), `min_vram`.

> `[defaults]`, `[prompt]`, and `[resources]` are validated manifest metadata; ModelCruise does not inject `[defaults]` or `[prompt]` into forwarded HTTP inference payloads.

## `engine.toml`

```toml
schema = 1
name = "llama.cpp"
description = "llama.cpp server (GGUF)"
tasks = ["chat", "embedding", "rerank"]
protocol = "openai-http"
version_scheme = "llama-build"
prefer = ["cuda", "rocm", "metal", "cpu"]

[exec]
command = ["{engine.bin}", "-m", "{model.primary}", "--host", "{host}", "--port", "{port}"]
args = ["--alias", "{model.name}"]

[exec.env]
CUDA_VISIBLE_DEVICES = "0"

[params.ctx_size]
type = "integer"
default = 4096
min = 512
flag = "--ctx-size"

[params.n_gpu_layers]
type = "integer"
default = 999
flag = "-ngl"

[lifecycle]
ready_path = "/health"
ready_timeout_secs = 120
shutdown_grace_secs = 10
max_in_flight = 1
idle_timeout_secs = 300
job_retention_secs = 86400

[resources]
gpu = "auto"
min_vram = "4GiB"
```

### Optional Sections

- `[driver]`: requires an external driver package:
  ```toml
  [driver]
  name = "example-driver"
  version = ">=1.0.0, <2.0.0" # SemVer requirement
  ```
- `[template]`: config file template relative to `engines/<name>/`:
  ```toml
  [template]
  file = "config.yaml.j2"
  target = "config.yaml"
  ```
- `[resources]`: same optional `gpu` (`auto` | `required` | `off`) and `min_vram` metadata fields as `model.toml`.

### Reference Details

- `protocol`:
  - `openai-http` (`chat`, `embedding`, `rerank`, `tts`, `asr`, `image_generation`)
  - `comfyui-http` (`image_generation`, `video_generation`)
  - `sdcpp-http` (`image_generation`, `video_generation`)
  - `systemone-http` (`decision`)
  - `cli` (schema-only; not runnable at runtime)
- `version_scheme`:
  - `semver` (default): standard SemVer versions and requirements.
  - `llama-build`: versions of the form `bNNNN`; comma-separated comparators using `>=`, `>`, `<=`, `<`, or `=` (for example `>=b4500, <b6000`).
- `[exec]`:
  - `command` (required, non-empty list of non-blank strings): `command[0]` is the executable program and remaining items are its initial arguments.
  - `args` (optional list of non-blank strings): appended after `command`, followed by rendered `[params]` flags.
  - `env` (optional table of string keys/values): startup environment variables passed to the engine process (overlaying the server environment). Keys must match `^[A-Za-z_][A-Za-z0-9_]*$`; values may be empty, must not contain NUL bytes, and support engine `{...}` placeholders.
- `[params.<name>]`:
  - `type`: `integer`, `string`, `boolean`, `enum`, `path`, `list`.
  - `default` (optional): must match `type` (for `enum`, must be listed in `values`).
  - `min` / `max` (optional, `integer` only): `min <= max`.
  - `values` (required for `enum`, disallowed otherwise): non-empty unique non-blank strings.
  - `flag` (optional): CLI flag emitted before the value in lexicographical parameter-name order. For `boolean`, `flag` is emitted alone when `true` and omitted when `false`. For `list`, items must be strings or integers and `flag` is emitted once per item. Parameters without `flag` are still type-checked and available via `[engine.config]` in templates.
- `[lifecycle]` (all optional; numeric fields must be positive integers):
  - `ready_path`: HTTP `GET` path polled until a `2xx` response (when omitted, TCP connect readiness on the engine port is used). It must be an absolute HTTP path starting with a single `/` (for example `/health` or `/v1/health?verbose=1`), without backslashes or control characters; values such as `@host/path`, `//host/path`, and `health` are validation errors. At runtime the probe URL must target `127.0.0.1:<port>` with no credentials; redirects are not followed and a `3xx` response is treated as not ready.
  - `ready_timeout_secs`: defaults to `60`.
  - `shutdown_grace_secs`: defaults to `10`.
  - `max_in_flight`: per-model concurrency limit shared across all inference tasks, including generation jobs.
  - `idle_timeout_secs`: idle unload timeout in seconds (disabled when omitted).
  - `job_retention_secs`: retention window in seconds for terminal generation jobs (`completed`, `failed`, `cancelled`) and their artifacts (ComfyUI and sd.cpp); defaults to `86400` when omitted.

## `package.toml`

### Engine Package (`packages/engine/<name>/<version>.toml`)

```toml
schema = 1
kind = "engine"
name = "llama.cpp-cpu"
version = "1.0.0"
variant = "cpu"
entrypoint = "bin/llama-server"

[[provides]]
engine = "llama.cpp"
version = "b5000"

[requires]
platform = ["linux-x86_64"]

[source]
kind = "github-release"
repo = "example/llama.cpp"
tag = "b5000"
asset = "llama-b5000-linux-x64.tar.gz"
sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
```

- Required for engine packages: `variant`, non-empty `[[provides]]` (unique `engine` entries), and `[source]`.
- `entrypoint` is optional in the manifest schema but required at installation time; it must be a safe relative path inside the extracted archive and is marked executable (`chmod +x`) during installation.
- Disallowed on engine packages: `protocol`, `wraps`, `args`, `env`, `lifecycle`, `template`.

### Driver Package (`packages/driver/<name>/<version>.toml`)

```toml
schema = 1
kind = "driver"
name = "example-driver"
version = "1.0.0"
protocol = "systemone-http"
entrypoint = "bin/driver"
args = ["--listen", "{host}:{port}", "--upstream", "{engine.host}:{engine.port}", "--config", "{config}"]

[[wraps]]
engine = "example-engine"
version = ">=1.0.0"

[lifecycle]
ready_path = "/healthz"
ready_timeout_secs = 30
shutdown_grace_secs = 10

[template]
file = "driver.yaml.j2"
target = "driver.yaml"

[source]
kind = "https"
url = "https://example.com/releases/example-driver-1.0.0.tar.gz"
sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
```

- Required for driver packages: `protocol`, non-empty `[[wraps]]` (unique `engine` entries, where `version` is a requirement parsed using the wrapped engine's `version_scheme`), and `[source]`.
- Optional for driver packages: `entrypoint` (required at install time), `args`, `env` (startup environment variables overlaying the server environment; keys must match `^[A-Za-z_][A-Za-z0-9_]*$`, values may be empty, must not contain NUL bytes, and support driver `{...}` placeholders), `[lifecycle]` (`ready_path` with the same absolute HTTP path validation as engine `[lifecycle]`, `ready_timeout_secs`, `shutdown_grace_secs`), `[template]` (relative to `packages/driver/<name>/`), `[requires]`.
- Disallowed on driver packages: `variant`, `provides`.

### Common Package Metadata (`[requires]`)

`[requires]` accepts optional lists of non-blank strings for `platform` and `runtime`. These fields are validated manifest metadata.

### Package Sources

| `source.kind` | Required fields | Optional fields | Download / Resolution |
| --- | --- | --- | --- |
| `github-release` | `repo` (`owner/name`), `tag`, `asset`, `sha256` | — | `https://github.com/<repo>/releases/download/<tag>/<asset>` (constructed from validated path segments) |
| `forgejo-release` | `server` (absolute `https://` URL without credentials, query, or fragment), `repo` (`owner/name`), `tag`, `asset`, `sha256` | — | `<server>/<repo>/releases/download/<tag>/<asset>` (constructed from validated path segments) |
| `https` | `url` (must start with `https://`), `sha256` | — | Direct `GET <url>` |
| `local` | `path` (safe relative path inside the registry root) | `sha256` | Resolved relative to `<registry-root>` |

- For `github-release` and `forgejo-release`: `repo` must be exactly `owner/name` (two non-empty segments, neither `.` nor `..`, without whitespace, control characters, `?`, `#`, `@`, or backslashes); `tag` and `asset` are slash-separated path segment lists where every segment is non-empty and not `.` or `..`, without `?`, `#`, backslashes, or control characters. For `forgejo-release`, `server` must be an absolute `https://` URL without credentials, query, or fragment (a port and base path are allowed). Release download URLs are constructed segment-wise from these validated fields.
Supported archive formats: `.zip`, `.tar`, `.tar.gz`/`.tgz`, and `.tar.zst`/`.tzst`. Archive extraction rejects path traversal and symlinks/hard links escaping the extraction root.
- Package downloads follow at most five redirects, only to `https://` targets, and are capped at 4 GiB (both declared `Content-Length` and streamed bytes). Archive extraction allows at most 10,000 entries, 2 GiB per entry, and 4 GiB total uncompressed data; archives exceeding these limits are rejected. Rejected redirects during package download are reported as HTTP `502`.
- An installed package is reused only when its recorded metadata matches the manifest and its digest matches the declared `sha256` (when present); otherwise installation downloads and reinstalls the package. During normal `mc pull` / `POST /api/v1/models/pull`, an installed engine or driver package whose digest differs from the manifest's declared `sha256` fails preflight with `409 Conflict`; reinstall it with `mc engine install` or `mc driver install`.

## Package Resolution Order

When selecting an engine package for a model:

1. Filter to `kind = "engine"` packages providing the target engine whose provided version satisfies `model.engine.version` and whose `variant` matches `model.engine.variant` (when set).
2. Rank candidates in strict priority order:
   1. Variant preference: listed earlier in `engine.prefer` first; unlisted variants last (sorted lexicographically).
   2. Highest engine version (under `engine.version_scheme`).
   3. Highest package SemVer version.
   4. Lexicographical package name.
3. If `engine.driver` is configured, select the highest-SemVer `kind = "driver"` package matching the driver name, driver SemVer requirement, `engine.protocol`, and a `[[wraps]]` entry compatible with the selected engine version.

## Command Placeholders and Config Templates

### Command Placeholders

Tokens use `{name}` syntax (lowercase ASCII letters, digits are not part of tokens, `.` and `_` are allowed); any unrecognized `{token}` is rejected.

- **Engine `exec.command` / `exec.args` / `exec.env`**:
  - `{engine.bin}`: installed engine entrypoint path
  - `{model.primary}`: primary model weight blob path (first `.gguf` file in the lock, otherwise the first locked file)
  - `{model.name}`: model identifier
  - `{host}`: engine loopback host (`127.0.0.1`)
  - `{port}`: engine loopback port
  - `{config}`: rendered engine config file path (only valid when `[template]` is declared)
- **Driver `args` / `env`**:
  - `{host}` / `{port}`: driver service listen address (`127.0.0.1` + service port)
  - `{engine.host}` / `{engine.port}`: underlying engine loopback address
  - `{model.name}` / `{model.primary}`: model identifier and primary weight blob path
  - `{config}`: rendered driver config file path (only valid when `[template]` is declared)

### MiniJinja Config Templates

Templates are rendered with strict undefined variable checking (`UndefinedBehavior::Strict`), auto-escaping disabled (`AutoEscape::None`), and no file includes. Available template context:

```json
{
  "model": { "name": "<model>", "primary": "/path/to/blob" },
  "engine": { "name": "<engine>", "host": "127.0.0.1", "port": 12345 },
  "driver": { "name": "<driver>", "host": "127.0.0.1", "port": 12346 },
  "config": { "...": "model [engine.config] values" }
}
```

- The `driver` key is omitted when the engine does not use a driver.
- `config` contains the model's `[engine.config]` entries as-is (it does not pre-populate defaults from `[params]`). Because undefined access is strict, use `config.get("key", default_value)` or `config.key | default(...)` for optional parameters.

## `$MC_HOME/sources.toml`

Managed by `mc source add/remove` (or `/api/v1/sources`):

```toml
schema = 1

[[sources]]
id = "example"
git = "https://example.com/example/registry.git"
ref = "main"
root = "registry"
```

- `id` (required): unique source identifier.
- `git` (required): non-blank Git repository URL.
- `ref` (optional): Git branch, tag, or commit to check out.
- `root` (optional): subdirectory within the repository containing `registry.toml`.

## `model.lock.json`

Written atomically to `$MC_HOME/models/<name>/model.lock.json` on successful `mc pull` or `mc create -f`. Do not edit manually; re-run `mc pull <name>` to refresh.

```json
{
  "schema": 1,
  "model": "example-model",
  "definition": {
    "source": "example",
    "commit": "0123456789abcdef0123456789abcdef01234567",
    "digest": "sha256:..."
  },
  "model_sources": [
    {
      "source": { "uri": "file:///path/to/model.gguf" },
      "revision": null,
      "files": [
        { "path": "model.gguf", "digest": "sha256:...", "size": 1024 }
      ]
    }
  ],
  "engine": {
    "engine": "llama.cpp",
    "engine_version": "b5000",
    "variant": "cpu",
    "package": {
      "name": "llama.cpp-cpu",
      "version": "1.0.0",
      "digest": "sha256:..."
    },
    "driver": null
  }
}
```

- `model.lock.json` pins the definition provenance, resolved weight file digests, and installed engine (and optional driver) package versions and archive digests.
- `DELETE /api/v1/packages/{kind}/{name}/{version}` refuses to remove any package still referenced by a stored `model.lock.json`.
