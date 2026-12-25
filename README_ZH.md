# ModelCruise

ModelCruise 是用 Rust、axum 和 tokio 编写的多引擎模型运行时。模型、引擎和包的定义均使用 TOML。

## 状态

初始开发阶段（M0 地基）。当前仅具备以下能力：

- Rust workspace，以及针对 `model.toml`、`engine.toml`、`package.toml`、`registry.toml`、`sources.toml` 和模型锁类型的严格 TOML 配置 schema 与解析器。
- 通过 `mc source lint [PATH] [--json]` 对本地 registry 进行离线 lint。
- 通过 `mc serve [--host <IP>] [--port <PORT>]`（默认 `127.0.0.1:11434`）提供最小 HTTP 服务，暴露 `GET /healthz` 和 `GET /api/v1/status`。在鉴权实现前，拒绝绑定非回环地址。

## 用法

构建：

```sh
cargo build -p mc-cli
```

查看 CLI 帮助：

```sh
./target/debug/mc --help
```

对本地 registry 运行 lint（PATH 默认为当前目录）：

```sh
./target/debug/mc source lint <PATH>
./target/debug/mc source lint <PATH> --json
```

启动 HTTP 服务：

```sh
./target/debug/mc serve [--host 127.0.0.1] [--port 11434]
```

运行测试：

```sh
cargo test --workspace
```
