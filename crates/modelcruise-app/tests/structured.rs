mod common;

use std::path::Path;

use common::*;
use modelcruise_app::{AppError, DefinitionMode, InferenceResponse, Service, ServiceOptions};
use serde_json::json;
use tempfile::tempdir;

fn tasks_toml(tasks: &[&str]) -> String {
    tasks
        .iter()
        .map(|task| format!("\"{task}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn engine_with_tasks(name: &str, tasks: &[&str], protocol: &str) -> String {
    let list = tasks_toml(tasks);
    format!(
        "schema = 1\nname = \"{name}\"\ndescription = \"Task engine\"\ntasks = [{list}]\nprotocol = \"{protocol}\"\nversion_scheme = \"llama-build\"\n\n[exec]\ncommand = [\"bin/server\"]\n"
    )
}

fn systemone_engine_toml() -> String {
    "schema = 1\nname = \"systemone\"\ndescription = \"System One engine\"\ntasks = [\"decision\"]\nprotocol = \"systemone-http\"\nversion_scheme = \"llama-build\"\n\n[driver]\nname = \"sys-driver\"\nversion = \">=0.1.0\"\n\n[exec]\ncommand = [\"bin/systemone\"]\n".to_string()
}

fn task_model_toml(name: &str, tasks: &[&str], engine: &str, source_block: &str) -> String {
    let list = tasks_toml(tasks);
    format!(
        "schema = 1\nname = \"{name}\"\ndescription = \"Task model\"\ntasks = [{list}]\n\n[engine]\nname = \"{engine}\"\n\n{source_block}"
    )
}

async fn expect_pull_conflict(service: &Service, name: &str) -> String {
    match service.pull_dry_run(name, DefinitionMode::Catalog).await {
        Ok(_) => panic!("expected dry-run conflict for {name}"),
        Err(error) => {
            assert!(
                matches!(&error, AppError::Conflict(_)),
                "unexpected dry-run error for {name}: {error}"
            );
            error.to_string()
        }
    }
}

async fn expect_stream_conflict(service: &Service, name: &str) -> String {
    match service.pull_stream(name, DefinitionMode::Catalog).await {
        Ok(_) => panic!("expected pull conflict for {name}"),
        Err(error) => {
            assert!(
                matches!(&error, AppError::Conflict(_)),
                "unexpected pull error for {name}: {error}"
            );
            error.to_string()
        }
    }
}

async fn expect_load_conflict(service: &Service, name: &str) -> String {
    match service.load_model(name).await {
        Ok(_) => panic!("expected load conflict for {name}"),
        Err(error) => {
            assert!(
                matches!(&error, AppError::Conflict(_)),
                "unexpected load error for {name}: {error}"
            );
            error.to_string()
        }
    }
}

fn expect_invalid(result: Result<InferenceResponse, AppError>, label: &str) -> String {
    match result {
        Ok(_) => panic!("expected invalid for {label}"),
        Err(error) => {
            assert!(
                matches!(&error, AppError::Invalid(_)),
                "unexpected error for {label}: {error}"
            );
            error.to_string()
        }
    }
}

fn expect_not_found(result: Result<InferenceResponse, AppError>, label: &str) -> String {
    match result {
        Ok(_) => panic!("expected not found for {label}"),
        Err(error) => {
            assert!(
                matches!(&error, AppError::NotFound(_)),
                "unexpected error for {label}: {error}"
            );
            error.to_string()
        }
    }
}

fn write_task_load_model(
    home: &Path,
    name: &str,
    tasks: &[&str],
    engine: &str,
    package_digest: &str,
) {
    install_model_fixture(
        home,
        name,
        &ModelInstallSpec {
            engine,
            engine_version: "b100",
            package_name: "engine-pkg",
            package_version: "0.1.0",
            package_digest,
            driver: None,
            file_name: "model.gguf",
            file_bytes: b"task-load-weights",
        },
    );
    let text = task_model_toml(
        name,
        tasks,
        engine,
        "[source]\nuri = \"file:///data/models/example.gguf\"\n",
    );
    write_file(
        &home.join("models").join(name).join("model.toml"),
        text.as_bytes(),
    );
}

#[tokio::test]
async fn pull_rejects_task_and_protocol_mismatches() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    write_registry_manifest(&registry, "fixtures");
    write_engine(
        &registry,
        "chat-only",
        &engine_with_tasks("chat-only", &["chat"], "openai-http"),
    );
    write_engine(
        &registry,
        "openai-decision",
        &engine_with_tasks("openai-decision", &["decision"], "openai-http"),
    );
    write_engine(
        &registry,
        "systemone-chat",
        &engine_with_tasks(
            "systemone-chat",
            &["chat", "decision", "tts", "asr"],
            "systemone-http",
        ),
    );
    write_engine(
        &registry,
        "embed-engine",
        &engine_with_tasks("embed-engine", &["chat", "embedding"], "openai-http"),
    );
    write_engine(
        &registry,
        "speech-engine",
        &engine_with_tasks("speech-engine", &["tts", "asr"], "openai-http"),
    );
    write_package(
        &registry,
        "engine",
        "chat-pkg",
        "0.1.0",
        &package_toml(
            "chat-pkg",
            "0.1.0",
            "cpu",
            "chat-only",
            "b100",
            "artifacts/unused.tar.gz",
        ),
    );
    write_package(
        &registry,
        "engine",
        "decision-pkg",
        "0.1.0",
        &package_toml(
            "decision-pkg",
            "0.1.0",
            "cpu",
            "openai-decision",
            "b100",
            "artifacts/unused.tar.gz",
        ),
    );
    write_package(
        &registry,
        "engine",
        "systemone-pkg",
        "0.2.0",
        &package_toml(
            "systemone-pkg",
            "0.2.0",
            "cpu",
            "systemone-chat",
            "b100",
            "artifacts/unused.tar.gz",
        ),
    );
    write_package(
        &registry,
        "engine",
        "embed-pkg",
        "0.1.0",
        &package_toml(
            "embed-pkg",
            "0.1.0",
            "cpu",
            "embed-engine",
            "b100",
            "artifacts/unused.tar.gz",
        ),
    );
    write_package(
        &registry,
        "engine",
        "speech-pkg",
        "0.1.0",
        &package_toml(
            "speech-pkg",
            "0.1.0",
            "cpu",
            "speech-engine",
            "b100",
            "artifacts/unused.tar.gz",
        ),
    );
    let weights = base.join("weights.gguf");
    write_file(&weights, b"task-weights");
    let source = file_source_block(&weights);
    write_model(
        &registry,
        "pull-embed-chat-only",
        &task_model_toml("pull-embed-chat-only", &["embedding"], "chat-only", &source),
    );
    write_model(
        &registry,
        "pull-decision-openai",
        &task_model_toml(
            "pull-decision-openai",
            &["decision"],
            "openai-decision",
            &source,
        ),
    );
    write_model(
        &registry,
        "pull-chat-systemone",
        &task_model_toml("pull-chat-systemone", &["chat"], "systemone-chat", &source),
    );
    write_model(
        &registry,
        "pull-tts-systemone",
        &task_model_toml("pull-tts-systemone", &["tts"], "systemone-chat", &source),
    );
    write_model(
        &registry,
        "pull-asr-chat-only",
        &task_model_toml("pull-asr-chat-only", &["asr"], "chat-only", &source),
    );
    write_model(
        &registry,
        "pull-valid-tts",
        &task_model_toml("pull-valid-tts", &["tts"], "speech-engine", &source),
    );
    write_model(
        &registry,
        "pull-valid-asr",
        &task_model_toml("pull-valid-asr", &["asr"], "speech-engine", &source),
    );
    write_model(
        &registry,
        "pull-valid-embed",
        &task_model_toml("pull-valid-embed", &["embedding"], "embed-engine", &source),
    );
    let service = Service::open(ServiceOptions {
        home: Some(home),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    let message = expect_pull_conflict(&service, "pull-embed-chat-only").await;
    assert!(message.contains(
        "model `pull-embed-chat-only` task `embedding` is not supported by engine `chat-only`"
    ));
    let stream_message = expect_stream_conflict(&service, "pull-embed-chat-only").await;
    assert!(stream_message.contains("task `embedding` is not supported by engine `chat-only`"));

    let message = expect_pull_conflict(&service, "pull-decision-openai").await;
    assert!(message.contains(
        "engine `openai-decision` protocol `openai-http` does not support task `decision`"
    ));
    let stream_message = expect_stream_conflict(&service, "pull-decision-openai").await;
    assert!(stream_message.contains("protocol `openai-http` does not support task `decision`"));

    let message = expect_pull_conflict(&service, "pull-chat-systemone").await;
    assert!(message.contains(
        "engine `systemone-chat` protocol `systemone-http` does not support task `chat`"
    ));
    let stream_message = expect_stream_conflict(&service, "pull-chat-systemone").await;
    assert!(stream_message.contains("protocol `systemone-http` does not support task `chat`"));

    let message = expect_pull_conflict(&service, "pull-tts-systemone").await;
    assert!(
        message.contains(
            "engine `systemone-chat` protocol `systemone-http` does not support task `tts`"
        )
    );
    let stream_message = expect_stream_conflict(&service, "pull-tts-systemone").await;
    assert!(stream_message.contains("protocol `systemone-http` does not support task `tts`"));

    let message = expect_pull_conflict(&service, "pull-asr-chat-only").await;
    assert!(
        message.contains(
            "model `pull-asr-chat-only` task `asr` is not supported by engine `chat-only`"
        )
    );

    let plan = service
        .pull_dry_run("pull-valid-embed", DefinitionMode::Catalog)
        .await
        .unwrap();
    assert_eq!(plan.model, "pull-valid-embed");
    assert_eq!(plan.engine.engine, "embed-engine");
    assert_eq!(plan.engine.package, "embed-pkg");
    assert_eq!(plan.engine.variant, "cpu");

    for name in ["pull-valid-tts", "pull-valid-asr"] {
        let plan = service
            .pull_dry_run(name, DefinitionMode::Catalog)
            .await
            .unwrap();
        assert_eq!(plan.model, name);
        assert_eq!(plan.engine.engine, "speech-engine");
        assert_eq!(plan.engine.package, "speech-pkg");
        assert_eq!(plan.engine.variant, "cpu");
    }
}

#[tokio::test]
async fn load_rejects_task_and_protocol_mismatches() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    write_registry_manifest(&registry, "fixtures");
    write_engine(
        &registry,
        "chat-only",
        &engine_with_tasks("chat-only", &["chat"], "openai-http"),
    );
    write_engine(
        &registry,
        "openai-decision",
        &engine_with_tasks("openai-decision", &["decision"], "openai-http"),
    );
    write_engine(
        &registry,
        "systemone-chat",
        &engine_with_tasks(
            "systemone-chat",
            &["chat", "decision", "tts", "asr"],
            "systemone-http",
        ),
    );
    write_engine(
        &registry,
        "comfy",
        &engine_with_tasks(
            "comfy",
            &["chat", "image_generation", "video_generation", "tts", "asr"],
            "comfyui-http",
        ),
    );
    write_engine(
        &registry,
        "openai-media",
        &engine_with_tasks(
            "openai-media",
            &["image_generation", "video_generation"],
            "openai-http",
        ),
    );
    write_engine(
        &registry,
        "sdcpp",
        &engine_with_tasks(
            "sdcpp",
            &["chat", "image_generation", "video_generation"],
            "sdcpp-http",
        ),
    );
    let engine_digest_hex = sha256_hex(b"task-engine-package");
    preseed_engine(
        &home,
        "engine-pkg",
        "0.1.0",
        "cpu",
        &[("chat-only", "b100")],
        "bin/llama-server",
        &engine_digest_hex,
    );
    let package_digest = format!("sha256:{engine_digest_hex}");
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    write_task_load_model(
        &home,
        "model-task-missing",
        &["embedding"],
        "chat-only",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-task-missing").await;
    assert!(message.contains(
        "model `model-task-missing` task `embedding` is not supported by engine `chat-only`"
    ));

    write_task_load_model(
        &home,
        "model-task-tts",
        &["tts"],
        "chat-only",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-task-tts").await;
    assert!(
        message
            .contains("model `model-task-tts` task `tts` is not supported by engine `chat-only`")
    );

    write_task_load_model(
        &home,
        "model-protocol-decision",
        &["decision"],
        "openai-decision",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-protocol-decision").await;
    assert!(message.contains(
        "engine `openai-decision` protocol `openai-http` does not support task `decision`"
    ));

    write_task_load_model(
        &home,
        "model-protocol-systemone",
        &["chat"],
        "systemone-chat",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-protocol-systemone").await;
    assert!(message.contains("protocol `systemone-http` does not support task `chat`"));

    write_task_load_model(
        &home,
        "model-protocol-systemone-tts",
        &["tts"],
        "systemone-chat",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-protocol-systemone-tts").await;
    assert!(message.contains("protocol `systemone-http` does not support task `tts`"));

    write_task_load_model(
        &home,
        "model-protocol-systemone-asr",
        &["asr"],
        "systemone-chat",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-protocol-systemone-asr").await;
    assert!(message.contains("protocol `systemone-http` does not support task `asr`"));

    write_task_load_model(
        &home,
        "model-protocol-comfy-chat",
        &["chat"],
        "comfy",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-protocol-comfy-chat").await;
    assert!(message.contains("protocol `comfyui-http` does not support task `chat`"));

    write_task_load_model(
        &home,
        "model-protocol-openai-video",
        &["video_generation"],
        "openai-media",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-protocol-openai-video").await;
    assert!(message.contains("protocol `openai-http` does not support task `video_generation`"));

    write_task_load_model(
        &home,
        "model-protocol-comfy-tts",
        &["tts"],
        "comfy",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-protocol-comfy-tts").await;
    assert!(message.contains("protocol `comfyui-http` does not support task `tts`"));

    write_task_load_model(
        &home,
        "model-protocol-comfy-asr",
        &["asr"],
        "comfy",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-protocol-comfy-asr").await;
    assert!(message.contains("protocol `comfyui-http` does not support task `asr`"));

    write_task_load_model(
        &home,
        "model-protocol-sdcpp-chat",
        &["chat"],
        "sdcpp",
        &package_digest,
    );
    let message = expect_load_conflict(&service, "model-protocol-sdcpp-chat").await;
    assert!(message.contains("protocol `sdcpp-http` does not support task `chat`"));
}

#[tokio::test]
async fn inference_methods_require_model_task() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        ..Default::default()
    })
    .unwrap();
    let source = "[source]\nuri = \"file:///data/models/example.gguf\"\n";
    write_file(
        &home.join("models/chat-model/model.toml"),
        task_model_toml("chat-model", &["chat"], "llama.cpp", source).as_bytes(),
    );
    write_file(
        &home.join("models/embedding-model/model.toml"),
        task_model_toml("embedding-model", &["embedding"], "llama.cpp", source).as_bytes(),
    );
    write_file(
        &home.join("models/audio-model/model.toml"),
        task_model_toml("audio-model", &["tts", "asr"], "llama.cpp", source).as_bytes(),
    );

    let body = json!({"model": "chat-model"});
    let message = expect_invalid(
        service.embed("chat-model", body.clone()).await,
        "embed chat-model",
    );
    assert_eq!(
        message,
        "model `chat-model` does not support task `embedding`"
    );
    let message = expect_invalid(
        service.rerank("chat-model", body.clone()).await,
        "rerank chat-model",
    );
    assert_eq!(message, "model `chat-model` does not support task `rerank`");
    let message = expect_invalid(
        service.decide("chat-model", body.clone()).await,
        "decide chat-model",
    );
    assert_eq!(
        message,
        "model `chat-model` does not support task `decision`"
    );
    let message = expect_invalid(
        service.tts("chat-model", body.clone()).await,
        "tts chat-model",
    );
    assert_eq!(message, "model `chat-model` does not support task `tts`");
    let message = expect_invalid(
        service
            .asr("chat-model", "multipart/form-data; boundary=x", b"body")
            .await,
        "asr chat-model",
    );
    assert_eq!(message, "model `chat-model` does not support task `asr`");
    let message = expect_invalid(
        service.image("chat-model", body.clone()).await,
        "image chat-model",
    );
    assert_eq!(
        message,
        "model `chat-model` does not support task `image_generation`"
    );
    let message = expect_invalid(
        service.chat("audio-model", body.clone()).await,
        "chat audio-model",
    );
    assert_eq!(message, "model `audio-model` does not support task `chat`");

    let message = expect_invalid(
        service.chat("embedding-model", body.clone()).await,
        "chat embedding-model",
    );
    assert_eq!(
        message,
        "model `embedding-model` does not support task `chat`"
    );

    let message = expect_not_found(
        service.chat("chat-model", body.clone()).await,
        "chat chat-model",
    );
    assert!(message.contains("model `chat-model` is not installed"));
    let message = expect_not_found(
        service.embed("embedding-model", body.clone()).await,
        "embed embedding-model",
    );
    assert!(message.contains("model `embedding-model` is not installed"));
    let message = expect_not_found(
        service.tts("audio-model", body.clone()).await,
        "tts audio-model",
    );
    assert!(message.contains("model `audio-model` is not installed"));
    let message = expect_not_found(
        service
            .asr("audio-model", "multipart/form-data; boundary=x", b"body")
            .await,
        "asr audio-model",
    );
    assert!(message.contains("model `audio-model` is not installed"));
    let message = expect_not_found(
        service.tts("missing-model", body.clone()).await,
        "tts missing-model",
    );
    assert!(message.contains("model `missing-model` is not installed"));
    let message = expect_not_found(
        service
            .asr("missing-model", "multipart/form-data; boundary=x", b"body")
            .await,
        "asr missing-model",
    );
    assert!(message.contains("model `missing-model` is not installed"));
    let message = expect_not_found(
        service.embed("missing-model", body.clone()).await,
        "embed missing-model",
    );
    assert!(message.contains("model `missing-model` is not installed"));
    let message = expect_not_found(
        service.decide("missing-model", body.clone()).await,
        "decide missing-model",
    );
    assert!(message.contains("model `missing-model` is not installed"));
    let message = expect_not_found(service.embed("Bad", body.clone()).await, "embed Bad");
    assert_eq!(message, "model `Bad` not found");
    let message = expect_not_found(service.chat("Bad", body.clone()).await, "chat Bad");
    assert_eq!(message, "model `Bad` not found");
    let message = expect_not_found(service.tts("Bad", body.clone()).await, "tts Bad");
    assert_eq!(message, "model `Bad` not found");
    let message = expect_not_found(
        service
            .asr("Bad", "multipart/form-data; boundary=x", b"body")
            .await,
        "asr Bad",
    );
    assert_eq!(message, "model `Bad` not found");
    let message = expect_not_found(
        service.rerank("missing-model", body).await,
        "rerank missing-model",
    );
    assert!(message.contains("model `missing-model` is not installed"));
}

#[tokio::test]
async fn systemone_driver_protocol_checks() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    write_registry_manifest(&registry, "fixtures");
    write_engine(&registry, "systemone", &systemone_engine_toml());
    let engine_digest_hex = sha256_hex(b"systemone-engine-package");
    preseed_engine(
        &home,
        "engine-pkg",
        "0.1.0",
        "cpu",
        &[("systemone", "b100")],
        "bin/llama-server",
        &engine_digest_hex,
    );
    let engine_package_digest = format!("sha256:{engine_digest_hex}");
    let sys_digest_hex = sha256_hex(b"sys-driver-0.2.0");
    let bad_digest_hex = sha256_hex(b"sys-driver-0.3.0");
    preseed_driver(
        &home,
        &PreseedDriver {
            name: "sys-driver",
            version: "0.2.0",
            protocol: Some("systemone-http"),
            wraps: &[("systemone", ">=b0")],
            entrypoint: "bin/driver",
            digest_hex: &sys_digest_hex,
            template_target: Some("driver.toml"),
            template_content: None,
        },
    );
    preseed_driver(
        &home,
        &PreseedDriver {
            name: "sys-driver",
            version: "0.3.0",
            protocol: Some("openai-http"),
            wraps: &[("systemone", ">=b0")],
            entrypoint: "bin/driver",
            digest_hex: &bad_digest_hex,
            template_target: None,
            template_content: None,
        },
    );
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();
    let lock_sys = format!("sha256:{sys_digest_hex}");
    let lock_bad = format!("sha256:{bad_digest_hex}");
    install_model_fixture(
        &home,
        "sys-driver-template",
        &ModelInstallSpec {
            engine: "systemone",
            engine_version: "b100",
            package_name: "engine-pkg",
            package_version: "0.1.0",
            package_digest: &engine_package_digest,
            driver: Some(("sys-driver", "0.2.0", &lock_sys)),
            file_name: "model.gguf",
            file_bytes: b"systemone-driver-weights",
        },
    );
    write_file(
        &home.join("models/sys-driver-template/model.toml"),
        task_model_toml(
            "sys-driver-template",
            &["decision"],
            "systemone",
            "[source]\nuri = \"file:///data/models/example.gguf\"\n",
        )
        .as_bytes(),
    );
    install_model_fixture(
        &home,
        "sys-driver-mismatch",
        &ModelInstallSpec {
            engine: "systemone",
            engine_version: "b100",
            package_name: "engine-pkg",
            package_version: "0.1.0",
            package_digest: &engine_package_digest,
            driver: Some(("sys-driver", "0.3.0", &lock_bad)),
            file_name: "model.gguf",
            file_bytes: b"systemone-driver-weights",
        },
    );
    write_file(
        &home.join("models/sys-driver-mismatch/model.toml"),
        task_model_toml(
            "sys-driver-mismatch",
            &["decision"],
            "systemone",
            "[source]\nuri = \"file:///data/models/example.gguf\"\n",
        )
        .as_bytes(),
    );

    let message = expect_load_conflict(&service, "sys-driver-template").await;
    assert!(message.contains("config template is not readable"));
    assert!(!message.contains("protocol does not match"));

    let message = expect_load_conflict(&service, "sys-driver-mismatch").await;
    assert!(
        message.contains("protocol does not match engine `systemone` protocol `systemone-http`")
    );
}
