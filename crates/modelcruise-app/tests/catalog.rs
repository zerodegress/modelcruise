mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::*;
use modelcruise_app::{AppError, DefinitionMode, Service, ServiceOptions, SourceEntry};
use modelcruise_core::engine::DriverLifecycle;
use modelcruise_core::package::{PackageKind, Provide};
use serde_json::{Value, json};
use tempfile::tempdir;

#[tokio::test]
async fn catalog_merges_local_then_sources_with_first_wins() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let local_registry = base.join("local-registry");
    write_registry_manifest(&local_registry, "local");
    write_engine(
        &local_registry,
        "llama.cpp",
        &engine_toml("llama.cpp", "local engine"),
    );
    let shared_weights = base.join("shared.gguf");
    write_file(&shared_weights, b"shared-model-bytes");
    let source_block = file_source_block(&shared_weights);
    write_model(
        &local_registry,
        "shared",
        &model_toml("shared", "local model", "llama.cpp", None, &source_block),
    );
    write_package(
        &local_registry,
        "engine",
        "shared-pkg",
        "0.1.0",
        &package_toml(
            "shared-pkg",
            "0.1.0",
            "cpu",
            "llama.cpp",
            "b2000",
            "artifacts/unused.tar.gz",
        ),
    );

    let repo_a = base.join("repo-a");
    init_repo(&repo_a);
    write_registry_manifest(&repo_a, "remote a");
    write_engine(
        &repo_a,
        "llama.cpp",
        &engine_toml("llama.cpp", "remote a engine"),
    );
    write_engine(
        &repo_a,
        "remote-engine",
        &semver_engine_toml("remote-engine", "remote engine"),
    );
    write_model(
        &repo_a,
        "shared",
        &model_toml("shared", "remote a model", "llama.cpp", None, &source_block),
    );
    write_model(
        &repo_a,
        "ordered",
        &model_toml("ordered", "a model", "llama.cpp", None, &source_block),
    );
    write_model(
        &repo_a,
        "remote-only",
        &model_toml(
            "remote-only",
            "remote only model",
            "llama.cpp",
            None,
            &source_block,
        ),
    );
    write_package(
        &repo_a,
        "engine",
        "shared-pkg",
        "0.1.0",
        &package_toml(
            "shared-pkg",
            "0.1.0",
            "cpu",
            "llama.cpp",
            "b9000",
            "artifacts/remote-shared.tar.gz",
        ),
    );
    write_package(
        &repo_a,
        "engine",
        "remote-pkg",
        "0.1.0",
        &package_toml(
            "remote-pkg",
            "0.1.0",
            "cpu",
            "llama.cpp",
            "b1000",
            "artifacts/remote.tar.gz",
        ),
    );
    let commit_a = commit_all(&repo_a, "initial");

    let repo_b = base.join("repo-b");
    init_repo(&repo_b);
    write_registry_manifest(&repo_b, "remote b");
    write_model(
        &repo_b,
        "ordered",
        &model_toml("ordered", "b model", "llama.cpp", None, &source_block),
    );
    commit_all(&repo_b, "initial");

    let service = Service::open(ServiceOptions {
        home: Some(home),
        local_registry: Some(local_registry),
        ..Default::default()
    })
    .unwrap();
    let added_a = service
        .add_source(source_entry("source-a", &repo_a))
        .await
        .unwrap();
    assert_eq!(added_a.id, "source-a");
    assert!(added_a.cached);
    assert_eq!(added_a.commit.as_deref(), Some(commit_a.as_str()));
    let added_b = service
        .add_source(source_entry("source-b", &repo_b))
        .await
        .unwrap();
    assert!(added_b.cached);

    let shared = service.show_model("shared").await.unwrap();
    assert!(!shared.installed);
    assert!(shared.lock.is_none());
    assert_eq!(
        shared.definition.description.as_deref(),
        Some("local model")
    );

    let ordered = service.show_model("ordered").await.unwrap();
    assert_eq!(ordered.definition.description.as_deref(), Some("a model"));

    let remote_only = service.show_model("remote-only").await.unwrap();
    assert_eq!(
        remote_only.definition.description.as_deref(),
        Some("remote only model")
    );

    let local_engine = service.engine_detail("llama.cpp").await.unwrap();
    assert_eq!(
        local_engine.engine.description.as_deref(),
        Some("local engine")
    );
    assert!(local_engine.installed.is_empty());
    let remote_engine = service.engine_detail("remote-engine").await.unwrap();
    assert_eq!(
        remote_engine.engine.description.as_deref(),
        Some("remote engine")
    );

    let plan = service
        .pull_dry_run("shared", DefinitionMode::Catalog)
        .await
        .unwrap();
    assert_eq!(plan.model, "shared");
    assert_eq!(plan.engine.engine, "llama.cpp");
    assert_eq!(plan.engine.engine_version, "b2000");
    assert_eq!(plan.engine.variant, "cpu");
    assert_eq!(plan.engine.package, "shared-pkg");
    assert_eq!(plan.engine.package_version, "0.1.0");
    assert!(!plan.engine.installed);
    assert_eq!(plan.revision, None);
    assert_eq!(plan.files.len(), 1);
    assert_eq!(plan.files[0].path, "shared.gguf");

    assert!(matches!(
        service.show_model("missing").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.engine_detail("missing").await,
        Err(AppError::NotFound(_))
    ));
}

#[tokio::test]
async fn create_model_validates_writes_and_clears_lock() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        ..Default::default()
    })
    .unwrap();

    let invalid = "schema = 1\nname = \"Bad Name\"\n";
    assert!(matches!(
        service.create_model(invalid),
        Err(AppError::Invalid(_))
    ));
    assert_eq!(fs::read_dir(home.join("models")).unwrap().count(), 0);

    let bad_source = model_toml(
        "bad-source",
        "Bad source",
        "llama.cpp",
        None,
        "[source]\nuri = \"ftp://example/model\"\n",
    );
    assert!(matches!(
        service.create_model(&bad_source),
        Err(AppError::Invalid(_))
    ));
    assert_eq!(fs::read_dir(home.join("models")).unwrap().count(), 0);

    let source_block = file_source_block(std::path::Path::new("/data/models/example.gguf"));
    let text = model_toml(
        "created-model",
        "Created",
        "llama.cpp",
        Some(">=b3000"),
        &source_block,
    );
    assert_eq!(service.create_model(&text).unwrap(), "created-model");
    let model_dir = home.join("models").join("created-model");
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        text.as_bytes()
    );

    write_file(&model_dir.join("model.lock.json"), b"{}");
    assert!(matches!(service.list_models(), Err(AppError::Internal(_))));

    let updated = model_toml(
        "created-model",
        "Created again",
        "llama.cpp",
        None,
        &source_block,
    );
    assert_eq!(service.create_model(&updated).unwrap(), "created-model");
    assert!(!model_dir.join("model.lock.json").exists());
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        updated.as_bytes()
    );
    assert!(service.list_models().unwrap().is_empty());

    let detail = service.show_model("created-model").await.unwrap();
    assert!(!detail.installed);
    assert_eq!(detail.definition.name, "created-model");
    assert_eq!(
        detail.definition.description.as_deref(),
        Some("Created again")
    );
    assert!(detail.lock.is_none());

    assert!(matches!(
        service.show_model("Missing").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.show_model("missing").await,
        Err(AppError::NotFound(_))
    ));

    assert_eq!(
        service.delete_model("created-model").unwrap(),
        "created-model"
    );
    assert!(!model_dir.exists());
    assert!(matches!(
        service.show_model("created-model").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.delete_model("created-model"),
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.delete_model("Bad"),
        Err(AppError::NotFound(_))
    ));
}

#[tokio::test]
async fn engine_install_with_local_tar_gz_and_errors() {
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

    let engine_script: &[u8] = b"#!/bin/sh\necho engine\n";
    let readme: &[u8] = b"hello";
    let artifact = registry
        .join("artifacts")
        .join("llama-cpp-cpu-0.1.0.tar.gz");
    build_tar_gz(
        &artifact,
        &[
            ("bin/llama-server", engine_script, 0o755),
            ("share/readme.txt", readme, 0o644),
        ],
    );
    let artifact_sha = sha256_hex(&fs::read(&artifact).unwrap());
    write_package(
        &registry,
        "engine",
        "llama-cpp-cpu",
        "0.1.0",
        &package_toml(
            "llama-cpp-cpu",
            "0.1.0",
            "cpu",
            "llama.cpp",
            "b5140",
            "artifacts/llama-cpp-cpu-0.1.0.tar.gz",
        ),
    );

    write_engine(
        &registry,
        "bad.engine",
        &semver_engine_toml("bad.engine", "Bad engine"),
    );
    write_file(
        &registry.join("artifacts").join("bad.tar.gz"),
        b"not an archive",
    );
    write_package(
        &registry,
        "engine",
        "bad-pkg",
        "0.1.0",
        &package_toml(
            "bad-pkg",
            "0.1.0",
            "cpu",
            "bad.engine",
            "0.1.0",
            "artifacts/bad.tar.gz",
        ),
    );

    write_engine(
        &registry,
        "checksum.engine",
        &semver_engine_toml("checksum.engine", "Checksum engine"),
    );
    build_tar_gz(
        &registry.join("artifacts").join("checksum.tar.gz"),
        &[("bin/llama-server", engine_script, 0o755)],
    );
    let wrong_sha = "0".repeat(64);
    write_package(
        &registry,
        "engine",
        "checksum-pkg",
        "0.1.0",
        &format!(
            "{}sha256 = \"{wrong_sha}\"\n",
            package_toml(
                "checksum-pkg",
                "0.1.0",
                "cpu",
                "checksum.engine",
                "0.1.0",
                "artifacts/checksum.tar.gz",
            )
        ),
    );

    write_engine(&registry, "wrapped", &wrapped_engine_toml());
    build_tar_gz(
        &registry.join("artifacts").join("wrapped.tar.gz"),
        &[("bin/llama-server", engine_script, 0o755)],
    );
    write_package(
        &registry,
        "engine",
        "wrapped-pkg",
        "0.1.0",
        &package_toml(
            "wrapped-pkg",
            "0.1.0",
            "cpu",
            "wrapped",
            "b100",
            "artifacts/wrapped.tar.gz",
        ),
    );
    write_package(
        &registry,
        "driver",
        "http-driver",
        "0.2.0",
        &driver_package_toml("http-driver", "0.2.0", "wrapped", ">=b0"),
    );

    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    let first = service
        .install_engine("llama.cpp", None, None)
        .await
        .unwrap();
    assert_eq!(first.engine, "llama.cpp");
    assert_eq!(first.engine_version, "b5140");
    assert!(!first.already_installed);
    assert_eq!(first.package.name, "llama-cpp-cpu");
    assert_eq!(first.package.version.to_string(), "0.1.0");
    assert_eq!(first.package.variant.as_deref(), Some("cpu"));
    assert_eq!(
        first.package.provides,
        vec![Provide {
            engine: "llama.cpp".to_string(),
            version: "b5140".to_string(),
        }]
    );
    assert_eq!(
        first.package.entrypoint.as_deref(),
        Some("bin/llama-server")
    );
    assert_eq!(first.package.kind, PackageKind::Engine);
    assert!(first.package.protocol.is_none());
    assert!(first.package.wraps.is_empty());
    assert!(first.package.args.is_empty());
    assert_eq!(first.package.lifecycle, DriverLifecycle::default());
    assert!(first.package.template_target.is_none());
    assert_eq!(first.package.digest, format!("sha256:{artifact_sha}"));

    let entrypoint = first.package.entrypoint_path().unwrap();
    assert_eq!(
        entrypoint,
        home.join("packages/engine/llama-cpp-cpu/0.1.0/files/bin/llama-server")
    );
    assert_eq!(fs::read(&entrypoint).unwrap().as_slice(), engine_script);
    let mode = fs::metadata(&entrypoint).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0);

    let install_dir = home.join("packages/engine/llama-cpp-cpu/0.1.0");
    let record: Value =
        serde_json::from_slice(&fs::read(install_dir.join("install.json")).unwrap()).unwrap();
    assert_eq!(
        record,
        json!({
            "schema": 1,
            "kind": "engine",
            "name": "llama-cpp-cpu",
            "version": "0.1.0",
            "variant": "cpu",
            "provides": [{"engine": "llama.cpp", "version": "b5140"}],
            "protocol": null,
            "wraps": [],
            "entrypoint": "bin/llama-server",
            "args": [],
            "lifecycle": {
                "ready_path": null,
                "ready_timeout_secs": null,
                "shutdown_grace_secs": null,
            },
            "template_target": null,
            "digest": format!("sha256:{artifact_sha}"),
        })
    );

    let second = service
        .install_engine("llama.cpp", None, Some(">=b5000".to_string()))
        .await
        .unwrap();
    assert!(second.already_installed);
    assert_eq!(second.engine_version, "b5140");
    assert_eq!(second.package.digest, first.package.digest);

    let installed = service.list_installed_engines().unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].digest, first.package.digest);

    let detail = service.engine_detail("llama.cpp").await.unwrap();
    assert_eq!(
        detail.engine.description.as_deref(),
        Some("Local llama.cpp engine")
    );
    assert_eq!(detail.installed.len(), 1);
    assert_eq!(detail.installed[0].digest, first.package.digest);

    assert!(matches!(
        service.install_engine("missing", None, None).await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.install_engine("Bad", None, None).await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service
            .install_engine("llama.cpp", Some("gpu".to_string()), None)
            .await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        service
            .install_engine("llama.cpp", None, Some(">=b99999".to_string()))
            .await,
        Err(AppError::Conflict(_))
    ));
    let wrapped = service.install_engine("wrapped", None, None).await.unwrap();
    assert_eq!(wrapped.engine, "wrapped");
    assert_eq!(wrapped.engine_version, "b100");
    assert!(!wrapped.already_installed);
    assert_eq!(wrapped.package.name, "wrapped-pkg");
    assert_eq!(wrapped.package.kind, PackageKind::Engine);
    let wrapped_detail = service.engine_detail("wrapped").await.unwrap();
    assert_eq!(wrapped_detail.installed.len(), 1);
    assert_eq!(wrapped_detail.installed[0].name, "wrapped-pkg");
    assert!(matches!(
        service.install_engine("bad.engine", None, None).await,
        Err(AppError::Invalid(_))
    ));
    assert!(matches!(
        service.install_engine("checksum.engine", None, None).await,
        Err(AppError::Upstream(_))
    ));
    assert!(matches!(
        service.engine_detail("missing").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.engine_detail("Bad").await,
        Err(AppError::NotFound(_))
    ));
}

#[tokio::test]
async fn source_operations_with_local_git_repo() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        ..Default::default()
    })
    .unwrap();
    assert!(service.list_sources().await.unwrap().is_empty());

    let repo = temp.path().join("git-source");
    init_repo(&repo);
    write_registry_manifest(&repo, "community");
    let commit1 = commit_all(&repo, "initial");

    let entry = |id: &str| SourceEntry {
        id: id.to_string(),
        git: repo.to_string_lossy().into_owned(),
        r#ref: None,
        root: None,
    };
    let added = service.add_source(entry("community")).await.unwrap();
    assert_eq!(added.id, "community");
    assert_eq!(added.git, repo.to_string_lossy().into_owned());
    assert_eq!(added.r#ref, None);
    assert_eq!(added.root, None);
    assert!(added.cached);
    assert_eq!(added.commit.as_deref(), Some(commit1.as_str()));
    let listed = service.list_sources().await.unwrap();
    assert_eq!(listed, vec![added.clone()]);

    assert!(matches!(
        service.add_source(entry("community")).await,
        Err(AppError::Conflict(_))
    ));
    let invalid = SourceEntry {
        id: "Bad".to_string(),
        git: repo.to_string_lossy().into_owned(),
        r#ref: None,
        root: None,
    };
    assert!(matches!(
        service.add_source(invalid).await,
        Err(AppError::Invalid(_))
    ));
    let missing = SourceEntry {
        id: "broken".to_string(),
        git: temp
            .path()
            .join("missing-repo")
            .to_string_lossy()
            .into_owned(),
        r#ref: None,
        root: None,
    };
    assert!(matches!(
        service.add_source(missing).await,
        Err(AppError::Upstream(_))
    ));

    write_file(&repo.join("extra.txt"), b"extra");
    let commit2 = commit_all(&repo, "second");
    assert_ne!(commit1, commit2);
    let updated = service.update_source("community").await.unwrap();
    assert_eq!(updated.commit.as_deref(), Some(commit2.as_str()));
    assert!(updated.cached);
    assert!(matches!(
        service.update_source("unknown").await,
        Err(AppError::NotFound(_))
    ));

    let removed = service.remove_source("community").await.unwrap();
    assert_eq!(removed.id, "community");
    assert!(!home.join("sources").join("community").exists());
    assert!(service.list_sources().await.unwrap().is_empty());
    assert!(matches!(
        service.remove_source("community").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.remove_source("Bad").await,
        Err(AppError::NotFound(_))
    ));
}

#[test]
fn open_rejects_missing_local_registry_directory() {
    let temp = tempdir().unwrap();
    let missing = temp.path().join("missing-registry");
    let error = match Service::open(ServiceOptions {
        home: Some(temp.path().join("home")),
        local_registry: Some(missing),
        ..Default::default()
    }) {
        Ok(_) => panic!("expected open error"),
        Err(error) => error,
    };
    assert!(matches!(&error, AppError::Invalid(_)));
    assert!(error.to_string().contains("not a directory"));
}
