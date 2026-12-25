# ModelCruise

ModelCruise 是用 Rust、axum 和 tokio 编写的多引擎模型运行时。模型、引擎和包的定义均使用 TOML。

## 状态

M1 竖切阶段。当前仅具备以下能力：

- 统一的模型源 URI：`hf://`、`ms://`、`https://` 和 `file:///`。
- Git registry 源。
- 引擎包的安装与列表。
- 模型拉取（含锁定）、列表、查看、创建与删除。
- llama.cpp 引擎运行时（load、unload、ps、run）与带 SSE 的聊天补全。
- `/api/v1` 下的管理 API。

在鉴权实现前，拒绝绑定非回环地址。driver 包暂不可安装。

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

安装和列出引擎包：

```sh
./target/debug/mc engine install llama.cpp --variant cpu
./target/debug/mc engine list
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

HTTP API：

- `GET /healthz`, `GET /api/v1/status`
- `/api/v1/sources`：列出、添加、更新和删除 Git registry 源
- `/api/v1/engines`：列出、查看和安装引擎包
- `/api/v1/models`：列出、查看、创建、拉取（NDJSON 流）、加载、卸载和删除模型
- `GET /api/v1/ps`
- `POST /v1/chat/completions`（`stream` 为 `true` 时使用 SSE）

运行测试：

```sh
cargo test --workspace
```
