# ModelCruise

ModelCruise 是用 Rust、axum 和 tokio 编写的多引擎模型运行时。模型、引擎和包的定义均使用 TOML。

## 状态

M3 竖切阶段。当前仅具备以下能力：

- 统一的模型源 URI：`hf://`、`ms://`、`https://` 和 `file:///`。
- Git registry 源。
- 外部 driver 与引擎包管理：`mc engine install/list/show`、`mc driver install/list/show` 和 `mc package list/remove`。
- 模型拉取（含锁定）、列表、查看、创建与删除。
- 受监督的 driver 与引擎进程，卸载、失败或关闭时清理，通过 `mc run`、`mc load`、`mc unload` 和 `mc ps` 管理。
- 闲置模型卸载：引擎设置 `[lifecycle] idle_timeout_secs`（秒数，须为正；默认禁用）后，闲置模型会自动卸载；不会中断在途或流式推理请求，下一次推理请求会自动重新加载模型。
- 引擎定义和 driver 包声明的配置模板，在运行时渲染并通过 `{config}` 占位符传给命令。
- `mc load`、`mc ps` 和 `mc pull` 输出中的 driver 信息。
- `POST /v1/chat/completions` 的聊天补全（支持 SSE）、`POST /v1/embeddings` 的 embedding 以及 `POST /v1/rerank` 的 rerank。
- `POST /v1/decisions`（别名 `POST /v1/systemone`）的 System One 判别，携带 `state` 与 `questions`（`noul`、`choice`、`score`）并返回 `answers`。
- 任务门控：模型必须声明所请求的任务，否则返回 HTTP 400；拉取和加载时，模型任务必须被引擎任务和协议支持。
- 按模型生效的 `max_in_flight` 限制适用于所有推理请求，在 chat、embedding、rerank 和 decision 之间共享，达到上限时返回 HTTP 429。
- 结构化任务仅通过 HTTP 使用；`mc run` 仍仅支持 chat。
- `/api/v1` 下的管理 API。

在鉴权实现前，拒绝绑定非回环地址。运行时支持 `openai-http`（`chat`、`embedding`、`rerank`）和 `systemone-http`（`decision`）；其他协议与任务暂不支持。当已保存的模型锁引用某个包时，拒绝删除该包。

## 用法

构建：

```sh
cargo build -p mc-cli
```

查看 CLI 帮助：

```sh
./target/debug/mc --help
```

环境变量：

- `MC_HOME`：服务的数据目录。
- `MC_SERVER`：CLI 客户端命令使用的管理服务基址（默认 `http://127.0.0.1:11434`）。

启动服务（默认 `127.0.0.1:11434`）：

```sh
./target/debug/mc serve [--host 127.0.0.1] [--port 11434] [--registry path/to/registry]
```

管理 Git registry 源：

```sh
./target/debug/mc source add example https://example.com/example/registry.git
./target/debug/mc source list
./target/debug/mc source update example
./target/debug/mc source remove example
```

对本地 registry 运行 lint（PATH 默认为当前目录）：

```sh
./target/debug/mc source lint path/to/registry
```

安装、查看和列出引擎包：

```sh
./target/debug/mc engine install llama.cpp --variant cpu
./target/debug/mc engine list
./target/debug/mc engine show llama.cpp
```

安装、列出和查看 driver 包：

```sh
./target/debug/mc driver install example-driver --version 1.0.0
./target/debug/mc driver list
./target/debug/mc driver show example-driver
```

管理已安装的包：

```sh
./target/debug/mc package list
./target/debug/mc package remove driver example-driver 1.0.0
```

管理模型（模型源使用 `hf://`、`ms://`、`https://` 或 `file:///` URI）：

```sh
./target/debug/mc pull example-model
./target/debug/mc pull example-model --dry-run
./target/debug/mc create -f path/to/model.toml
./target/debug/mc list
./target/debug/mc show example-model
./target/debug/mc rm example-model
```

运行和管理已加载的模型：

```sh
./target/debug/mc run example-model --prompt "hello"
./target/debug/mc load example-model
./target/debug/mc ps
./target/debug/mc unload example-model
```

在引擎定义中配置闲置卸载：

```toml
[lifecycle]
idle_timeout_secs = 300
```

HTTP API：

- `GET /healthz`, `GET /api/v1/status`
- `/api/v1/sources`：列出、添加、更新和删除 Git registry 源
- `/api/v1/engines`：列出、查看和安装引擎包
- `/api/v1/drivers`：列出、查看和安装 driver 包
- `/api/v1/packages`：列出和删除已安装的包
- `/api/v1/models`：列出、查看、创建、拉取（NDJSON 流）、加载、卸载和删除模型
- `GET /api/v1/ps`
- `POST /v1/chat/completions`（要求模型声明 `chat` 任务；`stream` 为 `true` 时使用 SSE）
- `POST /v1/embeddings`（要求模型声明 `embedding` 任务；转发至 `openai-http` 上游的 `/v1/embeddings`）
- `POST /v1/rerank`（要求模型声明 `rerank` 任务；转发至 `openai-http` 上游的 `/v1/rerank`）
- `POST /v1/decisions` 与 `POST /v1/systemone`（别名；要求模型声明 `decision` 任务；转发至 `systemone-http` 上游的 `/v1/systemone`）
- 模型未声明所请求任务时，推理请求返回 HTTP 400；达到模型的 `max_in_flight` 上限时返回 HTTP 429。

运行测试：

```sh
cargo test --workspace
```
