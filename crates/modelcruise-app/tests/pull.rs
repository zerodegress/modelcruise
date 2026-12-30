mod common;

use std::fs;

use common::*;
use modelcruise_app::{AppError, DefinitionMode, Service, ServiceOptions};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::sync::mpsc;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn collect_lines(receiver: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut lines = Vec::new();
    while let Some(line) = receiver.recv().await {
        lines.push(serde_json::from_str(&line).expect("parse ndjson line"));
    }
    lines
}

fn setup_engine(registry: &std::path::Path) {
    write_registry_manifest(registry, "fixtures");
    write_engine(
        registry,
        "llama.cpp",
        &engine_toml("llama.cpp", "Local llama.cpp engine"),
    );
    write_package(
        registry,
        "engine",
        "llama-cpp-cpu",
        "0.1.0",
        &package_toml(
            "llama-cpp-cpu",
            "0.1.0",
            "cpu",
            "llama.cpp",
            "b5140",
            "artifacts/unused.tar.gz",
        ),
    );
}

fn preseed_standard_engine(home: &std::path::Path) -> String {
    let digest = sha256_hex(b"engine-binary");
    preseed_engine(
        home,
        "llama-cpp-cpu",
        "0.1.0",
        "cpu",
        &[("llama.cpp", "b5140")],
        "bin/llama-server",
        &digest,
    );
    digest
}

#[tokio::test]
async fn pull_file_source_writes_definition_lock_and_blobs() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    setup_engine(&registry);
    let weights = base.join("model-file.gguf");
    let weights_bytes: &[u8] = b"file-model-weights";
    write_file(&weights, weights_bytes);
    let model_text = model_toml(
        "file-model",
        "File model",
        "llama.cpp",
        Some(">=b3000, <b99999"),
        &file_source_block(&weights),
    );
    write_model(&registry, "file-model", &model_text);
    let engine_digest = preseed_standard_engine(&home);
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    let mut receiver = service
        .pull_stream("file-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    let lines = collect_lines(&mut receiver).await;
    let size = weights_bytes.len() as u64;
    let weights_sha = sha256_hex(weights_bytes);
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0],
        json!({"event": "file_start", "path": "model-file.gguf", "size": size, "sha256": null})
    );
    assert_eq!(
        lines[1],
        json!({"event": "file_done", "path": "model-file.gguf", "sha256": weights_sha, "size": size, "reused": false})
    );
    assert_eq!(
        lines[2],
        json!({
            "event": "complete",
            "model": "file-model",
            "engine": "llama.cpp",
            "engine_version": "b5140",
            "variant": "cpu",
            "package": "llama-cpp-cpu",
            "package_version": "0.1.0",
        })
    );

    let model_dir = home.join("models").join("file-model");
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        model_text.as_bytes()
    );
    let lock: Value =
        serde_json::from_slice(&fs::read(model_dir.join("model.lock.json")).unwrap()).unwrap();
    let expected_lock = json!({
        "schema": 1,
        "model": "file-model",
        "definition": {
            "source": "local",
            "commit": null,
            "digest": format!("sha256:{}", sha256_hex(model_text.as_bytes())),
        },
        "model_sources": [{
            "source": {
                "uri": file_uri(&weights),
                "revision": null,
                "include": [],
                "exclude": [],
                "sha256": null,
            },
            "revision": null,
            "files": [{
                "path": "model-file.gguf",
                "digest": format!("sha256:{weights_sha}"),
                "size": size,
            }],
        }],
        "engine": {
            "engine": "llama.cpp",
            "engine_version": "b5140",
            "variant": "cpu",
            "package": {
                "name": "llama-cpp-cpu",
                "version": "0.1.0",
                "digest": format!("sha256:{engine_digest}"),
            },
            "driver": null,
        },
    });
    assert_eq!(lock, expected_lock);
    let blob = home.join("blobs").join("sha256").join(&weights_sha);
    assert_eq!(fs::read(&blob).unwrap().as_slice(), weights_bytes);

    let summaries = service.list_models().unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        serde_json::to_value(&summaries[0]).unwrap(),
        json!({
            "name": "file-model",
            "engine": "llama.cpp",
            "engine_version": "b5140",
            "variant": "cpu",
            "package": "llama-cpp-cpu",
            "package_version": "0.1.0",
        })
    );

    let detail = service.show_model("file-model").await.unwrap();
    assert!(detail.installed);
    assert_eq!(detail.definition.name, "file-model");
    let detail_json = serde_json::to_value(&detail).unwrap();
    assert_eq!(detail_json.as_object().unwrap().len(), 4);
    assert_eq!(detail_json["name"], "file-model");
    assert_eq!(detail_json["installed"], Value::Bool(true));
    assert_eq!(detail_json["lock"], expected_lock);

    assert_eq!(service.delete_model("file-model").unwrap(), "file-model");
    assert!(!model_dir.exists());
    assert!(service.list_models().unwrap().is_empty());
    let after = service.show_model("file-model").await.unwrap();
    assert!(!after.installed);
    assert!(after.lock.is_none());
}

#[tokio::test]
async fn pull_hf_source_streams_progress_and_records_commit() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    setup_engine(&registry);
    let hf_source =
        "[source]\nuri = \"hf://example/model\"\nrevision = \"main\"\ninclude = [\"*.gguf\"]\n";
    let model_text = model_toml("hf-model", "HF model", "llama.cpp", None, hf_source);
    write_model(&registry, "hf-model", &model_text);
    preseed_standard_engine(&home);
    let weights: &[u8] = b"hf-model-weights-payload";
    let weights_sha = sha256_hex(weights);
    let size = weights.len() as u64;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/models/example/model/revision/main"))
        .and(query_param("blobs", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sha": "commit123abc",
            "siblings": [{
                "rfilename": "model.gguf",
                "size": size,
                "lfs": { "sha256": weights_sha },
            }],
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/example/model/resolve/commit123abc/model.gguf"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(weights.to_vec()))
        .mount(&server)
        .await;
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        hf_endpoint: Some(server.uri()),
        modelscope_endpoint: None,
    })
    .unwrap();

    let mut receiver = service
        .pull_stream("hf-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    let lines = collect_lines(&mut receiver).await;
    assert!(lines.len() >= 4);
    assert_eq!(
        lines[0],
        json!({
            "event": "file_start",
            "path": "model.gguf",
            "size": size,
            "sha256": weights_sha,
        })
    );
    let complete = lines.last().unwrap();
    assert_eq!(
        complete,
        &json!({
            "event": "complete",
            "model": "hf-model",
            "engine": "llama.cpp",
            "engine_version": "b5140",
            "variant": "cpu",
            "package": "llama-cpp-cpu",
            "package_version": "0.1.0",
        })
    );
    let progress_indices: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line["event"] == "progress")
        .map(|(index, _)| index)
        .collect();
    assert!(!progress_indices.is_empty());
    for index in &progress_indices {
        let line = &lines[*index];
        assert_eq!(line["path"], "model.gguf");
        assert_eq!(line["total"].as_u64(), Some(size));
    }
    let last_progress = &lines[*progress_indices.last().unwrap()];
    assert_eq!(last_progress["downloaded"].as_u64(), Some(size));
    let done_index = lines
        .iter()
        .position(|line| line["event"] == "file_done")
        .unwrap();
    assert_eq!(lines[done_index]["path"], "model.gguf");
    assert_eq!(lines[done_index]["sha256"], weights_sha);
    assert_eq!(lines[done_index]["size"].as_u64(), Some(size));
    assert_eq!(lines[done_index]["reused"], Value::Bool(false));
    assert!(done_index > *progress_indices.last().unwrap());
    assert!(done_index < lines.len() - 1);
    assert!(lines.iter().all(|line| line["event"] != "error"));

    let model_dir = home.join("models").join("hf-model");
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        model_text.as_bytes()
    );
    let lock: Value =
        serde_json::from_slice(&fs::read(model_dir.join("model.lock.json")).unwrap()).unwrap();
    assert_eq!(
        lock["definition"],
        json!({
            "source": "local",
            "commit": null,
            "digest": format!("sha256:{}", sha256_hex(model_text.as_bytes())),
        })
    );
    assert_eq!(lock["model_sources"][0]["revision"], "commit123abc");
    assert_eq!(
        lock["model_sources"][0]["source"]["uri"],
        "hf://example/model"
    );
    assert_eq!(
        lock["model_sources"][0]["files"],
        json!([{
            "path": "model.gguf",
            "digest": format!("sha256:{weights_sha}"),
            "size": size,
        }])
    );
    assert_eq!(lock["engine"]["engine"], "llama.cpp");
    assert_eq!(lock["engine"]["engine_version"], "b5140");
    let blob = home.join("blobs").join("sha256").join(&weights_sha);
    assert_eq!(fs::read(&blob).unwrap().as_slice(), weights);
}

#[tokio::test]
async fn pull_requires_installed_engine() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    setup_engine(&registry);
    let weights = base.join("weights.gguf");
    write_file(&weights, b"weights");
    let model_text = model_toml(
        "file-model",
        "File model",
        "llama.cpp",
        None,
        &file_source_block(&weights),
    );
    write_model(&registry, "file-model", &model_text);
    let ghost_text = model_toml(
        "ghost-model",
        "Ghost model",
        "missing-engine",
        None,
        &file_source_block(&weights),
    );
    write_model(&registry, "ghost-model", &ghost_text);
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    let error = match service
        .pull_stream("file-model", DefinitionMode::Catalog)
        .await
    {
        Ok(_) => panic!("expected missing engine conflict"),
        Err(error) => error,
    };
    assert!(matches!(&error, AppError::Conflict(_)));
    assert!(error.to_string().contains("mc engine install llama.cpp"));
    assert!(!home.join("models").join("file-model").exists());
    assert!(!home.join("blobs").join("sha256").exists());

    let ghost = match service
        .pull_stream("ghost-model", DefinitionMode::Catalog)
        .await
    {
        Ok(_) => panic!("expected missing engine definition conflict"),
        Err(error) => error,
    };
    assert!(matches!(ghost, AppError::Conflict(_)));
    assert!(matches!(
        service
            .pull_dry_run("ghost-model", DefinitionMode::Catalog)
            .await,
        Err(AppError::Conflict(_))
    ));
}

#[tokio::test]
async fn pull_stored_mode_uses_local_provenance() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    setup_engine(&registry);
    preseed_standard_engine(&home);
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();
    let weights = base.join("stored.gguf");
    let weights_bytes: &[u8] = b"stored-model-weights";
    write_file(&weights, weights_bytes);
    let text = model_toml(
        "stored-model",
        "Stored",
        "llama.cpp",
        None,
        &file_source_block(&weights),
    );
    assert_eq!(service.create_model(&text).unwrap(), "stored-model");
    let model_dir = home.join("models").join("stored-model");

    let mut receiver = service
        .pull_stream("stored-model", DefinitionMode::Stored)
        .await
        .unwrap();
    let lines = collect_lines(&mut receiver).await;
    assert_eq!(lines.first().unwrap()["event"], "file_start");
    assert_eq!(lines.last().unwrap()["event"], "complete");
    assert_eq!(lines.last().unwrap()["model"], "stored-model");
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        text.as_bytes()
    );
    let lock: Value =
        serde_json::from_slice(&fs::read(model_dir.join("model.lock.json")).unwrap()).unwrap();
    assert_eq!(lock["model"], "stored-model");
    assert_eq!(
        lock["definition"],
        json!({
            "source": "local",
            "commit": null,
            "digest": format!("sha256:{}", sha256_hex(text.as_bytes())),
        })
    );
    assert_eq!(service.list_models().unwrap().len(), 1);

    assert!(matches!(
        service
            .pull_stream("missing-model", DefinitionMode::Stored)
            .await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service
            .pull_dry_run("missing-model", DefinitionMode::Stored)
            .await,
        Err(AppError::NotFound(_))
    ));

    write_file(
        &home.join("models").join("bad-stored").join("model.toml"),
        b"schema = 1\nname = \"bad-stored\"\n",
    );
    assert!(matches!(
        service
            .pull_stream("bad-stored", DefinitionMode::Stored)
            .await,
        Err(AppError::Invalid(_))
    ));
    assert!(matches!(
        service
            .pull_dry_run("bad-stored", DefinitionMode::Stored)
            .await,
        Err(AppError::Invalid(_))
    ));

    let mismatch = model_toml(
        "other-name",
        "Mismatch",
        "llama.cpp",
        None,
        &file_source_block(&weights),
    );
    write_file(
        &home.join("models").join("mismatch").join("model.toml"),
        mismatch.as_bytes(),
    );
    assert!(matches!(
        service
            .pull_stream("mismatch", DefinitionMode::Stored)
            .await,
        Err(AppError::Invalid(_))
    ));
}

#[tokio::test]
async fn dry_run_plans_without_writes_and_engine_is_optional() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    setup_engine(&registry);
    let weights = base.join("plan.gguf");
    let weights_bytes: &[u8] = b"plan-model-weights";
    write_file(&weights, weights_bytes);
    let model_text = model_toml(
        "file-model",
        "File model",
        "llama.cpp",
        None,
        &file_source_block(&weights),
    );
    write_model(&registry, "file-model", &model_text);
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    let plan = service
        .pull_dry_run("file-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&plan).unwrap(),
        json!({
            "model": "file-model",
            "revision": null,
            "files": [{
                "path": "plan.gguf",
                "size": weights_bytes.len(),
                "sha256": null,
            }],
            "engine": {
                "engine": "llama.cpp",
                "engine_version": "b5140",
                "variant": "cpu",
                "package": "llama-cpp-cpu",
                "package_version": "0.1.0",
                "installed": false,
            },
        })
    );
    assert!(!home.join("models").join("file-model").exists());
    assert!(!home.join("blobs").join("sha256").exists());
    assert_eq!(fs::read_dir(home.join("blobs")).unwrap().count(), 0);

    preseed_standard_engine(&home);
    let installed_plan = service
        .pull_dry_run("file-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    assert!(installed_plan.engine.installed);
    assert_eq!(installed_plan.engine.engine_version, "b5140");
    assert!(!home.join("models").join("file-model").exists());
    assert!(!home.join("blobs").join("sha256").exists());

    assert!(matches!(
        service.pull_dry_run("Bad", DefinitionMode::Catalog).await,
        Err(AppError::Invalid(_))
    ));
    assert!(matches!(
        service
            .pull_dry_run("missing", DefinitionMode::Catalog)
            .await,
        Err(AppError::NotFound(_))
    ));
}

#[tokio::test]
async fn pull_from_git_source_records_source_and_commit() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let repo = base.join("git-source");
    init_repo(&repo);
    write_registry_manifest(&repo, "community");
    write_engine(
        &repo,
        "llama.cpp",
        &engine_toml("llama.cpp", "Community llama.cpp engine"),
    );
    write_package(
        &repo,
        "engine",
        "llama-cpp-cpu",
        "0.1.0",
        &package_toml(
            "llama-cpp-cpu",
            "0.1.0",
            "cpu",
            "llama.cpp",
            "b5140",
            "artifacts/unused.tar.gz",
        ),
    );
    let weights = base.join("remote.gguf");
    let weights_bytes: &[u8] = b"remote-model-weights";
    write_file(&weights, weights_bytes);
    let model_text = model_toml(
        "remote-model",
        "Remote model",
        "llama.cpp",
        None,
        &file_source_block(&weights),
    );
    write_model(&repo, "remote-model", &model_text);
    let commit = commit_all(&repo, "initial");
    preseed_standard_engine(&home);
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: None,
        ..Default::default()
    })
    .unwrap();
    let added = service
        .add_source(source_entry("community", &repo))
        .await
        .unwrap();
    assert_eq!(added.commit.as_deref(), Some(commit.as_str()));

    let mut receiver = service
        .pull_stream("remote-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    let lines = collect_lines(&mut receiver).await;
    assert_eq!(lines.last().unwrap()["event"], "complete");
    assert_eq!(lines.last().unwrap()["model"], "remote-model");
    let model_dir = home.join("models").join("remote-model");
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        model_text.as_bytes()
    );
    let lock: Value =
        serde_json::from_slice(&fs::read(model_dir.join("model.lock.json")).unwrap()).unwrap();
    assert_eq!(lock["definition"]["source"], "community");
    assert_eq!(lock["definition"]["commit"], commit);
    assert_eq!(
        lock["definition"]["digest"],
        format!("sha256:{}", sha256_hex(model_text.as_bytes()))
    );
    assert_eq!(
        lock["model_sources"][0]["source"]["uri"],
        file_uri(&weights)
    );
    let blob = home
        .join("blobs")
        .join("sha256")
        .join(sha256_hex(weights_bytes));
    assert_eq!(fs::read(blob).unwrap().as_slice(), weights_bytes);
}

fn package_toml_with_digest(
    name: &str,
    version: &str,
    variant: &str,
    engine: &str,
    engine_version: &str,
    artifact: &str,
    sha256: &str,
) -> String {
    format!(
        "{}sha256 = \"{sha256}\"\n",
        package_toml(name, version, variant, engine, engine_version, artifact)
    )
}

#[tokio::test]
async fn pull_requires_matching_declared_engine_digest() {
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
    let declared_sha = sha256_hex(b"declared-engine-artifact");
    write_package(
        &registry,
        "engine",
        "llama-cpp-cpu",
        "0.1.0",
        &package_toml_with_digest(
            "llama-cpp-cpu",
            "0.1.0",
            "cpu",
            "llama.cpp",
            "b5140",
            "artifacts/unused.tar.gz",
            &declared_sha.to_ascii_uppercase(),
        ),
    );
    let weights = base.join("digest.gguf");
    write_file(&weights, b"digest-model-weights");
    write_model(
        &registry,
        "digest-model",
        &model_toml(
            "digest-model",
            "Digest model",
            "llama.cpp",
            None,
            &file_source_block(&weights),
        ),
    );
    let other_sha = sha256_hex(b"other-engine-artifact");
    preseed_engine(
        &home,
        "llama-cpp-cpu",
        "0.1.0",
        "cpu",
        &[("llama.cpp", "b5140")],
        "bin/llama-server",
        &other_sha,
    );
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    let plan = service
        .pull_dry_run("digest-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    assert!(!plan.engine.installed);
    let error = match service
        .pull_stream("digest-model", DefinitionMode::Catalog)
        .await
    {
        Ok(_) => panic!("expected digest mismatch conflict"),
        Err(error) => error,
    };
    assert!(matches!(&error, AppError::Conflict(_)));
    let message = error.to_string();
    assert!(message.contains(
        "installed engine package `llama-cpp-cpu` 0.1.0 digest does not match declared sha256"
    ));
    assert!(message.contains("mc engine install llama.cpp"));
    assert!(!home.join("models").join("digest-model").exists());

    fs::remove_dir_all(
        home.join("packages")
            .join("engine")
            .join("llama-cpp-cpu")
            .join("0.1.0"),
    )
    .unwrap();
    preseed_engine(
        &home,
        "llama-cpp-cpu",
        "0.1.0",
        "cpu",
        &[("llama.cpp", "b5140")],
        "bin/llama-server",
        &declared_sha,
    );
    let plan = service
        .pull_dry_run("digest-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    assert!(plan.engine.installed);
    let mut receiver = service
        .pull_stream("digest-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    let lines = collect_lines(&mut receiver).await;
    assert_eq!(lines.last().unwrap()["event"], "complete");
    let lock: Value = serde_json::from_slice(
        &fs::read(
            home.join("models")
                .join("digest-model")
                .join("model.lock.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        lock["engine"]["package"]["digest"],
        format!("sha256:{declared_sha}")
    );
}
