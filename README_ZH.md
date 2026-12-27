# ModelCruise

[English](README.md) | 中文

ModelCruise 是用 Rust（`axum`、`tokio`、`clap`）编写的本地/内网多引擎模型运行时。模型、引擎以及可安装的引擎/驱动包均通过严格的 TOML 清单定义，并借助 Git registry 分发；项目不依赖数据库，以文件系统作为事实来源。

**文档导航：** [架构设计](docs/architecture.md) · [配置与 Registry 参考](docs/configuration.md) · [HTTP API 参考](docs/api.md) · [变更日志](CHANGELOG.md) · [Agent 开发规则](AGENTS.md)

## 当前能力

- **Git registry 与离线 Lint**：管理 Git registry 源（`mc source add/list/update/remove`），支持本地 registry（`--registry`、`MC_REGISTRY` 或当前目录下的 `./registry.toml`），并可通过 `mc source lint` 进行离线校验。
- **统一模型源与内容寻址存储**：支持从 `hf://`、`ms://`、`https://` 和 `file:///` URI 拉取权重，提供 glob 文件过滤、SHA-256 校验、去重 blob 存储与可复现的 `model.lock.json` 锁定。
- **引擎与外部 Driver 包管理**：通过 `mc engine`、`mc driver`、`mc package` 安装、查看和删除包。当已保存的模型锁引用某个包时，拒绝删除该包。
- **进程组监督与配置模板**：将引擎与 driver 作为进程组统一监督，在卸载、崩溃或服务关闭时一并清理；运行时渲染 MiniJinja 配置模板并通过 `{config}` 占位符传给命令。
- **图像与视频生成**：`openai-http` 引擎通过同步的 `POST /v1/images/generations` 运行 `image_generation` 模型；`comfyui-http` 引擎通过 `POST /v1/comfyui/images/generations` 与 `POST /v1/comfyui/videos/generations` 运行 ComfyUI 工作流作业；`sdcpp-http` 引擎通过 `POST /v1/sdcpp/images/generations` 与 `POST /v1/sdcpp/videos/generations` 运行 sd.cpp 原生作业。作业通过 SSE 提供进度，支持取消与产物下载，并按保留期清理。
- **闲置卸载与并发限制**：
  - 引擎可选配置 `[lifecycle] idle_timeout_secs`（正整数秒；默认禁用），自动卸载闲置模型且不中断在途或流式推理请求；下一次推理请求到来时自动重新加载。
  - 引擎可选配置 `[lifecycle] max_in_flight`，按模型限制总并发推理请求数（在 `chat`、`embedding`、`rerank`、`tts`、`asr`、`image_generation`、`video_generation`、`decision` 之间共享），达到上限时返回 HTTP `429`。
- **推理与管理 HTTP API**：
  - 基于 `openai-http` 提供 `POST /v1/chat/completions`（支持 SSE 流式）、`POST /v1/embeddings`、`POST /v1/rerank`、`POST /v1/audio/speech`（JSON）、`POST /v1/audio/transcriptions`（`multipart/form-data`）与 `POST /v1/images/generations`（同步图像透传）。语音 JSON 请求不受默认请求体大小限制，会原样转发上游特定扩展字段；声音克隆与声音设计取决于上游支持。
  - 基于 `systemone-http` 提供 `POST /v1/decisions`（别名 `POST /v1/systemone`）System One 判别接口，传入 `state` 与 `questions`（`noul`、`choice`、`score`）并返回 `answers`。
  - 基于 `comfyui-http` 提供 ComfyUI 工作流图像与视频生成接口 `POST /v1/comfyui/images/generations` 与 `POST /v1/comfyui/videos/generations`，基于 `sdcpp-http` 提供 sd.cpp 原生图像与视频生成接口 `POST /v1/sdcpp/images/generations` 与 `POST /v1/sdcpp/videos/generations`，均支持持久化作业、`GET /v1/jobs/{id}/events` 的 SSE 进度流、取消与产物下载。
  - 严格任务门控：模型未声明所请求任务时推理返回 HTTP `400`；拉取与加载时若模型任务不被引擎任务和协议支持则返回 HTTP `409`。
  - `/api/v1` 下提供完整的管理 API。

### 当前限制

- **仅允许回环地址**：在鉴权实现前，`mc serve` 拒绝绑定非回环地址。
- **支持的协议与任务**：当前运行时支持 `openai-http`（`chat`、`embedding`、`rerank`、`tts`、`asr`、`image_generation`）、`systemone-http`（`decision`）、`comfyui-http`（`image_generation`、`video_generation`）与 `sdcpp-http`（`image_generation`、`video_generation`）；`cli` 协议仍仅限 Schema 定义。Schema 中定义的全部任务均已可运行。
- **非对话任务仅限 HTTP**：`mc run` 仅支持 `chat`。
- **显式安装**：`load` 和推理请求不会隐式联网下载包或模型权重。

## 快速开始

### 构建

```sh
cargo build -p modelcruise-cli
./target/debug/mc --help
```

### 启动服务

```sh
./target/debug/mc serve [--host 127.0.0.1] [--port 11434] [--registry path/to/registry]
```

### 环境变量

| 环境变量 | 适用范围 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `MC_HOME` | `mc serve` | 平台用户数据目录 + `modelcruise` | 服务数据目录（仓库缓存、模型、包、blob、日志与运行时配置）。 |
| `MC_SERVER` | CLI 客户端命令 | `http://127.0.0.1:11434` | 管理与推理服务的基址 URL。 |
| `MC_REGISTRY` | `mc serve` | 若当前目录存在 `./registry.toml` 则自动使用 | 未传入 `--registry` 时使用的本地 registry 目录。 |
| `RUST_LOG` | `mc serve` | `info` | 服务端日志过滤级别（输出至 stderr）。 |

## CLI 参考

大多数管理、查询与 lint 命令均支持 `--json` 输出结构化 JSON。

### Registry 源

```sh
mc source add <id> <git-url> [--ref <ref>] [--root <subdir>]
mc source list
mc source update [id]          # updates all sources when [id] is omitted
mc source remove <id>
mc source lint [path] [--json] # offline lint; path defaults to "."
```

### 引擎、Driver 与包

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

### 模型管理

```sh
mc pull <name> [--dry-run]     # dry-run prints the resolution plan without writing
mc create -f path/to/model.toml
mc list
mc show <name>
mc rm <name>
```

### 运行时与对话

```sh
mc load <name>
mc ps
mc unload <name>
mc run <name> --prompt "hello" # single-turn chat
mc run <name>                  # interactive line-by-line SSE chat from stdin
```

### 生成作业

```sh
mc jobs list
mc jobs show <id>
mc jobs follow <id>            # stream progress snapshots until the job finishes
mc jobs cancel <id>
mc prune [--older-than <secs>] # prune terminal jobs using their retention or an explicit window
```

## 配置示例

在 `engines/<name>/engine.toml` 中配置生命周期控制（如闲置卸载、并发上限与作业保留期）：

```toml
[lifecycle]
ready_path = "/health"
ready_timeout_secs = 120
shutdown_grace_secs = 10
max_in_flight = 4
idle_timeout_secs = 300
job_retention_secs = 86400
```

完整的 registry 目录结构、TOML Schema（`registry.toml`、`model.toml`、`engine.toml`、`package.toml`、`sources.toml`）、版本方案、命令占位符及 MiniJinja 配置模板请参见 [docs/configuration.md](docs/configuration.md)。

## HTTP API 概览

- **健康与状态**：`GET /healthz`、`GET /api/v1/status`
- **仓库源**：`GET/POST /api/v1/sources`、`POST /api/v1/sources/{id}/update`、`DELETE /api/v1/sources/{id}`
- **引擎与 Driver**：`GET /api/v1/engines`、`GET /api/v1/engines/{name}`、`POST /api/v1/engines/{name}/install`、`GET /api/v1/drivers`、`GET /api/v1/drivers/{name}`、`POST /api/v1/drivers/{name}/install`
- **已安装包**：`GET /api/v1/packages`、`DELETE /api/v1/packages/{kind}/{name}/{version}`
- **模型与进程**：`GET/POST /api/v1/models`、`GET/DELETE /api/v1/models/{name}`、`POST /api/v1/models/pull`（`?dry_run=true` 或 NDJSON 流）、`POST /api/v1/models/{name}/load`、`POST /api/v1/models/{name}/unload`、`GET /api/v1/ps`
- **推理接口**：`POST /v1/chat/completions`、`POST /v1/embeddings`、`POST /v1/rerank`、`POST /v1/audio/speech`、`POST /v1/audio/transcriptions`、`POST /v1/decisions`（别名 `POST /v1/systemone`）；生成接口：`POST /v1/images/generations`（OpenAI 兼容同步透传）、`POST /v1/comfyui/images/generations`、`POST /v1/comfyui/videos/generations`、`POST /v1/sdcpp/images/generations`、`POST /v1/sdcpp/videos/generations`
- **生成作业**：`GET /v1/jobs`、`GET /v1/jobs/{id}`、`GET /v1/jobs/{id}/events`（SSE）、`POST /v1/jobs/{id}/cancel`、`GET /v1/jobs/{id}/files/{index}`、`POST /api/v1/prune`

请求/响应体、流式事件格式与错误状态码详见 [docs/api.md](docs/api.md)。

## 开发与测试

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

关于 crate 划分与运行时设计请参见 [docs/architecture.md](docs/architecture.md)，贡献与 AI Agent 开发规范请参见 [AGENTS.md](AGENTS.md)。

## 许可证

采用 Apache License 2.0 授权，详见 [LICENSE](LICENSE)。
