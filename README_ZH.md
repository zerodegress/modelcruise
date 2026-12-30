# ModelCruise

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable (Edition 2024)](https://img.shields.io/badge/Rust-stable%20%28Edition%202024%29-orange.svg)](rust-toolchain.toml)

[English](README.md) | 中文

ModelCruise 是用 Rust（`axum`、`tokio`、`clap`）编写的本地/内网多引擎模型运行时。模型、引擎以及可安装的引擎/驱动包均通过严格的 TOML 清单定义，并借助 Git registry 分发；项目不依赖数据库，以文件系统作为唯一事实来源。

**文档导航：** [架构设计](docs/architecture.md) · [配置与 Registry 参考](docs/configuration.md) · [HTTP API 参考](docs/api.md) · [变更日志](CHANGELOG.md) · [Agent 开发规则](AGENTS.md)

## 核心能力

- **Git registry 与离线 Lint**：管理 Git registry 源（`mc source add/list/update/remove`），支持本地 registry（`--registry`、`MC_REGISTRY` 或当前目录下的 `./registry.toml`），并可通过 `mc source lint` 进行离线校验。
- **统一模型源与内容寻址存储**：支持从 `hf://`、`ms://`、`https://` 和 `file:///` URI 拉取权重，提供 glob 文件过滤、SHA-256 校验、去重 blob 存储与可复现的 `model.lock.json` 锁定。
- **显式引擎与外部 Driver 包管理**：通过 `mc engine`、`mc driver`、`mc package` 安装、查看和删除包。`load` 和推理请求不会隐式联网下载包或模型权重；当已保存的 `model.lock.json` 引用某个包时，拒绝删除该包。
- **本地 API 与下载加固**：`mc serve` 仍仅绑定回环地址并拦截跨源与 DNS 重绑定请求；作业产物下载使用安全的响应类型与响应头；模型 blob 与包归档经过完整性校验，并限制重定向、下载大小与归档规模；人类可读的 CLI 与流式对话输出已做终端转义防护。API 鉴权尚未实现。
- **进程组监督、启动环境变量与配置模板**：将引擎与 driver 作为进程组统一监督，在卸载、崩溃或服务关闭时一并清理；支持通过 `[exec.env]`（引擎）与 `[env]`（driver）配置启动环境变量及占位符替换；运行时渲染严格的 MiniJinja 配置模板并通过 `{config}` 占位符传给命令。
- **闲置卸载与并发限制**：
  - 引擎可选配置 `[lifecycle] idle_timeout_secs`（正整数秒；默认禁用），自动卸载闲置模型且不中断在途请求、SSE 流式响应或活跃生成作业；下一次推理请求到来时自动重新加载。
  - 引擎可选配置 `[lifecycle] max_in_flight`，按模型限制所有任务共享的总并发推理请求数，达到上限时返回 HTTP `429 Too Many Requests`。
- **严格任务与协议门控**：模型未声明所请求任务时推理返回 HTTP `400`；拉取与加载时若模型任务不被引擎任务和协议支持则返回 HTTP `409`。
- **统一推理、异步生成作业与管理 API**：
  - 基于 `openai-http` 提供同步 OpenAI 兼容推理，包括对话 SSE 流式输出、无默认请求体大小限制且原样透传上游扩展字段的语音合成、原始 multipart 透传的语音转写，以及同步图像生成。
  - 基于 `comfyui-http`（ComfyUI 工作流）与 `sdcpp-http`（sd.cpp 原生接口）提供持久化异步生成作业，支持 `GET /v1/jobs/{id}/events` 的 SSE 进度流、取消、产物下载、重启恢复与按保留期清理。
  - 基于 `systemone-http` 提供 System One 判别接口（`noul`、`choice`、`score`）。
  - `/api/v1` 下提供完整的管理 API。

### 支持的协议与任务

| 协议 | 支持的任务 | HTTP 端点 | 执行模式 |
| --- | --- | --- | --- |
| `openai-http` | `chat`、`embedding`、`rerank`、`tts`、`asr`、`image_generation` | `POST /v1/chat/completions`、`/v1/embeddings`、`/v1/rerank`、`/v1/audio/speech`、`/v1/audio/transcriptions`、`/v1/images/generations` | 同步 / SSE（`chat`） |
| `comfyui-http` | `image_generation`、`video_generation` | `POST /v1/comfyui/images/generations`、`/v1/comfyui/videos/generations` | 异步作业（`202 Accepted`） |
| `sdcpp-http` | `image_generation`、`video_generation` | `POST /v1/sdcpp/images/generations`、`/v1/sdcpp/videos/generations` | 异步作业（`202 Accepted`） |
| `systemone-http` | `decision` | `POST /v1/decisions`（别名 `POST /v1/systemone`） | 同步 |
| `cli` | — | — | 仅限 Schema 定义（不可运行） |

> 语音合成 JSON 请求（`POST /v1/audio/speech`）不受默认请求体大小限制，并会原样转发上游特定扩展字段；声音克隆与声音设计取决于上游引擎与模型的支持。

## 路线图

ModelCruise 正在积极开发中，以下是近期规划与当前限制：

- [ ] **鉴权与非回环地址绑定**：实现 API 鉴权，使 `mc serve` 可安全绑定非回环地址（当前强制仅允许回环地址）。
- [ ] **更多协议与引擎支持**：为当前仅限 Schema 定义的 `cli` 协议补充运行时执行支持，并扩展更多引擎协议。
- [ ] **多任务 CLI 执行**：将 `mc run` 从仅支持 `chat` 扩展至更多任务（非对话任务当前仅支持 HTTP 接口）。

## 快速开始

支持类 Unix 系统。从源码构建需要 Rust stable 工具链（edition 2024，参见 [rust-toolchain.toml](rust-toolchain.toml)）。

### 安装

通过 [cargo-binstall](https://github.com/cargo-bins/cargo-binstall)（有预编译产物时直接下载）或 `cargo install` 安装 `mc` 客户端与服务端二进制：

```sh
# 通过 cargo-binstall 安装预编译二进制
cargo binstall modelcruise-cli

# 或通过 crates.io 从源码编译安装
cargo install modelcruise-cli
```

如需从本地仓库构建：

```sh
cargo build --release -p modelcruise-cli
# 生成的二进制路径：./target/release/mc
```

### 启动服务

```sh
mc serve [--host 127.0.0.1] [--port 11434] [--registry path/to/registry]
```

### 端到端使用流程

```sh
# 1. 注册 Git registry 源（若启动时使用 --registry 或 ./registry.toml 可跳过）
mc source add example https://example.com/registry.git

# 2. 显式安装所需引擎（若引擎声明了 driver，则同样先安装 driver）
mc engine install example-engine

# 3. 预览解析计划，然后拉取并锁定模型权重
mc pull example-model --dry-run
mc pull example-model

# 4. 加载模型并发起单轮对话（或直接调用 HTTP API）
mc load example-model
mc run example-model --prompt "Hello"
```

### 环境变量

| 环境变量 | 适用范围 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `MC_HOME` | `mc serve` | 平台用户数据目录 + `modelcruise` | 服务数据目录（仓库缓存、模型、包、blob、作业、日志与运行时配置）。 |
| `MC_SERVER` | CLI 客户端命令 | `http://127.0.0.1:11434` | 管理与推理服务的基址 URL。 |
| `MC_REGISTRY` | `mc serve` | 若当前目录存在 `./registry.toml` 则自动使用 | 未传入 `--registry` 时使用的本地 registry 目录。 |
| `RUST_LOG` | `mc serve` | `info` | 服务端日志过滤级别（输出至 stderr）。 |

## CLI 参考

除 `mc serve` 与离线 `mc source lint` 外，所有命令均通过 `MC_SERVER` 与运行中的服务进行 HTTP 通信。大多数管理、查询与 lint 命令均支持 `--json` 输出结构化 JSON。

人类可读输出与流式对话内容会将终端控制字符替换为 `?`，以防止终端转义注入（流式对话保留换行与制表符）；`--json` 输出保持不变。

### Registry 源

```sh
mc source add <id> <git-url> [--ref <ref>] [--root <subdir>]
mc source list
mc source update [id]          # 省略 [id] 时更新全部源
mc source remove <id>
mc source lint [path] [--json] # 离线校验；path 默认为 "."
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
mc pull <name> [--dry-run]      # --dry-run 仅输出解析计划，不写入文件
mc create -f path/to/model.toml # 注册本地 model.toml 并拉取模型权重
mc list
mc show <name>
mc rm <name>
```

### 运行时与对话

```sh
mc load <name>
mc ps
mc unload <name>
mc run <name> --prompt "hello" # 单轮对话
mc run <name>                  # 从标准输入逐行进行的交互式 SSE 对话
```

### 生成作业

```sh
mc jobs list
mc jobs show <id>
mc jobs follow <id>            # 持续流式输出进度快照直至作业结束
mc jobs cancel <id>
mc prune [--older-than <secs>] # 按作业保留期或指定时间窗口清理已终结作业
```

## 配置示例

在 `engines/<name>/engine.toml` 中配置就绪探测、闲置卸载、并发上限与作业保留期等生命周期控制项：

```toml
[lifecycle]
ready_path = "/health"
ready_timeout_secs = 120
shutdown_grace_secs = 10
max_in_flight = 4
idle_timeout_secs = 300
job_retention_secs = 86400
```

完整的 registry 目录结构、TOML Schema（`registry.toml`、`model.toml`、`engine.toml`、`package.toml`、`sources.toml`）、`model.lock.json`、版本方案、包解析优先级、命令占位符及 MiniJinja 配置模板请参见 [docs/configuration.md](docs/configuration.md)。

## HTTP API 概览

- **健康与状态**：`GET /healthz`、`GET /api/v1/status`
- **仓库源**：`GET/POST /api/v1/sources`、`POST /api/v1/sources/{id}/update`、`DELETE /api/v1/sources/{id}`
- **引擎与 Driver**：`GET /api/v1/engines`、`GET /api/v1/engines/{name}`、`POST /api/v1/engines/{name}/install`、`GET /api/v1/drivers`、`GET /api/v1/drivers/{name}`、`POST /api/v1/drivers/{name}/install`
- **已安装包**：`GET /api/v1/packages`、`DELETE /api/v1/packages/{kind}/{name}/{version}`
- **模型与进程**：`GET/POST /api/v1/models`、`GET/DELETE /api/v1/models/{name}`、`POST /api/v1/models/pull`（`?dry_run=true` 或 NDJSON 流）、`POST /api/v1/models/{name}/load`、`POST /api/v1/models/{name}/unload`、`GET /api/v1/ps`
- **推理接口**：`GET /v1/models`、`GET /v1/models/{model}`、`POST /v1/chat/completions`、`POST /v1/embeddings`、`POST /v1/rerank`、`POST /v1/audio/speech`、`POST /v1/audio/transcriptions`、`POST /v1/images/generations`（OpenAI 兼容同步透传）、`POST /v1/decisions`（别名 `POST /v1/systemone`）
- **异步生成与作业**：`POST /v1/comfyui/images/generations`、`POST /v1/comfyui/videos/generations`、`POST /v1/sdcpp/images/generations`、`POST /v1/sdcpp/videos/generations`、`GET /v1/jobs`、`GET /v1/jobs/{id}`、`GET /v1/jobs/{id}/events`（SSE）、`POST /v1/jobs/{id}/cancel`、`GET /v1/jobs/{id}/files/{index}`、`POST /api/v1/prune`

请求/响应体、流式事件格式、上游协议约定与错误状态码详见 [docs/api.md](docs/api.md)。

## 开发与测试

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

关于 crate 划分与运行时设计请参见 [docs/architecture.md](docs/architecture.md)，贡献与 AI Agent 开发规范请参见 [AGENTS.md](AGENTS.md)。

## 许可证

采用 Apache License 2.0 授权，详见 [LICENSE](LICENSE)。
