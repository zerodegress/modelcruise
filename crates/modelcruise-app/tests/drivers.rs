mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use common::*;
use modelcruise_app::{AppError, DefinitionMode, Service, ServiceOptions};
use modelcruise_core::engine::{DriverLifecycle, Protocol};
use modelcruise_core::package::{PackageKind, Wrap};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::sync::mpsc;

async fn collect_lines(receiver: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut lines = Vec::new();
    while let Some(line) = receiver.recv().await {
        lines.push(serde_json::from_str(&line).expect("parse ndjson line"));
    }
    lines
}

fn driver_template_toml(name: &str, version: &str, artifact: &str) -> String {
    let mut text = String::new();
    text.push_str("schema = 1\n");
    text.push_str("kind = \"driver\"\n");
    text.push_str(&format!("name = \"{name}\"\n"));
    text.push_str(&format!("version = \"{version}\"\n"));
    text.push_str("entrypoint = \"bin/driver\"\n");
    text.push_str("protocol = \"openai-http\"\n");
    text.push_str("wraps = [{ engine = \"wrapped\", version = \">=b0\" }]\n");
    text.push_str("args = [\"--port\", \"{port}\", \"--config\", \"{config}\"]\n");
    text.push_str("\n[lifecycle]\nready_path = \"/health\"\nready_timeout_secs = 5\nshutdown_grace_secs = 2\n");
    text.push_str("\n[template]\nfile = \"driver.toml.j2\"\ntarget = \"driver.toml\"\n");
    text.push_str("\n[source]\nkind = \"local\"\n");
    text.push_str(&format!("path = \"{artifact}\"\n"));
    text
}

fn setup_full_registry(registry: &Path) -> (String, String) {
    write_registry_manifest(registry, "fixtures");
    write_engine(
        registry,
        "llama.cpp",
        &engine_toml("llama.cpp", "Local llama.cpp engine"),
    );
    let engine_script: &[u8] = b"#!/bin/sh\necho engine\n";
    let engine_artifact = registry
        .join("artifacts")
        .join("llama-cpp-cpu-0.1.0.tar.gz");
    build_tar_gz(
        &engine_artifact,
        &[("bin/llama-server", engine_script, 0o755)],
    );
    let engine_sha = sha256_hex(&fs::read(&engine_artifact).unwrap());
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
            "artifacts/llama-cpp-cpu-0.1.0.tar.gz",
        ),
    );
    let driver_script: &[u8] = b"#!/bin/sh\necho driver\n";
    let driver_artifact = registry.join("artifacts").join("http-driver-0.2.0.tar.gz");
    build_tar_gz(&driver_artifact, &[("bin/driver", driver_script, 0o755)]);
    let driver_sha = sha256_hex(&fs::read(&driver_artifact).unwrap());
    write_file(
        &registry
            .join("packages")
            .join("driver")
            .join("http-driver")
            .join("driver.toml.j2"),
        b"port = {{ port }}\n",
    );
    write_package(
        registry,
        "driver",
        "http-driver",
        "0.2.0",
        &driver_template_toml("http-driver", "0.2.0", "artifacts/http-driver-0.2.0.tar.gz"),
    );
    (engine_sha, driver_sha)
}

#[tokio::test]
async fn install_driver_with_template_and_errors() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    let (_, driver_sha) = setup_full_registry(&registry);
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    service
        .install_engine("llama.cpp", None, None)
        .await
        .unwrap();
    let first = service.install_driver("http-driver", None).await.unwrap();
    assert_eq!(first.driver, "http-driver");
    assert!(!first.already_installed);
    assert_eq!(first.package.kind, PackageKind::Driver);
    assert_eq!(first.package.name, "http-driver");
    assert_eq!(first.package.version.to_string(), "0.2.0");
    assert!(first.package.variant.is_none());
    assert!(first.package.provides.is_empty());
    assert_eq!(first.package.protocol, Some(Protocol::OpenaiHttp));
    assert_eq!(
        first.package.wraps,
        vec![Wrap {
            engine: "wrapped".to_string(),
            version: ">=b0".to_string(),
        }]
    );
    assert_eq!(first.package.entrypoint.as_deref(), Some("bin/driver"));
    assert_eq!(
        serde_json::to_value(&first.package.args).unwrap(),
        json!(["--port", "{port}", "--config", "{config}"])
    );
    assert_eq!(
        first.package.lifecycle,
        DriverLifecycle {
            ready_path: Some("/health".to_string()),
            ready_timeout_secs: Some(5),
            shutdown_grace_secs: Some(2),
        }
    );
    assert_eq!(
        first.package.template_target.as_deref(),
        Some("driver.toml")
    );
    assert_eq!(first.package.digest, format!("sha256:{driver_sha}"));
    assert_eq!(
        first.package.read_template().unwrap(),
        Some("port = {{ port }}\n".to_string())
    );
    let entrypoint = first.package.entrypoint_path().unwrap();
    assert_eq!(
        entrypoint,
        home.join("packages/driver/http-driver/0.2.0/files/bin/driver")
    );
    let template_path = home.join("packages/driver/http-driver/0.2.0/template");
    assert_eq!(
        fs::read(&template_path).unwrap().as_slice(),
        b"port = {{ port }}\n".as_slice()
    );

    let second = service
        .install_driver("http-driver", Some(">=0.1.0".to_string()))
        .await
        .unwrap();
    assert!(second.already_installed);
    assert_eq!(second.package.digest, first.package.digest);

    let detail = service.driver_detail("http-driver").await.unwrap();
    assert_eq!(detail.driver, "http-driver");
    assert_eq!(detail.installed.len(), 1);
    assert_eq!(detail.installed[0].digest, first.package.digest);
    let drivers = service.list_installed_drivers().unwrap();
    assert_eq!(drivers.len(), 1);
    assert_eq!(drivers[0].kind, PackageKind::Driver);
    let engines = service.list_installed_engines().unwrap();
    assert_eq!(engines.len(), 1);
    assert_eq!(engines[0].kind, PackageKind::Engine);

    assert!(matches!(
        service.install_driver("missing-driver", None).await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.install_driver("Bad", None).await,
        Err(AppError::NotFound(_))
    ));
    let invalid = service
        .install_driver("http-driver", Some("not-a-requirement".to_string()))
        .await
        .unwrap_err();
    assert!(matches!(&invalid, AppError::Conflict(_)));
    assert!(invalid.to_string().contains("invalid version requirement"));
    let empty = service
        .install_driver("http-driver", Some(String::new()))
        .await
        .unwrap_err();
    assert!(matches!(&empty, AppError::Conflict(_)));
    assert!(empty.to_string().contains("invalid version requirement"));
    let unmatched = service
        .install_driver("http-driver", Some(">=9.0.0".to_string()))
        .await
        .unwrap_err();
    assert!(matches!(&unmatched, AppError::Conflict(_)));
    assert!(unmatched.to_string().contains("no driver package"));
    assert!(matches!(
        service.driver_detail("unknown-driver").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.driver_detail("Bad").await,
        Err(AppError::NotFound(_))
    ));
}

#[tokio::test]
async fn packages_list_order_and_remove_rules() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    let (engine_sha, driver_sha) = setup_full_registry(&registry);
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();
    let engine_package = service
        .install_engine("llama.cpp", None, None)
        .await
        .unwrap()
        .package;
    let driver_package = service
        .install_driver("http-driver", None)
        .await
        .unwrap()
        .package;
    let packages = service.list_packages().unwrap();
    assert_eq!(packages.len(), 2);
    assert_eq!(packages[0].kind, PackageKind::Driver);
    assert_eq!(packages[0].name, "http-driver");
    assert_eq!(packages[1].kind, PackageKind::Engine);
    assert_eq!(packages[1].name, "llama-cpp-cpu");

    assert!(matches!(
        service.remove_package("other", "x", "0.1.0").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service.remove_package("engine", "Bad", "0.1.0").await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        service
            .remove_package("engine", "llama-cpp-cpu", "nope")
            .await,
        Err(AppError::NotFound(_))
    ));
    let missing = service
        .remove_package("driver", "http-driver", "0.1.0")
        .await
        .unwrap_err();
    assert!(matches!(&missing, AppError::NotFound(_)));
    assert!(missing.to_string().contains("is not installed"));

    let engine_package_digest = format!("sha256:{engine_sha}");
    let weights: &[u8] = b"engine-user-weights";
    install_model_fixture(
        &home,
        "engine-user",
        &ModelInstallSpec {
            engine: "llama.cpp",
            engine_version: "b5140",
            package_name: "llama-cpp-cpu",
            package_version: "0.1.0",
            package_digest: &engine_package_digest,
            driver: None,
            file_name: "model.gguf",
            file_bytes: weights,
        },
    );
    let referenced = service
        .remove_package("engine", "llama-cpp-cpu", "0.1.0")
        .await
        .unwrap_err();
    assert!(matches!(&referenced, AppError::Conflict(_)));
    let message = referenced.to_string();
    assert!(message.contains("required by model"));
    assert!(message.contains("engine-user"));
    let removed_driver = service
        .remove_package("driver", "http-driver", "0.2.0")
        .await
        .unwrap();
    assert_eq!(removed_driver.name, "http-driver");
    assert_eq!(removed_driver.digest, driver_package.digest);
    assert_eq!(service.list_packages().unwrap().len(), 1);
    assert!(matches!(
        service
            .remove_package("driver", "http-driver", "0.2.0")
            .await,
        Err(AppError::NotFound(_))
    ));

    fs::remove_dir_all(home.join("models").join("engine-user")).unwrap();
    let removed_engine = service
        .remove_package("engine", "llama-cpp-cpu", "0.1.0")
        .await
        .unwrap();
    assert_eq!(removed_engine.name, "llama-cpp-cpu");
    assert_eq!(removed_engine.digest, engine_package.digest);
    assert!(service.list_packages().unwrap().is_empty());
    assert!(matches!(
        service
            .remove_package("engine", "llama-cpp-cpu", "0.1.0")
            .await,
        Err(AppError::NotFound(_))
    ));

    service
        .install_engine("llama.cpp", None, None)
        .await
        .unwrap();
    service.install_driver("http-driver", None).await.unwrap();
    let driver_digest = format!("sha256:{driver_sha}");
    let other_digest = format!("sha256:{}", "0".repeat(64));
    install_model_fixture(
        &home,
        "driver-user",
        &ModelInstallSpec {
            engine: "wrapped",
            engine_version: "b100",
            package_name: "other-pkg",
            package_version: "0.1.0",
            package_digest: &other_digest,
            driver: Some(("http-driver", "0.2.0", &driver_digest)),
            file_name: "model.gguf",
            file_bytes: b"driver-user-weights",
        },
    );
    let driver_referenced = service
        .remove_package("driver", "http-driver", "0.2.0")
        .await
        .unwrap_err();
    assert!(matches!(&driver_referenced, AppError::Conflict(_)));
    let message = driver_referenced.to_string();
    assert!(message.contains("required by model"));
    assert!(message.contains("driver-user"));
    service
        .remove_package("engine", "llama-cpp-cpu", "0.1.0")
        .await
        .unwrap();
    fs::remove_dir_all(home.join("models").join("driver-user")).unwrap();
    let removed_driver = service
        .remove_package("driver", "http-driver", "0.2.0")
        .await
        .unwrap();
    assert_eq!(removed_driver.name, "http-driver");
    assert!(service.list_packages().unwrap().is_empty());
}

#[tokio::test]
async fn pull_with_driver_plans_locks_and_completes() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    write_registry_manifest(&registry, "fixtures");
    write_engine(&registry, "wrapped", &wrapped_engine_toml());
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
            "artifacts/unused.tar.gz",
        ),
    );
    write_package(
        &registry,
        "driver",
        "http-driver",
        "0.2.0",
        &driver_package_toml("http-driver", "0.2.0", "wrapped", ">=b0"),
    );
    let weights = base.join("wrapped.gguf");
    let weights_bytes: &[u8] = b"wrapped-model-weights";
    write_file(&weights, weights_bytes);
    let model_text = model_toml(
        "wrapped-model",
        "Wrapped model",
        "wrapped",
        Some(">=b0"),
        &file_source_block(&weights),
    );
    write_model(&registry, "wrapped-model", &model_text);
    let engine_digest_hex = sha256_hex(b"wrapped-engine-package");
    preseed_engine(
        &home,
        "wrapped-pkg",
        "0.1.0",
        "cpu",
        &[("wrapped", "b100")],
        "bin/llama-server",
        &engine_digest_hex,
    );
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    let plan = service
        .pull_dry_run("wrapped-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    let driver = plan.engine.driver.as_ref().expect("plan driver");
    assert_eq!(driver.name, "http-driver");
    assert_eq!(driver.version, "0.2.0");
    assert!(!driver.installed);
    assert_eq!(
        serde_json::to_value(&plan).unwrap()["engine"]["driver"],
        json!({"name": "http-driver", "version": "0.2.0", "installed": false})
    );
    let error = match service
        .pull_stream("wrapped-model", DefinitionMode::Catalog)
        .await
    {
        Ok(_) => panic!("expected missing driver conflict"),
        Err(error) => error,
    };
    assert!(matches!(&error, AppError::Conflict(_)));
    assert!(error.to_string().contains("mc driver install http-driver"));
    assert!(!home.join("models").join("wrapped-model").exists());

    let driver_digest_hex = sha256_hex(b"wrapped-driver-package");
    preseed_driver(
        &home,
        &PreseedDriver {
            name: "http-driver",
            version: "0.2.0",
            protocol: Some("openai-http"),
            wraps: &[("wrapped", ">=b0")],
            entrypoint: "bin/driver",
            digest_hex: &driver_digest_hex,
            template_target: None,
            template_content: None,
        },
    );
    let plan = service
        .pull_dry_run("wrapped-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    assert!(
        plan.engine
            .driver
            .as_ref()
            .is_some_and(|driver| driver.installed)
    );
    let mut receiver = service
        .pull_stream("wrapped-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    let lines = collect_lines(&mut receiver).await;
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["event"], "file_start");
    assert_eq!(lines[1]["event"], "file_done");
    assert_eq!(
        lines[2],
        json!({
            "event": "complete",
            "model": "wrapped-model",
            "engine": "wrapped",
            "engine_version": "b100",
            "variant": "cpu",
            "package": "wrapped-pkg",
            "package_version": "0.1.0",
            "driver": {"name": "http-driver", "version": "0.2.0"},
        })
    );
    let model_dir = home.join("models").join("wrapped-model");
    assert_eq!(
        fs::read(model_dir.join("model.toml")).unwrap().as_slice(),
        model_text.as_bytes()
    );
    let lock: Value =
        serde_json::from_slice(&fs::read(model_dir.join("model.lock.json")).unwrap()).unwrap();
    assert_eq!(lock["engine"]["engine"], "wrapped");
    assert_eq!(lock["engine"]["engine_version"], "b100");
    assert_eq!(
        lock["engine"]["package"]["digest"],
        format!("sha256:{engine_digest_hex}")
    );
    assert_eq!(
        lock["engine"]["driver"],
        json!({
            "name": "http-driver",
            "version": "0.2.0",
            "digest": format!("sha256:{driver_digest_hex}"),
        })
    );
    let blob = home
        .join("blobs")
        .join("sha256")
        .join(sha256_hex(weights_bytes));
    assert_eq!(fs::read(blob).unwrap().as_slice(), weights_bytes);
}

fn write_load_model(
    home: &Path,
    name: &str,
    engine: &str,
    engine_version: &str,
    package_digest: &str,
    driver: Option<(&str, &str, &str)>,
) {
    install_model_fixture(
        home,
        name,
        &ModelInstallSpec {
            engine,
            engine_version,
            package_name: "engine-pkg",
            package_version: "0.1.0",
            package_digest,
            driver,
            file_name: "model.gguf",
            file_bytes: b"load-fixture-weights",
        },
    );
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

#[tokio::test]
async fn load_model_preflight_errors() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    write_registry_manifest(&registry, "fixtures");
    write_engine(&registry, "wrapped", &wrapped_engine_toml());
    write_engine(
        &registry,
        "llama.cpp",
        &engine_toml("llama.cpp", "Plain engine"),
    );
    let legacy = "schema = 1\nname = \"legacy\"\ndescription = \"Legacy engine\"\ntasks = [\"chat\"]\nprotocol = \"cli\"\n\n[exec]\ncommand = [\"bin/legacy\"]\n";
    write_engine(&registry, "legacy", legacy);
    let templated_missing = "schema = 1\nname = \"templated-missing\"\ndescription = \"Missing template\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\n\n[exec]\ncommand = [\"bin/engine\"]\n\n[template]\nfile = \"missing.j2\"\ntarget = \"config.toml\"\n";
    write_engine(&registry, "templated-missing", templated_missing);
    let templated_escape = "schema = 1\nname = \"templated-escape\"\ndescription = \"Escape template\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\n\n[exec]\ncommand = [\"bin/engine\"]\n\n[template]\nfile = \"escape.j2\"\ntarget = \"config.toml\"\n";
    write_engine(&registry, "templated-escape", templated_escape);
    let outside = base.join("outside.j2");
    write_file(&outside, b"outside template");
    symlink(
        &outside,
        registry
            .join("engines")
            .join("templated-escape")
            .join("escape.j2"),
    )
    .unwrap();

    let engine_digest_hex = sha256_hex(b"engine-pkg");
    let engine_package_digest = format!("sha256:{engine_digest_hex}");
    preseed_engine(
        &home,
        "engine-pkg",
        "0.1.0",
        "cpu",
        &[("wrapped", "b100")],
        "bin/llama-server",
        &engine_digest_hex,
    );
    let digests: Vec<(String, String)> = ["0.2.0", "0.3.0", "0.4.0", "0.5.0", "0.6.0"]
        .iter()
        .map(|version| {
            (
                version.to_string(),
                sha256_hex(format!("driver-{version}").as_bytes()),
            )
        })
        .collect();
    let digest_of = |version: &str| -> String {
        digests
            .iter()
            .find(|(candidate, _)| candidate == version)
            .map(|(_, digest)| digest.clone())
            .unwrap_or_default()
    };
    let d02 = digest_of("0.2.0");
    let d03 = digest_of("0.3.0");
    let d04 = digest_of("0.4.0");
    let d05 = digest_of("0.5.0");
    let d06 = digest_of("0.6.0");
    preseed_driver(
        &home,
        &PreseedDriver {
            name: "http-driver",
            version: "0.2.0",
            protocol: Some("openai-http"),
            wraps: &[("wrapped", ">=b0")],
            entrypoint: "bin/driver",
            digest_hex: &d02,
            template_target: None,
            template_content: None,
        },
    );
    preseed_driver(
        &home,
        &PreseedDriver {
            name: "http-driver",
            version: "0.3.0",
            protocol: Some("cli"),
            wraps: &[("wrapped", ">=b0")],
            entrypoint: "bin/driver",
            digest_hex: &d03,
            template_target: None,
            template_content: None,
        },
    );
    preseed_driver(
        &home,
        &PreseedDriver {
            name: "http-driver",
            version: "0.4.0",
            protocol: Some("openai-http"),
            wraps: &[("wrapped", ">=b9999")],
            entrypoint: "bin/driver",
            digest_hex: &d04,
            template_target: None,
            template_content: None,
        },
    );
    preseed_driver(
        &home,
        &PreseedDriver {
            name: "http-driver",
            version: "0.6.0",
            protocol: Some("openai-http"),
            wraps: &[("wrapped", ">=b0")],
            entrypoint: "bin/driver",
            digest_hex: &d06,
            template_target: Some("driver.toml"),
            template_content: None,
        },
    );
    let service = Service::open(ServiceOptions {
        home: Some(home.clone()),
        local_registry: Some(registry),
        ..Default::default()
    })
    .unwrap();

    let lock_d02 = format!("sha256:{d02}");
    let lock_d03 = format!("sha256:{d03}");
    let lock_d04 = format!("sha256:{d04}");
    let lock_d05 = format!("sha256:{d05}");
    let lock_d06 = format!("sha256:{d06}");

    write_load_model(
        &home,
        "model-missing-driver",
        "wrapped",
        "b100",
        &engine_package_digest,
        Some(("http-driver", "0.5.0", &lock_d05)),
    );
    let message = expect_load_conflict(&service, "model-missing-driver").await;
    assert!(message.contains("mc driver install http-driver"));

    write_load_model(
        &home,
        "model-driver-digest",
        "wrapped",
        "b100",
        &engine_package_digest,
        Some(("http-driver", "0.2.0", &lock_d03)),
    );
    let message = expect_load_conflict(&service, "model-driver-digest").await;
    assert!(message.contains("does not match the model lock"));
    assert!(message.contains("mc driver install http-driver"));

    write_load_model(
        &home,
        "model-driver-required",
        "wrapped",
        "b100",
        &engine_package_digest,
        None,
    );
    let message = expect_load_conflict(&service, "model-driver-required").await;
    assert!(message.contains("requires a driver"));
    assert!(message.contains("mc pull model-driver-required"));

    write_load_model(
        &home,
        "model-driver-unexpected",
        "llama.cpp",
        "b5140",
        &engine_package_digest,
        Some(("http-driver", "0.2.0", &lock_d02)),
    );
    let message = expect_load_conflict(&service, "model-driver-unexpected").await;
    assert!(message.contains("does not require one"));

    write_load_model(
        &home,
        "model-driver-name",
        "wrapped",
        "b100",
        &engine_package_digest,
        Some(("other-driver", "0.2.0", &lock_d02)),
    );
    let message = expect_load_conflict(&service, "model-driver-name").await;
    assert!(message.contains("does not match engine"));

    write_load_model(
        &home,
        "model-driver-version",
        "wrapped",
        "b100",
        &engine_package_digest,
        Some(("http-driver", "0.0.1", &lock_d02)),
    );
    let message = expect_load_conflict(&service, "model-driver-version").await;
    assert!(message.contains("does not satisfy"));

    write_load_model(
        &home,
        "model-driver-protocol",
        "wrapped",
        "b100",
        &engine_package_digest,
        Some(("http-driver", "0.3.0", &lock_d03)),
    );
    let message = expect_load_conflict(&service, "model-driver-protocol").await;
    assert!(message.contains("protocol does not match engine `wrapped` protocol `openai-http`"));

    write_load_model(
        &home,
        "model-driver-wrap",
        "wrapped",
        "b100",
        &engine_package_digest,
        Some(("http-driver", "0.4.0", &lock_d04)),
    );
    let message = expect_load_conflict(&service, "model-driver-wrap").await;
    assert!(message.contains("does not wrap"));

    write_load_model(
        &home,
        "model-driver-template",
        "wrapped",
        "b100",
        &engine_package_digest,
        Some(("http-driver", "0.6.0", &lock_d06)),
    );
    let message = expect_load_conflict(&service, "model-driver-template").await;
    assert!(message.contains("config template is not readable"));

    write_load_model(
        &home,
        "model-legacy",
        "legacy",
        "1.0.0",
        &engine_package_digest,
        None,
    );
    let message = expect_load_conflict(&service, "model-legacy").await;
    assert!(message.contains("protocol `cli` does not support task `chat`"));

    write_load_model(
        &home,
        "model-template-missing",
        "templated-missing",
        "1.0.0",
        &engine_package_digest,
        None,
    );
    let message = expect_load_conflict(&service, "model-template-missing").await;
    assert!(message.contains("config template `missing.j2` is not readable"));

    write_load_model(
        &home,
        "model-template-escape",
        "templated-escape",
        "1.0.0",
        &engine_package_digest,
        None,
    );
    let message = expect_load_conflict(&service, "model-template-escape").await;
    assert!(message.contains("config template `escape.j2` is not readable"));
    assert!(message.contains("escapes"));
}

fn driver_package_toml_with_digest(
    name: &str,
    version: &str,
    engine: &str,
    engine_version: &str,
    sha256: &str,
) -> String {
    format!(
        "{}sha256 = \"{sha256}\"\n",
        driver_package_toml(name, version, engine, engine_version)
    )
}

#[tokio::test]
async fn pull_requires_matching_declared_driver_digest() {
    let temp = tempdir().unwrap();
    let base = temp.path();
    let home = base.join("home");
    let registry = base.join("registry");
    write_registry_manifest(&registry, "fixtures");
    write_engine(&registry, "wrapped", &wrapped_engine_toml());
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
            "artifacts/unused.tar.gz",
        ),
    );
    let declared_driver_sha = sha256_hex(b"declared-driver-artifact");
    write_package(
        &registry,
        "driver",
        "http-driver",
        "0.2.0",
        &driver_package_toml_with_digest(
            "http-driver",
            "0.2.0",
            "wrapped",
            ">=b0",
            &declared_driver_sha,
        ),
    );
    let weights = base.join("wrapped-digest.gguf");
    write_file(&weights, b"wrapped-digest-weights");
    write_model(
        &registry,
        "wrapped-digest-model",
        &model_toml(
            "wrapped-digest-model",
            "Wrapped digest model",
            "wrapped",
            Some(">=b0"),
            &file_source_block(&weights),
        ),
    );
    let engine_sha = sha256_hex(b"wrapped-engine-package");
    preseed_engine(
        &home,
        "wrapped-pkg",
        "0.1.0",
        "cpu",
        &[("wrapped", "b100")],
        "bin/llama-server",
        &engine_sha,
    );
    let other_driver_sha = sha256_hex(b"other-driver-package");
    preseed_driver(
        &home,
        &PreseedDriver {
            name: "http-driver",
            version: "0.2.0",
            protocol: Some("openai-http"),
            wraps: &[("wrapped", ">=b0")],
            entrypoint: "bin/driver",
            digest_hex: &other_driver_sha,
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

    let plan = service
        .pull_dry_run("wrapped-digest-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    let driver = plan.engine.driver.as_ref().expect("plan driver");
    assert!(!driver.installed);
    let error = match service
        .pull_stream("wrapped-digest-model", DefinitionMode::Catalog)
        .await
    {
        Ok(_) => panic!("expected driver digest mismatch conflict"),
        Err(error) => error,
    };
    assert!(matches!(&error, AppError::Conflict(_)));
    let message = error.to_string();
    assert!(message.contains(
        "installed driver package `http-driver` 0.2.0 digest does not match declared sha256"
    ));
    assert!(message.contains("mc driver install http-driver"));
    assert!(!home.join("models").join("wrapped-digest-model").exists());

    fs::remove_dir_all(
        home.join("packages")
            .join("driver")
            .join("http-driver")
            .join("0.2.0"),
    )
    .unwrap();
    preseed_driver(
        &home,
        &PreseedDriver {
            name: "http-driver",
            version: "0.2.0",
            protocol: Some("openai-http"),
            wraps: &[("wrapped", ">=b0")],
            entrypoint: "bin/driver",
            digest_hex: &declared_driver_sha,
            template_target: None,
            template_content: None,
        },
    );
    let plan = service
        .pull_dry_run("wrapped-digest-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    assert!(
        plan.engine
            .driver
            .as_ref()
            .is_some_and(|driver| driver.installed)
    );
    let mut receiver = service
        .pull_stream("wrapped-digest-model", DefinitionMode::Catalog)
        .await
        .unwrap();
    let lines = collect_lines(&mut receiver).await;
    assert_eq!(lines.last().unwrap()["event"], "complete");
    let lock: Value = serde_json::from_slice(
        &fs::read(
            home.join("models")
                .join("wrapped-digest-model")
                .join("model.lock.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        lock["engine"]["driver"],
        json!({
            "name": "http-driver",
            "version": "0.2.0",
            "digest": format!("sha256:{declared_driver_sha}"),
        })
    );
}
