# Configuration and Registry Reference

All ModelCruise definitions use strict TOML schemas:

- `schema = 1` is required on every manifest.
- Unknown fields are rejected (`deny_unknown_fields`).
- Identifiers (`name`, `alias`, `variant`, parameter keys, `source.id`, `template.target`, optional registry `name`) must be 1–100 ASCII characters matching `^[a-z0-9][a-z0-9._-]*$`.
- SHA-256 values must be 64 ASCII hex characters.

## Registry Layout

A registry (local directory or Git repository) has the following layout, validated offline with `mc source lint [PATH] [--json]`:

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

Directory names must match the manifest `name` field, and package filenames must match `<version>.toml` (SemVer). Using `kind = "local"` in a package source emits a lint warning because local paths are machine-specific.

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
  - Currently runnable tasks: `chat`, `embedding`, `rerank`, `tts`, `asr`, and `image_generation` (`openai-http`); `decision` (`systemone-http`); and `image_generation`, `video_generation` (`comfyui-http` and `sdcpp-http`).
- `aliases` (optional): unique identifiers, none equal to `name`.
- `[engine]`:
  - `name` (required): engine identifier.
  - `version` (optional): version requirement parsed according to the engine's `version_scheme`.
  - `variant` (optional): locks a specific engine package variant.
  - `config` (optional table): key/value overrides validated against the engine's `[params.<key>]` declarations.
- `[source]`: unified `uri` supporting four schemes:
  - `hf://<repo>` / `ms://<repo>`: optional `revision`, `include` (glob list), `exclude` (glob list); `sha256` is not allowed.
  - `https://<url>`: optional `sha256`; `revision`, `include`, `exclude` are not allowed.
  - `file:///<path>`: optional `sha256`; `revision`, `include`, `exclude` are not allowed.
- `[defaults]` (optional): `temperature` (`>= 0`, finite), `top_p` (`0..=1`), `top_k` (`> 0`), `repeat_penalty` (`>= 0`), `max_tokens` (`> 0`), `stop` (non-blank strings).
- `[prompt]` (optional): `system`, `template_file`.
- `[resources]` (optional): `gpu` (`auto` | `required` | `off`), `min_vram`.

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

### Reference Details

- `protocol`: `openai-http` (supports `chat`, `embedding`, `rerank`, `tts`, `asr`, `image_generation`), `systemone-http` (supports `decision`), `comfyui-http` (supports `image_generation`, `video_generation`), `sdcpp-http` (supports `image_generation`, `video_generation`), `cli` (schema only).
- `version_scheme`:
  - `semver` (default): standard SemVer versions and requirements.
  - `llama-build`: versions like `b4500`; comma-separated comparators using `>=`, `>`, `<=`, `<`, `=` (e.g. `>=b4500, <b6000`).
- `[params.<name>]`:
  - `type`: `integer`, `string`, `boolean`, `enum`, `path`, `list`.
  - `default` (optional): must match `type`.
  - `min` / `max` (optional, `integer` only): `min <= max`.
  - `values` (required for `enum`, disallowed otherwise): non-empty unique strings.
  - `flag` (optional): CLI flag emitted before the value (for `boolean`, emitted alone when `true`; for `list`, emitted once per string/integer item; parameters without `flag` are still validated and available in templates).
- `[lifecycle]` (all optional; numeric fields must be positive integers):
  - `ready_path`: HTTP GET path polled until 2xx (when omitted, TCP connect readiness is used).
  - `ready_timeout_secs`: defaults to `60`.
  - `shutdown_grace_secs`: defaults to `10`.
  - `max_in_flight`: per-model concurrency limit shared across all inference tasks, including generation jobs.
  - `idle_timeout_secs`: idle unload timeout in seconds (disabled when omitted).
  - `job_retention_secs`: retention window in seconds for terminal generation jobs (`completed`, `failed`, `cancelled`) and their artifacts for both ComfyUI workflow and sd.cpp native jobs; defaults to `86400` when omitted. Expired jobs are cleaned lazily and by `POST /api/v1/prune` or `mc prune`.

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

### Package Sources

| `source.kind` | Required fields | Optional fields |
| --- | --- | --- |
| `github-release` | `repo` (`owner/name`), `tag`, `asset`, `sha256` | — |
| `forgejo-release` | `server`, `repo` (`owner/name`), `tag`, `asset`, `sha256` | — |
| `https` | `url` (must start with `https://`), `sha256` | — |
| `local` | `path` | `sha256` |

Supported archive formats: `.zip`, `.tar`, `.tar.gz`/`.tgz`, and `.tar.zst`/`.tzst`.

## Package Resolution Order

When selecting an engine package for a model:

1. Filter to `kind = "engine"` packages providing the target engine whose version satisfies `model.engine.version` and whose `variant` matches `model.engine.variant` (if set).
2. Rank candidates by:
   1. Variant preference: listed earlier in `engine.prefer` first; unlisted variants last (sorted lexicographically).
   2. Highest engine version (under `engine.version_scheme`).
   3. Highest package SemVer version.
   4. Lexicographical package name.
3. If `engine.driver` is configured, select the highest-SemVer `kind = "driver"` package matching the driver name, driver SemVer requirement, `engine.protocol`, and a `wraps` entry compatible with the selected engine version.

## Command Placeholders and Config Templates

### Command Placeholders

Unknown `{token}` placeholders are rejected.

- **Engine `exec.command` / `exec.args`**:
  - `{engine.bin}`: installed engine entrypoint path
  - `{model.primary}`: primary model weight blob path (first `.gguf` file in lock, otherwise first locked file)
  - `{model.name}`: model identifier
  - `{host}`: engine loopback host (`127.0.0.1`)
  - `{port}`: engine loopback port
  - `{config}`: rendered engine config file path (only valid when `[template]` is declared)
- **Driver `args`**:
  - `{host}` / `{port}`: driver service listen address (`127.0.0.1` + service port)
  - `{engine.host}` / `{engine.port}`: underlying engine address
  - `{model.name}` / `{model.primary}`: model identifier and primary weight blob path
  - `{config}`: rendered driver config file path (only valid when `[template]` is declared)

### MiniJinja Config Templates

Templates are rendered with strict undefined variable checking (`UndefinedBehavior::Strict`), auto-escaping disabled, and no file includes. Available template context:

```json
{
  "model": { "name": "<model>", "primary": "/path/to/blob" },
  "engine": { "name": "<engine>", "host": "127.0.0.1", "port": 12345 },
  "driver": { "name": "<driver>", "host": "127.0.0.1", "port": 12346 },
  "config": { "...": "model [engine.config] values" }
}
```

The `driver` key is omitted when the engine does not use a driver.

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

- `ref` (optional): Git branch, tag, or commit to check out.
- `root` (optional): subdirectory within the repository containing `registry.toml`.
