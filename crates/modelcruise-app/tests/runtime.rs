mod common;

use common::*;
use modelcruise_app::{AppError, Service, ServiceOptions};
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn runtime_methods_report_missing_models() {
    let temp = tempdir().unwrap();
    let service = Service::open(ServiceOptions {
        home: Some(temp.path().join("home")),
        ..Default::default()
    })
    .unwrap();
    assert!(service.ps().await.is_empty());
    assert!(matches!(
        service.load_model("missing").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.load_model("Bad").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.unload_model("missing").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.unload_model("Bad").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.chat("Bad", json!({"model": "Bad"})).await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.chat("missing", json!({"model": "missing"})).await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.tts("missing", json!({"model": "missing"})).await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service
            .asr("missing", "multipart/form-data; boundary=x", b"body")
            .await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service
            .asr("Bad", "multipart/form-data; boundary=x", b"body")
            .await,
        Err(AppError::NotFound(_))
    ));
    service.shutdown().await;
}

#[tokio::test]
async fn load_model_rejects_corrupted_blob() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    write_registry_manifest(&registry, "fixtures");
    write_engine(
        &registry,
        "llama.cpp",
        &engine_toml("llama.cpp", "Local llama.cpp engine"),
    );
    let engine_digest_hex = sha256_hex(b"engine-binary");
    let engine_package_digest = format!("sha256:{engine_digest_hex}");
    preseed_engine(
        &home,
        "llama-cpp-cpu",
        "0.1.0",
        "cpu",
        &[("llama.cpp", "b5140")],
        "bin/llama-server",
        &engine_digest_hex,
    );
    let blob_sha = install_model_fixture(
        &home,
        "tiny-chat",
        &ModelInstallSpec {
            engine: "llama.cpp",
            engine_version: "b5140",
            package_name: "llama-cpp-cpu",
            package_version: "0.1.0",
            package_digest: &engine_package_digest,
            driver: None,
            file_name: "model.gguf",
            file_bytes: b"original-model-weights",
        },
    );
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    let corrupted = b"corrupted-model-weights";
    write_file(
        &home.join("blobs").join("sha256").join(&blob_sha),
        corrupted,
    );
    let actual = sha256_hex(corrupted);
    match service.load_model("tiny-chat").await {
        Err(AppError::Conflict(message)) => {
            assert!(message.contains("failed blob verification"), "{message}");
            assert!(message.contains("expected sha256"), "{message}");
            assert!(message.contains(&blob_sha), "{message}");
            assert!(message.contains(&actual), "{message}");
            assert!(message.contains("model.gguf"), "{message}");
        }
        other => panic!("expected load conflict, got {other:?}"),
    }
    service.shutdown().await;
}
