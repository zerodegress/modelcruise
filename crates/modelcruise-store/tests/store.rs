use std::fs;
use std::path::Path;

use modelcruise_store::{Store, StoreError};
use tempfile::tempdir;

fn assert_layout(root: &Path) {
    for name in [
        "sources",
        "models",
        "packages",
        "blobs",
        "definitions",
        "jobs",
        "logs",
        "run",
    ] {
        let path = root.join(name);
        assert!(path.is_dir(), "missing directory {}", path.display());
    }
}

#[test]
fn open_creates_root_and_subdirectories() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("store-root");
    let store = Store::open(root.clone()).unwrap();
    assert_eq!(store.root(), root.as_path());
    assert!(root.is_dir());
    assert_layout(&root);
    assert_eq!(store.sources_dir(), root.join("sources").as_path());
    assert_eq!(store.models_dir(), root.join("models").as_path());
    assert_eq!(store.packages_dir(), root.join("packages").as_path());
    assert_eq!(store.blobs_dir(), root.join("blobs").as_path());
    assert_eq!(store.definitions_dir(), root.join("definitions").as_path());
    assert_eq!(store.jobs_dir(), root.join("jobs").as_path());
    assert_eq!(store.logs_dir(), root.join("logs").as_path());
    assert_eq!(store.run_dir(), root.join("run").as_path());
    for directory in [
        store.sources_dir(),
        store.models_dir(),
        store.packages_dir(),
        store.blobs_dir(),
        store.definitions_dir(),
        store.jobs_dir(),
        store.logs_dir(),
        store.run_dir(),
    ] {
        assert!(directory.is_dir());
    }
}

#[test]
fn open_succeeds_on_existing_directory() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("existing");
    fs::create_dir_all(&root).unwrap();
    let store = Store::open(root.clone()).unwrap();
    assert_eq!(store.root(), root.as_path());
    assert_layout(&root);
}

#[test]
fn open_rejects_file_root() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("file-root");
    fs::write(&root, "not a directory").unwrap();
    let error = Store::open(root).unwrap_err();
    let message = error.to_string();
    assert!(!message.is_empty());
    assert!(matches!(error, StoreError::NotADirectory { .. }));
    assert_eq!(
        fs::read_to_string(temp.path().join("file-root")).unwrap(),
        "not a directory"
    );
}

#[test]
fn open_fails_when_root_cannot_be_created() {
    let temp = tempdir().unwrap();
    let blocker = temp.path().join("blocker");
    fs::write(&blocker, "file").unwrap();
    let root = blocker.join("store");
    let error = Store::open(root).unwrap_err();
    let message = error.to_string();
    assert!(!message.is_empty());
    assert!(matches!(error, StoreError::CreateDirectory { .. }));
}

#[test]
fn open_fails_when_subdirectory_is_a_file() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("sources"), "file").unwrap();
    let error = Store::open(root).unwrap_err();
    let message = error.to_string();
    assert!(!message.is_empty());
    assert!(matches!(error, StoreError::CreateDirectory { .. }));
}
