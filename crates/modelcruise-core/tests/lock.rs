use modelcruise_core::config::Validate;
use modelcruise_core::lock::ModelLock;
use serde_json::Value;

const LOCK_JSON: &str = r#"{
  "schema": 1,
  "model": "qwen2.5-7b-instruct-q4",
  "definition": {
    "source": "official",
    "commit": "0123456789abcdef0123456789abcdef01234567",
    "digest": "0000000000000000000000000000000000000000000000000000000000000000"
  },
  "model_sources": [
    {
      "source": {
        "uri": "hf://Example/model-gguf",
        "revision": "main",
        "include": ["model-q4_k_m.gguf"]
      },
      "revision": "main",
      "files": [
        {
          "path": "model-q4_k_m.gguf",
          "digest": "0000000000000000000000000000000000000000000000000000000000000000",
          "size": 4680000000
        }
      ]
    }
  ],
  "engine": {
    "engine": "llama.cpp",
    "engine_version": "b5140",
    "variant": "cuda",
    "package": {
      "name": "llama.cpp-cuda",
      "version": "2026.12.0",
      "digest": "0000000000000000000000000000000000000000000000000000000000000000"
    },
    "driver": {
      "name": "polystrata-go",
      "version": "0.5.0",
      "digest": "0000000000000000000000000000000000000000000000000000000000000000"
    }
  }
}"#;

const ZERO_DIGEST: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn parsed_lock() -> ModelLock {
    serde_json::from_str(LOCK_JSON).unwrap()
}

fn assert_rejected(mutate: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_str(LOCK_JSON).unwrap();
    mutate(&mut value);
    let result = serde_json::from_value::<ModelLock>(value);
    assert!(
        result.is_err(),
        "mutation should have been rejected: {result:?}"
    );
}

#[test]
fn model_lock_example_parses() {
    let lock = parsed_lock();
    assert!(lock.validate().is_empty());
    assert_eq!(lock.schema, 1);
    assert_eq!(lock.model, "qwen2.5-7b-instruct-q4");
    assert_eq!(lock.definition.source, "official");
    assert_eq!(
        lock.definition.commit.as_deref(),
        Some("0123456789abcdef0123456789abcdef01234567")
    );
    assert_eq!(lock.definition.digest, ZERO_DIGEST);
    assert_eq!(lock.model_sources.len(), 1);
    let source = &lock.model_sources[0];
    assert_eq!(source.source.uri, "hf://Example/model-gguf");
    assert_eq!(source.source.revision.as_deref(), Some("main"));
    assert_eq!(source.source.include.len(), 1);
    assert_eq!(source.source.include[0], "model-q4_k_m.gguf");
    assert!(source.source.exclude.is_empty());
    assert_eq!(source.source.sha256, None);
    assert_eq!(source.revision.as_deref(), Some("main"));
    assert_eq!(source.files.len(), 1);
    assert_eq!(source.files[0].path, "model-q4_k_m.gguf");
    assert_eq!(source.files[0].digest, ZERO_DIGEST);
    assert_eq!(source.files[0].size, 4680000000);
    assert_eq!(lock.engine.engine, "llama.cpp");
    assert_eq!(lock.engine.engine_version, "b5140");
    assert_eq!(lock.engine.variant, "cuda");
    assert_eq!(lock.engine.package.name, "llama.cpp-cuda");
    assert_eq!(lock.engine.package.version.to_string(), "2026.12.0");
    assert_eq!(lock.engine.package.digest, ZERO_DIGEST);
    let driver = lock.engine.driver.as_ref().unwrap();
    assert_eq!(driver.name, "polystrata-go");
    assert_eq!(driver.version.to_string(), "0.5.0");
    assert_eq!(driver.digest, ZERO_DIGEST);
}

#[test]
fn model_lock_json_roundtrip() {
    let lock = parsed_lock();
    let compact = serde_json::to_string(&lock).unwrap();
    let roundtripped: ModelLock = serde_json::from_str(&compact).unwrap();
    assert_eq!(roundtripped, lock);
    let pretty = serde_json::to_string_pretty(&lock).unwrap();
    let roundtripped: ModelLock = serde_json::from_str(&pretty).unwrap();
    assert_eq!(roundtripped, lock);
}

#[test]
fn model_lock_roundtrip_with_null_optionals() {
    let mut lock = parsed_lock();
    lock.definition.commit = None;
    lock.engine.driver = None;
    let value = serde_json::to_value(&lock).unwrap();
    assert!(value["definition"]["commit"].is_null());
    assert!(value["engine"]["driver"].is_null());
    let roundtripped: ModelLock = serde_json::from_value(value).unwrap();
    assert_eq!(roundtripped, lock);
    assert_eq!(roundtripped.definition.commit, None);
    assert_eq!(roundtripped.engine.driver, None);
}

#[test]
fn model_lock_accepts_missing_optional_fields() {
    let mut value: Value = serde_json::from_str(LOCK_JSON).unwrap();
    let definition = value["definition"].as_object_mut().unwrap();
    definition.remove("commit");
    let engine = value["engine"].as_object_mut().unwrap();
    engine.remove("driver");
    let lock: ModelLock = serde_json::from_value(value).unwrap();
    assert_eq!(lock.definition.commit, None);
    assert_eq!(lock.engine.driver, None);
}

#[test]
fn model_lock_accepts_https_source_with_sha256() {
    let sha = "0".repeat(64);
    let mut value: Value = serde_json::from_str(LOCK_JSON).unwrap();
    value["model_sources"][0]["source"] = serde_json::json!({
        "uri": "https://example.com/model.gguf",
        "sha256": sha.clone(),
    });
    let lock: ModelLock = serde_json::from_value(value).unwrap();
    let source = &lock.model_sources[0].source;
    assert_eq!(source.uri, "https://example.com/model.gguf");
    assert_eq!(source.revision, None);
    assert!(source.include.is_empty());
    assert!(source.exclude.is_empty());
    assert_eq!(source.sha256.as_deref(), Some(sha.as_str()));
    let roundtripped: ModelLock =
        serde_json::from_value(serde_json::to_value(&lock).unwrap()).unwrap();
    assert_eq!(roundtripped, lock);
}

#[test]
fn model_lock_accepts_source_with_only_uri() {
    let mut value: Value = serde_json::from_str(LOCK_JSON).unwrap();
    value["model_sources"][0]["source"] = serde_json::json!({
        "uri": "file:///models/example.gguf",
    });
    let lock: ModelLock = serde_json::from_value(value).unwrap();
    let source = &lock.model_sources[0].source;
    assert_eq!(source.uri, "file:///models/example.gguf");
    assert_eq!(source.revision, None);
    assert!(source.include.is_empty());
    assert!(source.exclude.is_empty());
    assert_eq!(source.sha256, None);
}

#[test]
fn model_lock_schema_must_be_one() {
    let mut value: Value = serde_json::from_str(LOCK_JSON).unwrap();
    value["schema"] = serde_json::json!(2);
    let lock: ModelLock = serde_json::from_value(value).unwrap();
    let issues = lock.validate();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].path, "schema");
    assert!(issues[0].message.contains("must be 1"));
    assert_rejected(|value| {
        value.as_object_mut().unwrap().remove("schema");
    });
}

#[test]
fn model_lock_rejects_unknown_fields() {
    assert_rejected(|value| {
        value["bogus"] = serde_json::json!(true);
    });
    assert_rejected(|value| {
        value["definition"]["bogus"] = serde_json::json!(true);
    });
    assert_rejected(|value| {
        value["model_sources"][0]["bogus"] = serde_json::json!(true);
    });
    assert_rejected(|value| {
        value["model_sources"][0]["source"]["bogus"] = serde_json::json!(true);
    });
    assert_rejected(|value| {
        value["model_sources"][0]["files"][0]["bogus"] = serde_json::json!(true);
    });
    assert_rejected(|value| {
        value["engine"]["bogus"] = serde_json::json!(true);
    });
    assert_rejected(|value| {
        value["engine"]["package"]["bogus"] = serde_json::json!(true);
    });
    assert_rejected(|value| {
        value["engine"]["driver"]["bogus"] = serde_json::json!(true);
    });
}

#[test]
fn model_lock_rejects_invalid_field_shapes() {
    assert_rejected(|value| {
        value["schema"] = serde_json::json!("one");
    });
    assert_rejected(|value| {
        value["definition"]["digest"] = serde_json::json!(1);
    });
    assert_rejected(|value| {
        value["model_sources"][0]["source"]["uri"] = serde_json::json!(1);
    });
    assert_rejected(|value| {
        value["model_sources"][0]["source"]
            .as_object_mut()
            .unwrap()
            .remove("uri");
    });
    assert_rejected(|value| {
        value["model_sources"][0]["source"]["include"] = serde_json::json!("model.gguf");
    });
    assert_rejected(|value| {
        value["model_sources"][0]["source"]["sha256"] = serde_json::json!(1);
    });
    assert_rejected(|value| {
        value["model_sources"][0]["files"][0]["size"] = serde_json::json!(-1);
    });
    assert_rejected(|value| {
        value["engine"]["package"]["version"] = serde_json::json!("not-semver");
    });
    assert_rejected(|value| {
        value["engine"]["driver"]["version"] = serde_json::json!("1.2");
    });
    assert_rejected(|value| {
        value["model_sources"] = serde_json::json!(null);
    });
}
