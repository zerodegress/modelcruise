use std::fs;
use std::path::Path;

use modelcruise_core::lock::LockedFile;
use modelcruise_core::model::ModelSource;
use modelcruise_sources::models::{
    FetchEvent, ModelFile, ModelPlan, ModelSourceClient, SourceEndpoints, SourceError,
};
use modelcruise_store::BlobStore;
use tempfile::tempdir;
use tokio::sync::mpsc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HF_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const LOCAL_CONTENT: &[u8] = b"local-model-bytes";
const LOCAL_SHA: &str = "d5d06c2ecde447cb6d66a7d38b5e8c65fddaf9f7cee3989044f687091f36e27d";
const HTTPS_CONTENT: &[u8] = b"https-download-content";
const HTTPS_SHA: &str = "fb927a184ad4af88b4afcd3196a4d09adfa8b7b3b92f5de16b26eefd2c715dbb";
const FIRST_CONTENT: &[u8] = b"a-first-payload";
const FIRST_SHA: &str = "78bdd24a58aa44bb49a2a84709e95734fdf15086c687212fe6cf77dc0d2ec0b6";
const LAST_CONTENT: &[u8] = b"z-last-payload";
const LAST_SHA: &str = "98fba251be371ba2ff3c3b323fdccf38ebe9d9828cdb2ed234b0826b56a449b7";
const FALLBACK_CONTENT: &[u8] = b"fallback-payload";
const FALLBACK_SHA: &str = "1886911a8d3d32b47493cb3a779850f6a584ff7b47afb36f04f458dac85f0380";
const CORRUPT_CONTENT: &[u8] = b"corrupt-blob-bytes";
const CORRUPT_SHA: &str = "9bb48b2961d9edceb46f750b1a5e30d56d51e7b05a7c1033af71edb573016358";

fn source(uri: impl Into<String>) -> ModelSource {
    ModelSource {
        uri: uri.into(),
        revision: None,
        include: Vec::new(),
        exclude: Vec::new(),
        sha256: None,
    }
}

fn filtered(mut source: ModelSource, include: &[&str], exclude: &[&str]) -> ModelSource {
    source.include = include.iter().map(|value| value.to_string()).collect();
    source.exclude = exclude.iter().map(|value| value.to_string()).collect();
    source
}

fn client_for(server: &MockServer) -> ModelSourceClient {
    ModelSourceClient::new(SourceEndpoints {
        hf: format!("{}/", server.uri()),
        modelscope: format!("{}/", server.uri()),
    })
    .unwrap()
}

async fn mount_json(server: &MockServer, route: &str, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn mount_download(server: &MockServer, route: &str, body: &[u8]) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body.to_vec()))
        .mount(server)
        .await;
}

async fn mount_no_requests(server: &MockServer) {
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(server)
        .await;
}

fn collect_events(rx: &mut mpsc::Receiver<FetchEvent>) -> Vec<FetchEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

fn event_path(event: &FetchEvent) -> &str {
    match event {
        FetchEvent::FileStart { path, .. }
        | FetchEvent::Progress { path, .. }
        | FetchEvent::FileDone { path, .. } => path,
    }
}

fn events_for<'a>(events: &'a [FetchEvent], path: &str) -> Vec<&'a FetchEvent> {
    events
        .iter()
        .filter(|event| event_path(event) == path)
        .collect()
}

fn entries(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn query_pairs(requests: &[wiremock::Request], index: usize) -> Vec<(String, String)> {
    requests[index]
        .url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

#[tokio::test]
async fn file_source_resolves_and_fetches_with_checksum() {
    let temp = tempdir().unwrap();
    let weights = temp.path().join("weights");
    fs::create_dir_all(&weights).unwrap();
    let local_path = weights.join("model-q4.gguf");
    fs::write(&local_path, LOCAL_CONTENT).unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();

    let mut local = source(format!("file://{}", local_path.display()));
    local.sha256 = Some(LOCAL_SHA.to_uppercase());
    local.include = vec!["*.unused".to_string()];
    local.exclude = vec!["*".to_string()];

    let size = LOCAL_CONTENT.len() as u64;
    let plan = client.resolve(&local).await.unwrap();
    assert_eq!(
        plan,
        ModelPlan {
            revision: None,
            files: vec![ModelFile {
                path: "model-q4.gguf".to_string(),
                size: Some(size),
                sha256: Some(LOCAL_SHA.to_string()),
                revision: None,
            }],
        }
    );

    let (tx, mut rx) = mpsc::channel(64);
    let locked = client.fetch(&local, &plan, &blobs, &tx).await.unwrap();
    let events = collect_events(&mut rx);
    assert_eq!(
        events,
        vec![
            FetchEvent::FileStart {
                path: "model-q4.gguf".to_string(),
                size: Some(size),
                sha256: Some(LOCAL_SHA.to_string()),
            },
            FetchEvent::FileDone {
                path: "model-q4.gguf".to_string(),
                sha256: LOCAL_SHA.to_string(),
                size,
                reused: false,
            },
        ]
    );
    assert_eq!(
        locked,
        vec![LockedFile {
            path: "model-q4.gguf".to_string(),
            digest: format!("sha256:{LOCAL_SHA}"),
            size,
        }]
    );
    assert!(blobs.contains(LOCAL_SHA));
    assert_eq!(blobs.size_of(LOCAL_SHA), Some(size));
    assert_eq!(fs::read(blobs.path_for(LOCAL_SHA)).unwrap(), LOCAL_CONTENT);
    assert_eq!(fs::read(&local_path).unwrap(), LOCAL_CONTENT);
    assert!(local_path.is_file());
    assert_eq!(entries(blobs.root()), vec!["sha256".to_string()]);
}

#[tokio::test]
async fn file_source_reports_checksum_mismatch() {
    let temp = tempdir().unwrap();
    let local_path = temp.path().join("model-q4.gguf");
    fs::write(&local_path, LOCAL_CONTENT).unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();

    let expected = "0".repeat(64);
    let mut local = source(format!("file://{}", local_path.display()));
    local.sha256 = Some(expected.clone());
    let plan = client.resolve(&local).await.unwrap();
    assert_eq!(plan.files[0].sha256.as_deref(), Some(expected.as_str()));

    let (tx, mut rx) = mpsc::channel(64);
    let error = client.fetch(&local, &plan, &blobs, &tx).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("model-q4.gguf"));
    assert!(message.contains(&expected));
    assert!(message.contains(LOCAL_SHA));
    match error {
        SourceError::ChecksumMismatch {
            path,
            expected: error_expected,
            actual,
        } => {
            assert_eq!(path, "model-q4.gguf");
            assert_eq!(error_expected, expected);
            assert_eq!(actual, LOCAL_SHA);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let events = collect_events(&mut rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(&events[0], FetchEvent::FileStart { path, .. } if path == "model-q4.gguf"));
}

#[tokio::test]
async fn file_source_rejects_directory_missing_and_remote_paths() {
    let temp = tempdir().unwrap();
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();

    let missing = temp.path().join("missing.gguf");
    let error = client
        .resolve(&source(format!("file://{}", missing.display())))
        .await
        .unwrap_err();
    assert!(matches!(error, SourceError::Io { .. }));
    assert!(error.to_string().contains("missing.gguf"));

    let directory = temp.path().join("weights");
    fs::create_dir_all(&directory).unwrap();
    let error = client
        .resolve(&source(format!("file://{}", directory.display())))
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("not a regular file"),
        "unexpected message: {message}"
    );
    assert!(matches!(error, SourceError::InvalidSource(_)));

    let error = client
        .resolve(&source("file://example.com/model.gguf"))
        .await
        .unwrap_err();
    assert!(matches!(error, SourceError::InvalidSource(_)));
    let error = client.resolve(&source("file:///")).await.unwrap_err();
    assert!(matches!(error, SourceError::InvalidSource(_)));
}

#[tokio::test]
async fn file_source_reuses_existing_blob_without_reading_source() {
    let temp = tempdir().unwrap();
    let local_path = temp.path().join("model-q4.gguf");
    fs::write(&local_path, LOCAL_CONTENT).unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let meta = blobs.put_bytes(LOCAL_CONTENT).unwrap();
    assert_eq!(meta.sha256, LOCAL_SHA);
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();

    let mut local = source(format!("file://{}", local_path.display()));
    local.sha256 = Some(LOCAL_SHA.to_string());
    let plan = client.resolve(&local).await.unwrap();
    fs::remove_file(&local_path).unwrap();

    let (tx, mut rx) = mpsc::channel(64);
    let locked = client.fetch(&local, &plan, &blobs, &tx).await.unwrap();
    let events = collect_events(&mut rx);
    let size = LOCAL_CONTENT.len() as u64;
    assert_eq!(
        events,
        vec![
            FetchEvent::FileStart {
                path: "model-q4.gguf".to_string(),
                size: Some(size),
                sha256: Some(LOCAL_SHA.to_string()),
            },
            FetchEvent::FileDone {
                path: "model-q4.gguf".to_string(),
                sha256: LOCAL_SHA.to_string(),
                size: meta.size,
                reused: true,
            },
        ]
    );
    assert_eq!(
        locked,
        vec![LockedFile {
            path: "model-q4.gguf".to_string(),
            digest: format!("sha256:{LOCAL_SHA}"),
            size: meta.size,
        }]
    );
}

#[tokio::test]
async fn file_source_fetches_without_expected_sha() {
    let temp = tempdir().unwrap();
    let local_path = temp.path().join("model-q4.gguf");
    fs::write(&local_path, LOCAL_CONTENT).unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();
    let local = source(format!("file://{}", local_path.display()));

    let plan = client.resolve(&local).await.unwrap();
    assert_eq!(plan.files[0].sha256, None);

    let (tx, mut rx) = mpsc::channel(64);
    let locked = client.fetch(&local, &plan, &blobs, &tx).await.unwrap();
    let events = collect_events(&mut rx);
    let size = LOCAL_CONTENT.len() as u64;
    assert_eq!(
        events,
        vec![
            FetchEvent::FileStart {
                path: "model-q4.gguf".to_string(),
                size: Some(size),
                sha256: None,
            },
            FetchEvent::FileDone {
                path: "model-q4.gguf".to_string(),
                sha256: LOCAL_SHA.to_string(),
                size,
                reused: false,
            },
        ]
    );
    assert_eq!(
        locked,
        vec![LockedFile {
            path: "model-q4.gguf".to_string(),
            digest: format!("sha256:{LOCAL_SHA}"),
            size,
        }]
    );
    assert!(blobs.contains(LOCAL_SHA));
}

#[tokio::test]
async fn https_source_resolves_path_and_sha_without_requests() {
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();

    let plan = client
        .resolve(&source("https://example.com/models/model-q4.gguf"))
        .await
        .unwrap();
    assert_eq!(
        plan,
        ModelPlan {
            revision: None,
            files: vec![ModelFile {
                path: "model-q4.gguf".to_string(),
                size: None,
                sha256: None,
                revision: None,
            }],
        }
    );
    let plan = client
        .resolve(&source("https://example.com/models/"))
        .await
        .unwrap();
    assert_eq!(plan.files[0].path, "models");
    let plan = client
        .resolve(&source("https://example.com"))
        .await
        .unwrap();
    assert_eq!(plan.files[0].path, "download");

    let mut with_sha = source("https://example.com/model-q4.gguf");
    with_sha.sha256 = Some("AB".repeat(32));
    let expected = "ab".repeat(32);
    let plan = client.resolve(&with_sha).await.unwrap();
    assert_eq!(plan.files[0].sha256.as_deref(), Some(expected.as_str()));

    let mut bad_sha = source("https://example.com/model-q4.gguf");
    bad_sha.sha256 = Some("abc".to_string());
    let error = client.resolve(&bad_sha).await.unwrap_err();
    assert!(matches!(error, SourceError::InvalidSource(_)));
    let error = client.resolve(&source("https://")).await.unwrap_err();
    assert!(matches!(error, SourceError::InvalidSource(_)));
}

#[tokio::test]
async fn https_fetch_reuses_existing_blob_without_request() {
    let server = MockServer::start().await;
    mount_no_requests(&server).await;
    let base = server.uri().replacen("http://", "https://", 1);
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let meta = blobs.put_bytes(HTTPS_CONTENT).unwrap();
    assert_eq!(meta.sha256, HTTPS_SHA);
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();

    let mut https = source(format!("{base}/files/model-q4.gguf"));
    https.sha256 = Some(meta.sha256.clone());
    let plan = client.resolve(&https).await.unwrap();

    let (tx, mut rx) = mpsc::channel(64);
    let locked = client.fetch(&https, &plan, &blobs, &tx).await.unwrap();
    let events = collect_events(&mut rx);
    let size = HTTPS_CONTENT.len() as u64;
    assert_eq!(
        events,
        vec![
            FetchEvent::FileStart {
                path: "model-q4.gguf".to_string(),
                size: None,
                sha256: Some(HTTPS_SHA.to_string()),
            },
            FetchEvent::FileDone {
                path: "model-q4.gguf".to_string(),
                sha256: HTTPS_SHA.to_string(),
                size: meta.size,
                reused: true,
            },
        ]
    );
    assert_eq!(meta.size, size);
    assert_eq!(
        locked,
        vec![LockedFile {
            path: "model-q4.gguf".to_string(),
            digest: format!("sha256:{HTTPS_SHA}"),
            size,
        }]
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    server.verify().await;
}

#[tokio::test]
async fn https_fetch_rejects_corrupt_existing_blob_without_request() {
    let server = MockServer::start().await;
    mount_no_requests(&server).await;
    let base = server.uri().replacen("http://", "https://", 1);
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let corrupt_path = blobs.path_for(HTTPS_SHA);
    fs::write(&corrupt_path, CORRUPT_CONTENT).unwrap();
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();

    let mut https = source(format!("{base}/files/model-q4.gguf"));
    https.sha256 = Some(HTTPS_SHA.to_string());
    let plan = client.resolve(&https).await.unwrap();

    let (tx, mut rx) = mpsc::channel(64);
    let error = client.fetch(&https, &plan, &blobs, &tx).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("model-q4.gguf"));
    assert!(message.contains(HTTPS_SHA));
    assert!(message.contains(CORRUPT_SHA));
    match error {
        SourceError::ChecksumMismatch {
            path,
            expected,
            actual,
        } => {
            assert_eq!(path, "model-q4.gguf");
            assert_eq!(expected, HTTPS_SHA);
            assert_eq!(actual, CORRUPT_SHA);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let events = collect_events(&mut rx);
    assert_eq!(
        events,
        vec![FetchEvent::FileStart {
            path: "model-q4.gguf".to_string(),
            size: None,
            sha256: Some(HTTPS_SHA.to_string()),
        }]
    );
    assert_eq!(fs::read(&corrupt_path).unwrap(), CORRUPT_CONTENT);
    assert!(server.received_requests().await.unwrap().is_empty());
    server.verify().await;
}

#[tokio::test]
async fn https_fetch_surfaces_transport_error_with_url() {
    let server = MockServer::start().await;
    let base = server.uri().replacen("http://", "https://", 1);
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();
    let https = source(format!("{base}/files/model-q4.gguf"));
    let plan = client.resolve(&https).await.unwrap();

    let (tx, _rx) = mpsc::channel(64);
    let error = client.fetch(&https, &plan, &blobs, &tx).await.unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("/files/model-q4.gguf"),
        "unexpected message: {message}"
    );
    match error {
        SourceError::Http { url, .. } => {
            assert!(url.contains("/files/model-q4.gguf"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn hf_resolve_filters_sorts_and_normalizes_lfs_sha() {
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/models/example/tiny-chat/revision/v1",
        serde_json::json!({
            "id": "example/tiny-chat",
            "sha": HF_COMMIT,
            "siblings": [
                {"rfilename": "z-last.gguf", "size": LAST_CONTENT.len(), "lfs": {"sha256": LAST_SHA.to_uppercase()}},
                {"rfilename": "README.md", "size": 12},
                {"rfilename": "a-first.gguf", "size": FIRST_CONTENT.len()},
                {"rfilename": "skip.gguf", "size": 1},
                {"rfilename": "nested/", "size": 0},
                {"rfilename": "directory-entry", "type": "directory", "size": 0}
            ]
        }),
    )
    .await;
    let client = client_for(&server);
    let mut hf = source("hf://example/tiny-chat");
    hf.revision = Some("v1".to_string());
    let hf = filtered(hf, &["*.gguf"], &["skip*"]);

    let plan = client.resolve(&hf).await.unwrap();
    assert_eq!(plan.revision.as_deref(), Some(HF_COMMIT));
    assert_eq!(
        plan.files,
        vec![
            ModelFile {
                path: "a-first.gguf".to_string(),
                size: Some(FIRST_CONTENT.len() as u64),
                sha256: None,
                revision: Some(HF_COMMIT.to_string()),
            },
            ModelFile {
                path: "z-last.gguf".to_string(),
                size: Some(LAST_CONTENT.len() as u64),
                sha256: Some(LAST_SHA.to_string()),
                revision: Some(HF_COMMIT.to_string()),
            },
        ]
    );

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url.path(),
        "/api/models/example/tiny-chat/revision/v1"
    );
    assert_eq!(
        query_pairs(&requests, 0),
        vec![("blobs".to_string(), "true".to_string())]
    );
}

#[tokio::test]
async fn hf_fetch_downloads_progress_and_checksum() {
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/models/example/tiny-chat/revision/main",
        serde_json::json!({
            "id": "example/tiny-chat",
            "sha": HF_COMMIT,
            "siblings": [
                {"rfilename": "a-first.gguf", "size": FIRST_CONTENT.len(), "lfs": {"sha256": FIRST_SHA.to_uppercase()}},
                {"rfilename": "z-last.gguf", "size": LAST_CONTENT.len()},
                {"rfilename": "README.md", "size": 12}
            ]
        }),
    )
    .await;
    let first_route = format!("/example/tiny-chat/resolve/{HF_COMMIT}/a-first.gguf");
    let last_route = format!("/example/tiny-chat/resolve/{HF_COMMIT}/z-last.gguf");
    mount_download(&server, &first_route, FIRST_CONTENT).await;
    mount_download(&server, &last_route, LAST_CONTENT).await;
    let client = client_for(&server);
    let hf = filtered(source("hf://example/tiny-chat"), &["*.gguf"], &[]);

    let plan = client.resolve(&hf).await.unwrap();
    assert_eq!(plan.revision.as_deref(), Some(HF_COMMIT));
    let paths: Vec<&str> = plan.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, vec!["a-first.gguf", "z-last.gguf"]);
    assert_eq!(plan.files[0].sha256.as_deref(), Some(FIRST_SHA));
    assert_eq!(plan.files[1].sha256, None);
    assert_eq!(plan.files[0].revision.as_deref(), Some(HF_COMMIT));
    assert_eq!(plan.files[1].revision.as_deref(), Some(HF_COMMIT));

    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let (tx, mut rx) = mpsc::channel(256);
    let locked = client.fetch(&hf, &plan, &blobs, &tx).await.unwrap();
    let events = collect_events(&mut rx);
    let first_size = FIRST_CONTENT.len() as u64;
    let last_size = LAST_CONTENT.len() as u64;
    assert_eq!(
        locked,
        vec![
            LockedFile {
                path: "a-first.gguf".to_string(),
                digest: format!("sha256:{FIRST_SHA}"),
                size: first_size,
            },
            LockedFile {
                path: "z-last.gguf".to_string(),
                digest: format!("sha256:{LAST_SHA}"),
                size: last_size,
            },
        ]
    );
    assert!(blobs.contains(FIRST_SHA));
    assert!(blobs.contains(LAST_SHA));
    assert_eq!(fs::read(blobs.path_for(FIRST_SHA)).unwrap(), FIRST_CONTENT);
    assert_eq!(fs::read(blobs.path_for(LAST_SHA)).unwrap(), LAST_CONTENT);

    let first_events = events_for(&events, "a-first.gguf");
    assert!(matches!(
        first_events.first().copied(),
        Some(FetchEvent::FileStart { path, size, sha256 })
            if path.as_str() == "a-first.gguf"
                && *size == Some(first_size)
                && sha256.as_deref() == Some(FIRST_SHA)
    ));
    assert!(matches!(
        first_events.last().copied(),
        Some(FetchEvent::FileDone { path, sha256, size, reused })
            if path.as_str() == "a-first.gguf"
                && sha256.as_str() == FIRST_SHA
                && *size == first_size
                && !*reused
    ));
    let first_progress: Vec<u64> = first_events
        .iter()
        .copied()
        .filter_map(|event| match event {
            FetchEvent::Progress {
                path,
                downloaded,
                total,
            } if path.as_str() == "a-first.gguf" && *total == Some(first_size) => Some(*downloaded),
            _ => None,
        })
        .collect();
    assert!(!first_progress.is_empty());
    assert_eq!(first_progress.last().copied(), Some(first_size));
    assert!(first_progress.windows(2).all(|pair| pair[0] <= pair[1]));

    let last_events = events_for(&events, "z-last.gguf");
    assert!(matches!(
        last_events.first().copied(),
        Some(FetchEvent::FileStart { path, size, sha256 })
            if path.as_str() == "z-last.gguf"
                && *size == Some(last_size)
                && sha256.is_none()
    ));
    assert!(matches!(
        last_events.last().copied(),
        Some(FetchEvent::FileDone { path, sha256, size, reused })
            if path.as_str() == "z-last.gguf"
                && sha256.as_str() == LAST_SHA
                && *size == last_size
                && !*reused
    ));
    let last_progress: Vec<u64> = last_events
        .iter()
        .copied()
        .filter_map(|event| match event {
            FetchEvent::Progress {
                path,
                downloaded,
                total,
            } if path.as_str() == "z-last.gguf" && *total == Some(last_size) => Some(*downloaded),
            _ => None,
        })
        .collect();
    assert!(!last_progress.is_empty());
    assert_eq!(last_progress.last().copied(), Some(last_size));

    let requests = server.received_requests().await.unwrap();
    let request_paths: Vec<String> = requests
        .iter()
        .map(|request| request.url.path().to_string())
        .collect();
    assert_eq!(
        request_paths,
        vec![
            "/api/models/example/tiny-chat/revision/main".to_string(),
            format!("/example/tiny-chat/resolve/{HF_COMMIT}/a-first.gguf"),
            format!("/example/tiny-chat/resolve/{HF_COMMIT}/z-last.gguf"),
        ]
    );
    assert_eq!(
        query_pairs(&requests, 0),
        vec![("blobs".to_string(), "true".to_string())]
    );
    assert!(requests[1].url.query().is_none());
    assert!(requests[2].url.query().is_none());
    assert_eq!(entries(blobs.root()), vec!["sha256".to_string()]);
}

#[tokio::test]
async fn hf_fetch_reports_checksum_mismatch() {
    let expected = "0".repeat(64);
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/models/example/tiny-chat/revision/main",
        serde_json::json!({
            "sha": HF_COMMIT,
            "siblings": [
                {"rfilename": "a-first.gguf", "size": FIRST_CONTENT.len(), "lfs": {"sha256": expected.clone()}}
            ]
        }),
    )
    .await;
    let route = format!("/example/tiny-chat/resolve/{HF_COMMIT}/a-first.gguf");
    mount_download(&server, &route, FIRST_CONTENT).await;
    let client = client_for(&server);
    let hf = filtered(source("hf://example/tiny-chat"), &["*.gguf"], &[]);

    let plan = client.resolve(&hf).await.unwrap();
    assert_eq!(plan.files[0].sha256.as_deref(), Some(expected.as_str()));

    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let error = client.fetch(&hf, &plan, &blobs, &tx).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("a-first.gguf"));
    assert!(message.contains(&expected));
    assert!(message.contains(FIRST_SHA));
    match error {
        SourceError::ChecksumMismatch {
            path,
            expected: error_expected,
            actual,
        } => {
            assert_eq!(path, "a-first.gguf");
            assert_eq!(error_expected, expected);
            assert_eq!(actual, FIRST_SHA);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let events = collect_events(&mut rx);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, FetchEvent::Progress { .. }))
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, FetchEvent::FileDone { .. }))
    );
    assert!(blobs.contains(FIRST_SHA));
}

#[tokio::test]
async fn hf_fetch_reports_download_http_error() {
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/models/example/tiny-chat/revision/main",
        serde_json::json!({
            "sha": HF_COMMIT,
            "siblings": [
                {"rfilename": "a-first.gguf", "size": FIRST_CONTENT.len(), "lfs": {"sha256": FIRST_SHA}}
            ]
        }),
    )
    .await;
    let client = client_for(&server);
    let hf = filtered(source("hf://example/tiny-chat"), &["*.gguf"], &[]);
    let plan = client.resolve(&hf).await.unwrap();

    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let error = client.fetch(&hf, &plan, &blobs, &tx).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("404"), "unexpected message: {message}");
    let expected_path = format!("/example/tiny-chat/resolve/{HF_COMMIT}/a-first.gguf");
    assert!(message.contains(expected_path.as_str()));
    match error {
        SourceError::Http { url, status, .. } => {
            assert_eq!(status, Some(404));
            assert!(url.contains(expected_path.as_str()));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let events = collect_events(&mut rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(&events[0], FetchEvent::FileStart { path, .. } if path == "a-first.gguf"));
    assert!(!blobs.contains(FIRST_SHA));
}

#[tokio::test]
async fn hf_fetch_reuses_existing_blob_without_download() {
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/models/example/tiny-chat/revision/main",
        serde_json::json!({
            "sha": HF_COMMIT,
            "siblings": [
                {"rfilename": "a-first.gguf", "size": FIRST_CONTENT.len(), "lfs": {"sha256": FIRST_SHA}}
            ]
        }),
    )
    .await;
    let route = format!("/example/tiny-chat/resolve/{HF_COMMIT}/a-first.gguf");
    Mock::given(method("GET"))
        .and(path(route.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(FIRST_CONTENT.to_vec()))
        .expect(0)
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let meta = blobs.put_bytes(FIRST_CONTENT).unwrap();
    assert_eq!(meta.sha256, FIRST_SHA);
    let client = client_for(&server);
    let hf = filtered(source("hf://example/tiny-chat"), &["*.gguf"], &[]);

    let plan = client.resolve(&hf).await.unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let locked = client.fetch(&hf, &plan, &blobs, &tx).await.unwrap();
    let events = collect_events(&mut rx);
    let size = FIRST_CONTENT.len() as u64;
    assert_eq!(
        events,
        vec![
            FetchEvent::FileStart {
                path: "a-first.gguf".to_string(),
                size: Some(size),
                sha256: Some(FIRST_SHA.to_string()),
            },
            FetchEvent::FileDone {
                path: "a-first.gguf".to_string(),
                sha256: FIRST_SHA.to_string(),
                size: meta.size,
                reused: true,
            },
        ]
    );
    assert_eq!(
        locked,
        vec![LockedFile {
            path: "a-first.gguf".to_string(),
            digest: format!("sha256:{FIRST_SHA}"),
            size: meta.size,
        }]
    );
    assert_eq!(meta.size, size);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url.path(),
        "/api/models/example/tiny-chat/revision/main"
    );
    server.verify().await;
}

#[tokio::test]
async fn hf_fetch_rejects_corrupt_existing_blob_without_request() {
    let server = MockServer::start().await;
    mount_no_requests(&server).await;
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let corrupt_path = blobs.path_for(FIRST_SHA);
    fs::write(&corrupt_path, CORRUPT_CONTENT).unwrap();
    let client = client_for(&server);
    let hf = filtered(source("hf://example/tiny-chat"), &["*.gguf"], &[]);
    let plan = ModelPlan {
        revision: Some(HF_COMMIT.to_string()),
        files: vec![ModelFile {
            path: "a-first.gguf".to_string(),
            size: Some(FIRST_CONTENT.len() as u64),
            sha256: Some(FIRST_SHA.to_string()),
            revision: Some(HF_COMMIT.to_string()),
        }],
    };

    let (tx, mut rx) = mpsc::channel(64);
    let error = client.fetch(&hf, &plan, &blobs, &tx).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("a-first.gguf"));
    assert!(message.contains(FIRST_SHA));
    assert!(message.contains(CORRUPT_SHA));
    match error {
        SourceError::ChecksumMismatch {
            path,
            expected,
            actual,
        } => {
            assert_eq!(path, "a-first.gguf");
            assert_eq!(expected, FIRST_SHA);
            assert_eq!(actual, CORRUPT_SHA);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let events = collect_events(&mut rx);
    assert_eq!(
        events,
        vec![FetchEvent::FileStart {
            path: "a-first.gguf".to_string(),
            size: Some(FIRST_CONTENT.len() as u64),
            sha256: Some(FIRST_SHA.to_string()),
        }]
    );
    assert_eq!(fs::read(&corrupt_path).unwrap(), CORRUPT_CONTENT);
    assert!(server.received_requests().await.unwrap().is_empty());
    server.verify().await;
}

#[tokio::test]
async fn hf_fetch_rejects_redirect_to_non_https_url() {
    let server_a = MockServer::start().await;
    let server_b = MockServer::start().await;
    mount_no_requests(&server_b).await;
    mount_json(
        &server_a,
        "/api/models/example/tiny-chat/revision/main",
        serde_json::json!({
            "sha": HF_COMMIT,
            "siblings": [
                {"rfilename": "a-first.gguf", "size": FIRST_CONTENT.len(), "lfs": {"sha256": FIRST_SHA}}
            ]
        }),
    )
    .await;
    let route = format!("/example/tiny-chat/resolve/{HF_COMMIT}/a-first.gguf");
    let redirect_target = format!("{}/redirected.gguf", server_b.uri());
    Mock::given(method("GET"))
        .and(path(route.as_str()))
        .respond_with(
            ResponseTemplate::new(302).insert_header("Location", redirect_target.as_str()),
        )
        .mount(&server_a)
        .await;
    let client = client_for(&server_a);
    let hf = filtered(source("hf://example/tiny-chat"), &["*.gguf"], &[]);
    let plan = client.resolve(&hf).await.unwrap();
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let (tx, mut rx) = mpsc::channel(64);
    let error = client.fetch(&hf, &plan, &blobs, &tx).await.unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("redirect"),
        "unexpected message: {message}"
    );
    assert!(
        message.contains("non-https"),
        "unexpected message: {message}"
    );
    match error {
        SourceError::Http {
            url,
            status,
            message,
        } => {
            assert_eq!(status, None);
            assert!(url.contains(route.as_str()), "unexpected url: {url}");
            assert!(
                message.contains("redirect"),
                "unexpected message: {message}"
            );
            assert!(
                message.contains("non-https"),
                "unexpected message: {message}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let events = collect_events(&mut rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(&events[0], FetchEvent::FileStart { path, .. } if path == "a-first.gguf"));
    assert_eq!(server_a.received_requests().await.unwrap().len(), 2);
    assert!(server_b.received_requests().await.unwrap().is_empty());
    server_b.verify().await;
}

#[tokio::test]
async fn hf_resolve_rejects_invalid_glob_before_request() {
    let server = MockServer::start().await;
    mount_no_requests(&server).await;
    let client = client_for(&server);
    let hf = filtered(source("hf://example/tiny-chat"), &["["], &[]);
    let error = client.resolve(&hf).await.unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("invalid glob"),
        "unexpected message: {message}"
    );
    assert!(matches!(error, SourceError::InvalidSource(_)));
    assert!(server.received_requests().await.unwrap().is_empty());
    server.verify().await;
}

#[tokio::test]
async fn hf_resolve_reports_no_matching_files() {
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/models/example/tiny-chat/revision/main",
        serde_json::json!({
            "sha": HF_COMMIT,
            "siblings": [{"rfilename": "README.md", "size": 12}]
        }),
    )
    .await;
    let client = client_for(&server);
    let hf = filtered(source("hf://example/tiny-chat"), &["*.gguf"], &[]);
    let error = client.resolve(&hf).await.unwrap_err();
    assert!(matches!(error, SourceError::NoMatchingFiles));
    assert!(!error.to_string().is_empty());
}

#[tokio::test]
async fn hf_resolve_reports_http_and_invalid_responses() {
    let hf = source("hf://example/tiny-chat");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/models/example/tiny-chat/revision/main"))
        .respond_with(ResponseTemplate::new(500).set_body_string("server error"))
        .mount(&server)
        .await;
    let error = client_for(&server).resolve(&hf).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("500"), "unexpected message: {message}");
    assert!(message.contains("/api/models/example/tiny-chat/revision/main"));
    match error {
        SourceError::Http { url, status, .. } => {
            assert_eq!(status, Some(500));
            assert!(url.contains("/api/models/example/tiny-chat/revision/main"));
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/models/example/tiny-chat/revision/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;
    let error = client_for(&server).resolve(&hf).await.unwrap_err();
    assert!(matches!(error, SourceError::InvalidResponse { .. }));

    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/models/example/tiny-chat/revision/main",
        serde_json::json!({"siblings": []}),
    )
    .await;
    let error = client_for(&server).resolve(&hf).await.unwrap_err();
    match error {
        SourceError::InvalidResponse { message, .. } => {
            assert!(message.contains("sha"), "unexpected message: {message}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn ms_resolve_and_fetch_uses_file_revisions_and_fallback() {
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/v1/models/example/tiny-chat/repo/files",
        serde_json::json!({
            "Code": 200,
            "Success": true,
            "Data": {
                "Files": [
                    {"Path": "z-last.gguf", "Type": "blob", "Size": LAST_CONTENT.len(), "Sha256": LAST_SHA.to_uppercase(), "Revision": "rev-z"},
                    {"Path": "notes.txt", "Type": "blob", "Size": 3, "Sha256": "", "Revision": "rev-notes"},
                    {"Path": "skip.gguf", "Type": "blob", "Size": 1, "Sha256": "", "Revision": "rev-skip"},
                    {"Path": "folder", "Type": "dir", "Size": 0},
                    {"Path": "a-first.gguf", "Type": "blob", "Size": FIRST_CONTENT.len(), "Sha256": FIRST_SHA, "Revision": "rev-a"},
                    {"Path": "b-fallback.gguf", "Type": "blob", "Size": FALLBACK_CONTENT.len(), "Sha256": FALLBACK_SHA, "Revision": ""}
                ]
            }
        }),
    )
    .await;
    mount_download(
        &server,
        "/models/example/tiny-chat/resolve/rev-a/a-first.gguf",
        FIRST_CONTENT,
    )
    .await;
    mount_download(
        &server,
        "/models/example/tiny-chat/resolve/v1/b-fallback.gguf",
        FALLBACK_CONTENT,
    )
    .await;
    mount_download(
        &server,
        "/models/example/tiny-chat/resolve/rev-z/z-last.gguf",
        LAST_CONTENT,
    )
    .await;
    let client = client_for(&server);
    let mut ms = source("ms://example/tiny-chat");
    ms.revision = Some("v1".to_string());
    let ms = filtered(ms, &["*.gguf"], &["skip*"]);

    let plan = client.resolve(&ms).await.unwrap();
    assert_eq!(plan.revision, None);
    assert_eq!(
        plan.files,
        vec![
            ModelFile {
                path: "a-first.gguf".to_string(),
                size: Some(FIRST_CONTENT.len() as u64),
                sha256: Some(FIRST_SHA.to_string()),
                revision: Some("rev-a".to_string()),
            },
            ModelFile {
                path: "b-fallback.gguf".to_string(),
                size: Some(FALLBACK_CONTENT.len() as u64),
                sha256: Some(FALLBACK_SHA.to_string()),
                revision: None,
            },
            ModelFile {
                path: "z-last.gguf".to_string(),
                size: Some(LAST_CONTENT.len() as u64),
                sha256: Some(LAST_SHA.to_string()),
                revision: Some("rev-z".to_string()),
            },
        ]
    );

    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let (tx, mut rx) = mpsc::channel(256);
    let locked = client.fetch(&ms, &plan, &blobs, &tx).await.unwrap();
    let events = collect_events(&mut rx);
    let first_size = FIRST_CONTENT.len() as u64;
    let fallback_size = FALLBACK_CONTENT.len() as u64;
    let last_size = LAST_CONTENT.len() as u64;
    assert_eq!(
        locked,
        vec![
            LockedFile {
                path: "a-first.gguf".to_string(),
                digest: format!("sha256:{FIRST_SHA}"),
                size: first_size,
            },
            LockedFile {
                path: "b-fallback.gguf".to_string(),
                digest: format!("sha256:{FALLBACK_SHA}"),
                size: fallback_size,
            },
            LockedFile {
                path: "z-last.gguf".to_string(),
                digest: format!("sha256:{LAST_SHA}"),
                size: last_size,
            },
        ]
    );
    assert_eq!(fs::read(blobs.path_for(FIRST_SHA)).unwrap(), FIRST_CONTENT);
    assert_eq!(
        fs::read(blobs.path_for(FALLBACK_SHA)).unwrap(),
        FALLBACK_CONTENT
    );
    assert_eq!(fs::read(blobs.path_for(LAST_SHA)).unwrap(), LAST_CONTENT);

    for (path, sha256, size) in [
        ("a-first.gguf", FIRST_SHA, first_size),
        ("b-fallback.gguf", FALLBACK_SHA, fallback_size),
        ("z-last.gguf", LAST_SHA, last_size),
    ] {
        let file_events = events_for(&events, path);
        assert!(matches!(
            file_events.first().copied(),
            Some(FetchEvent::FileStart { path: event_path, size: event_size, sha256: event_sha })
                if event_path.as_str() == path
                    && *event_size == Some(size)
                    && event_sha.as_deref() == Some(sha256)
        ));
        assert!(matches!(
            file_events.last().copied(),
            Some(FetchEvent::FileDone { path: event_path, sha256: event_sha, size: event_size, reused })
                if event_path.as_str() == path
                    && event_sha.as_str() == sha256
                    && *event_size == size
                    && !*reused
        ));
        let progress: Vec<u64> = file_events
            .iter()
            .copied()
            .filter_map(|event| match event {
                FetchEvent::Progress {
                    path: progress_path,
                    downloaded,
                    total,
                } if progress_path.as_str() == path && *total == Some(size) => Some(*downloaded),
                _ => None,
            })
            .collect();
        assert!(!progress.is_empty());
        assert_eq!(progress.last().copied(), Some(size));
    }

    let requests = server.received_requests().await.unwrap();
    let request_paths: Vec<String> = requests
        .iter()
        .map(|request| request.url.path().to_string())
        .collect();
    assert_eq!(
        request_paths,
        vec![
            "/api/v1/models/example/tiny-chat/repo/files".to_string(),
            "/models/example/tiny-chat/resolve/rev-a/a-first.gguf".to_string(),
            "/models/example/tiny-chat/resolve/v1/b-fallback.gguf".to_string(),
            "/models/example/tiny-chat/resolve/rev-z/z-last.gguf".to_string(),
        ]
    );
    assert_eq!(
        query_pairs(&requests, 0),
        vec![
            ("Revision".to_string(), "v1".to_string()),
            ("Root".to_string(), String::new()),
            ("Recursive".to_string(), "true".to_string()),
        ]
    );
    assert_eq!(entries(blobs.root()), vec!["sha256".to_string()]);
}

#[tokio::test]
async fn ms_fetch_defaults_to_master_and_reuses_blob() {
    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/v1/models/example/tiny-chat/repo/files",
        serde_json::json!({
            "Code": 200,
            "Success": true,
            "Data": {
                "Files": [
                    {"Path": "a-first.gguf", "Type": "blob", "Size": FIRST_CONTENT.len(), "Sha256": FIRST_SHA, "Revision": null}
                ]
            }
        }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(
            "/models/example/tiny-chat/resolve/master/a-first.gguf",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(FIRST_CONTENT.to_vec()))
        .expect(0)
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let meta = blobs.put_bytes(FIRST_CONTENT).unwrap();
    let client = client_for(&server);
    let ms = source("ms://example/tiny-chat");

    let plan = client.resolve(&ms).await.unwrap();
    assert_eq!(plan.revision, None);
    assert_eq!(plan.files.len(), 1);
    assert_eq!(plan.files[0].path, "a-first.gguf");
    assert_eq!(plan.files[0].revision, None);
    assert_eq!(plan.files[0].sha256.as_deref(), Some(FIRST_SHA));

    let (tx, mut rx) = mpsc::channel(64);
    let locked = client.fetch(&ms, &plan, &blobs, &tx).await.unwrap();
    let events = collect_events(&mut rx);
    let size = FIRST_CONTENT.len() as u64;
    assert_eq!(
        events,
        vec![
            FetchEvent::FileStart {
                path: "a-first.gguf".to_string(),
                size: Some(size),
                sha256: Some(FIRST_SHA.to_string()),
            },
            FetchEvent::FileDone {
                path: "a-first.gguf".to_string(),
                sha256: FIRST_SHA.to_string(),
                size: meta.size,
                reused: true,
            },
        ]
    );
    assert_eq!(
        locked,
        vec![LockedFile {
            path: "a-first.gguf".to_string(),
            digest: format!("sha256:{FIRST_SHA}"),
            size: meta.size,
        }]
    );
    assert_eq!(meta.size, size);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        query_pairs(&requests, 0),
        vec![
            ("Revision".to_string(), "master".to_string()),
            ("Root".to_string(), String::new()),
            ("Recursive".to_string(), "true".to_string()),
        ]
    );
    server.verify().await;
}

#[tokio::test]
async fn ms_resolve_validates_code_and_success() {
    let ms = source("ms://example/tiny-chat");

    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/v1/models/example/tiny-chat/repo/files",
        serde_json::json!({"Code": 404, "Success": false, "Data": {"Files": []}}),
    )
    .await;
    let error = client_for(&server).resolve(&ms).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("Code"), "unexpected message: {message}");
    assert!(matches!(error, SourceError::InvalidResponse { .. }));

    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/v1/models/example/tiny-chat/repo/files",
        serde_json::json!({"Code": 200, "Success": false, "Data": {"Files": []}}),
    )
    .await;
    let error = client_for(&server).resolve(&ms).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("Success"), "unexpected message: {message}");
    assert!(matches!(error, SourceError::InvalidResponse { .. }));

    let server = MockServer::start().await;
    mount_json(
        &server,
        "/api/v1/models/example/tiny-chat/repo/files",
        serde_json::json!({"Code": 200, "Success": true}),
    )
    .await;
    let error = client_for(&server).resolve(&ms).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("Data"), "unexpected message: {message}");
    assert!(matches!(error, SourceError::InvalidResponse { .. }));
}

#[tokio::test]
async fn ms_resolve_reports_http_and_invalid_responses() {
    let ms = source("ms://example/tiny-chat");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/models/example/tiny-chat/repo/files"))
        .respond_with(ResponseTemplate::new(503).set_body_string("unavailable"))
        .mount(&server)
        .await;
    let error = client_for(&server).resolve(&ms).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("503"), "unexpected message: {message}");
    match error {
        SourceError::Http { status, .. } => assert_eq!(status, Some(503)),
        other => panic!("unexpected error: {other:?}"),
    }

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/models/example/tiny-chat/repo/files"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;
    let error = client_for(&server).resolve(&ms).await.unwrap_err();
    assert!(matches!(error, SourceError::InvalidResponse { .. }));
}

#[tokio::test]
async fn unsupported_schemes_are_rejected() {
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();
    for uri in [
        "ftp://example/model",
        "http://example.com/model.gguf",
        "s3://example/model",
        "hf:/example/model",
        "file:/tmp/model.gguf",
    ] {
        let invalid = source(uri);
        let error = client.resolve(&invalid).await.unwrap_err();
        let message = error.to_string();
        assert!(
            matches!(error, SourceError::UnsupportedScheme(_)),
            "unexpected error for {uri}"
        );
        assert!(message.contains(uri), "unexpected message: {message}");
        let plan = ModelPlan {
            revision: None,
            files: Vec::new(),
        };
        let (tx, _rx) = mpsc::channel(4);
        let error = client
            .fetch(&invalid, &plan, &blobs, &tx)
            .await
            .unwrap_err();
        assert!(matches!(error, SourceError::UnsupportedScheme(_)));
    }
}

#[tokio::test]
async fn progress_closed_returns_error() {
    let client = ModelSourceClient::new(SourceEndpoints::default()).unwrap();
    let https = source("https://example.com/model.gguf");
    let plan = client.resolve(&https).await.unwrap();
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let (tx, rx) = mpsc::channel(4);
    drop(rx);
    let error = client.fetch(&https, &plan, &blobs, &tx).await.unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, SourceError::ProgressClosed));
    assert!(!message.is_empty());
}
