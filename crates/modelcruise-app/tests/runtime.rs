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
