use std::fs;
use std::path::Path;

use modelcruise_store::{StoreError, write_atomic};
use tempfile::tempdir;

fn entries(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn write_atomic_creates_parent_directories() {
    let temp = tempdir().unwrap();
    let target = temp
        .path()
        .join("nested")
        .join("deeper")
        .join("config.toml");
    write_atomic(&target, b"schema = 1\n").unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "schema = 1\n");
    let parent = target.parent().unwrap();
    assert!(parent.is_dir());
    assert_eq!(entries(parent), vec!["config.toml".to_string()]);
}

#[test]
fn write_atomic_overwrites_existing_file() {
    let temp = tempdir().unwrap();
    let target = temp.path().join("data.txt");
    fs::write(&target, b"old").unwrap();
    write_atomic(&target, b"new-content").unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "new-content");
    assert_eq!(entries(temp.path()), vec!["data.txt".to_string()]);
}

#[test]
fn write_atomic_writes_empty_content() {
    let temp = tempdir().unwrap();
    let target = temp.path().join("empty");
    write_atomic(&target, b"").unwrap();
    assert!(fs::read(&target).unwrap().is_empty());
    assert_eq!(entries(temp.path()), vec!["empty".to_string()]);
}

#[test]
fn write_atomic_cleans_up_temp_file_on_failure() {
    let temp = tempdir().unwrap();
    let target = temp.path().join("occupied");
    fs::create_dir(&target).unwrap();
    let error = write_atomic(&target, b"content").unwrap_err();
    assert!(matches!(error, StoreError::WriteFile { .. }));
    assert_eq!(entries(temp.path()), vec!["occupied".to_string()]);
}

#[test]
fn write_atomic_fails_when_parent_cannot_be_created() {
    let temp = tempdir().unwrap();
    let blocker = temp.path().join("blocker");
    fs::write(&blocker, "file").unwrap();
    let target = blocker.join("child.txt");
    let error = write_atomic(&target, b"content").unwrap_err();
    assert!(matches!(error, StoreError::CreateDirectory { .. }));
    assert_eq!(entries(temp.path()), vec!["blocker".to_string()]);
}
