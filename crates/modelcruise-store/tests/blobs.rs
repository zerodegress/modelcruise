use std::fs;
use std::path::Path;

use modelcruise_store::{BlobMeta, BlobStore, Store, StoreError};
use sha2::{Digest, Sha256};
use tempfile::tempdir;

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn entries(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn open_creates_root_and_sha256_directory() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("blobs");
    let blobs = BlobStore::open(root.clone()).unwrap();
    assert_eq!(blobs.root(), root.as_path());
    assert!(root.is_dir());
    assert!(root.join("sha256").is_dir());
    assert_eq!(
        blobs.path_for("deadbeef"),
        root.join("sha256").join("deadbeef")
    );
    assert_eq!(
        blobs.path_for("not a hash"),
        root.join("sha256").join("not a hash")
    );
    assert_eq!(entries(&root), vec!["sha256".to_string()]);
    assert!(entries(&root.join("sha256")).is_empty());
}

#[test]
fn open_rejects_invalid_layout() {
    let temp = tempdir().unwrap();
    let file_root = temp.path().join("blobs-file");
    fs::write(&file_root, b"file").unwrap();
    let error = BlobStore::open(file_root.clone()).unwrap_err();
    assert!(matches!(error, StoreError::NotADirectory { .. }));
    assert!(!error.to_string().is_empty());
    assert_eq!(fs::read(&file_root).unwrap(), b"file");

    let occupied_root = temp.path().join("blobs-occupied");
    fs::create_dir_all(&occupied_root).unwrap();
    fs::write(occupied_root.join("sha256"), b"file").unwrap();
    let error = BlobStore::open(occupied_root).unwrap_err();
    assert!(matches!(error, StoreError::CreateDirectory { .. }));
}

#[test]
fn blob_store_uses_store_blobs_directory() {
    let temp = tempdir().unwrap();
    let store = Store::open(temp.path().join("home")).unwrap();
    let blobs = BlobStore::open(store.blobs_dir().to_path_buf()).unwrap();
    assert_eq!(blobs.root(), store.blobs_dir());
    let meta = blobs.put_bytes(b"hello").unwrap();
    assert!(
        store
            .blobs_dir()
            .join("sha256")
            .join(&meta.sha256)
            .is_file()
    );
}

#[test]
fn put_bytes_stores_empty_and_nonempty_and_deduplicates() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("blobs");
    let blobs = BlobStore::open(root.clone()).unwrap();

    let empty = blobs.put_bytes(b"").unwrap();
    assert_eq!(
        empty,
        BlobMeta {
            sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string(),
            size: 0,
        }
    );
    assert!(fs::read(blobs.path_for(&empty.sha256)).unwrap().is_empty());

    let content = b"hello";
    let first = blobs.put_bytes(content).unwrap();
    assert_eq!(
        first,
        BlobMeta {
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".to_string(),
            size: 5,
        }
    );
    assert_eq!(fs::read(blobs.path_for(&first.sha256)).unwrap(), content);

    let again = blobs.put_bytes(content).unwrap();
    assert_eq!(again, first);

    let different = blobs.put_bytes(b"hello world").unwrap();
    assert_ne!(different.sha256, first.sha256);
    assert_eq!(different.size, 11);
    assert_eq!(
        fs::read(blobs.path_for(&different.sha256)).unwrap(),
        b"hello world"
    );

    let mut expected = vec![
        empty.sha256.clone(),
        first.sha256.clone(),
        different.sha256.clone(),
    ];
    expected.sort();
    assert_eq!(entries(&root.join("sha256")), expected);
    assert_eq!(entries(&root), vec!["sha256".to_string()]);
}

#[test]
fn put_bytes_rejects_existing_target_with_wrong_content() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("blobs");
    let blobs = BlobStore::open(root.clone()).unwrap();
    let content = b"hello";
    let sha256 = sha256_hex(content);
    let target = blobs.path_for(&sha256);
    let existing = b"preexisting-blob-of-different-length";
    fs::write(&target, existing).unwrap();

    let error = blobs.put_bytes(content).unwrap_err();
    match error {
        StoreError::DigestMismatch {
            path,
            expected,
            actual,
        } => {
            assert_eq!(path, target);
            assert_eq!(expected, sha256);
            assert_eq!(actual, sha256_hex(existing));
        }
        other => panic!("expected digest mismatch, got {other:?}"),
    }
    assert_eq!(fs::read(&target).unwrap(), existing);
    assert_eq!(entries(&root.join("sha256")), vec![sha256]);
}

#[test]
fn put_bytes_accepts_existing_target_with_matching_content() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("blobs");
    let blobs = BlobStore::open(root.clone()).unwrap();
    let content = b"hello";
    let sha256 = sha256_hex(content);
    let target = blobs.path_for(&sha256);
    fs::write(&target, content).unwrap();

    let meta = blobs.put_bytes(content).unwrap();
    assert_eq!(
        meta,
        BlobMeta {
            sha256: sha256.clone(),
            size: content.len() as u64,
        }
    );
    assert_eq!(fs::read(&target).unwrap(), content);
    assert_eq!(entries(&root.join("sha256")), vec![sha256]);
}

#[test]
fn put_file_streams_content_preserves_source_and_deduplicates() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("blobs");
    let blobs = BlobStore::open(root.clone()).unwrap();
    let source_dir = temp.path().join("weights");
    fs::create_dir_all(&source_dir).unwrap();
    let source_path = source_dir.join("model-q4.gguf");
    let content: Vec<u8> = (0..200_000).map(|index| (index % 251) as u8).collect();
    fs::write(&source_path, &content).unwrap();
    let expected_sha = sha256_hex(&content);

    let first = blobs.put_file(&source_path).unwrap();
    assert_eq!(
        first,
        BlobMeta {
            sha256: expected_sha.clone(),
            size: content.len() as u64,
        }
    );
    assert_eq!(fs::read(blobs.path_for(&expected_sha)).unwrap(), content);
    assert_eq!(fs::read(&source_path).unwrap(), content);
    assert!(source_path.is_file());

    let again = blobs.put_file(&source_path).unwrap();
    assert_eq!(again, first);
    assert_eq!(entries(&root.join("sha256")), vec![expected_sha.clone()]);
    assert_eq!(entries(&root), vec!["sha256".to_string()]);

    let second_source = source_dir.join("other.bin");
    let other = b"tiny-model-content";
    fs::write(&second_source, other).unwrap();
    let second = blobs.put_file(&second_source).unwrap();
    assert_eq!(
        second,
        BlobMeta {
            sha256: "4f24d856623e2c8d7af2ac17a741d9bc0fea7661cb4404028c9feedc9ab85ae2".to_string(),
            size: other.len() as u64,
        }
    );
    assert!(second_source.is_file());
    assert_eq!(fs::read(&second_source).unwrap(), other);

    let mut expected = vec![expected_sha, second.sha256.clone()];
    expected.sort();
    assert_eq!(entries(&root.join("sha256")), expected);
}

#[test]
fn put_file_missing_or_directory_source_fails_without_temp_files() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("blobs");
    let blobs = BlobStore::open(root.clone()).unwrap();
    let missing = temp.path().join("missing.bin");
    let error = blobs.put_file(&missing).unwrap_err();
    assert!(matches!(error, StoreError::ReadFile { .. }));
    assert!(error.to_string().contains("missing.bin"));
    assert!(entries(&root.join("sha256")).is_empty());

    let directory = temp.path().join("directory");
    fs::create_dir_all(&directory).unwrap();
    let error = blobs.put_file(&directory).unwrap_err();
    assert!(matches!(error, StoreError::ReadFile { .. }));
    assert!(error.to_string().contains("directory"));
    assert!(entries(&root.join("sha256")).is_empty());
    assert_eq!(entries(&root), vec!["sha256".to_string()]);
}

#[test]
fn put_bytes_rejects_existing_directory_target_and_leaves_no_temp_files() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("blobs");
    let blobs = BlobStore::open(root.clone()).unwrap();
    let content = b"hello";
    let sha256 = sha256_hex(content);
    let target = blobs.path_for(&sha256);
    fs::create_dir(&target).unwrap();

    for error in [
        blobs.verify(&sha256).unwrap_err(),
        blobs.put_bytes(content).unwrap_err(),
    ] {
        match error {
            StoreError::DigestMismatch {
                path,
                expected,
                actual,
            } => {
                assert_eq!(path, target);
                assert_eq!(expected, sha256);
                assert_eq!(actual, "not a regular file");
            }
            other => panic!("expected digest mismatch, got {other:?}"),
        }
    }
    assert!(target.is_dir());
    assert_eq!(entries(&root.join("sha256")), vec![sha256]);
}

#[test]
fn contains_and_size_of_handle_valid_invalid_and_missing() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("blobs");
    let blobs = BlobStore::open(root).unwrap();
    let missing = "a".repeat(64);
    assert!(!blobs.contains(&missing));
    assert_eq!(blobs.size_of(&missing), None);

    let invalid = vec![
        String::new(),
        "abc".to_string(),
        "0".repeat(63),
        "0".repeat(65),
        "A".repeat(64),
        format!("{}g", "0".repeat(63)),
        "../escape".to_string(),
        "/absolute".to_string(),
    ];
    for value in &invalid {
        assert!(
            !blobs.contains(value),
            "expected invalid hash to be rejected: {value}"
        );
        assert_eq!(blobs.size_of(value), None);
    }

    let meta = blobs.put_bytes(b"hello").unwrap();
    assert!(blobs.contains(&meta.sha256));
    assert_eq!(blobs.size_of(&meta.sha256), Some(5));

    let absent = "0".repeat(64);
    assert!(!blobs.contains(&absent));
    assert_eq!(blobs.size_of(&absent), None);

    let directory_hash = "b".repeat(64);
    fs::create_dir(blobs.path_for(&directory_hash)).unwrap();
    assert!(!blobs.contains(&directory_hash));
    assert_eq!(blobs.size_of(&directory_hash), None);
}

#[test]
fn put_file_rejects_existing_target_with_wrong_content() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("blobs");
    let blobs = BlobStore::open(root.clone()).unwrap();
    let source_dir = temp.path().join("weights");
    fs::create_dir_all(&source_dir).unwrap();
    let source_path = source_dir.join("model-q4.gguf");
    let content = b"hello";
    fs::write(&source_path, content).unwrap();
    let sha256 = sha256_hex(content);
    let target = blobs.path_for(&sha256);
    let existing = b"preexisting-blob-of-different-length";
    fs::write(&target, existing).unwrap();

    let error = blobs.put_file(&source_path).unwrap_err();
    match error {
        StoreError::DigestMismatch {
            path,
            expected,
            actual,
        } => {
            assert_eq!(path, target);
            assert_eq!(expected, sha256);
            assert_eq!(actual, sha256_hex(existing));
        }
        other => panic!("expected digest mismatch, got {other:?}"),
    }
    assert_eq!(fs::read(&target).unwrap(), existing);
    assert_eq!(entries(&root.join("sha256")), vec![sha256]);
    assert_eq!(fs::read(&source_path).unwrap(), content);
}

#[test]
fn verify_returns_meta_for_matching_regular_file() {
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let meta = blobs.put_bytes(b"hello").unwrap();
    assert_eq!(blobs.verify(&meta.sha256).unwrap(), Some(meta.clone()));
    assert_eq!(blobs.size_of(&meta.sha256), Some(5));
    assert!(blobs.contains(&meta.sha256));
    let other = sha256_hex(b"hello world");
    assert_eq!(blobs.verify(&other).unwrap(), None);
}

#[test]
fn verify_returns_none_for_invalid_digest_and_missing_blob() {
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let invalid = vec![
        String::new(),
        "abc".to_string(),
        "0".repeat(63),
        "0".repeat(65),
        "A".repeat(64),
        "../escape".to_string(),
    ];
    for value in &invalid {
        assert_eq!(blobs.verify(value).unwrap(), None);
    }
    let missing = "a".repeat(64);
    assert_eq!(blobs.verify(&missing).unwrap(), None);
    assert_eq!(blobs.size_of(&missing), None);
    assert!(!blobs.contains(&missing));
}

#[test]
fn verify_reports_mismatch_with_actual_hash() {
    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let expected = sha256_hex(b"expected-content");
    let actual_content = b"tampered-content";
    let target = blobs.path_for(&expected);
    fs::write(&target, actual_content).unwrap();

    let error = blobs.verify(&expected).unwrap_err();
    let message = error.to_string();
    match error {
        StoreError::DigestMismatch {
            path,
            expected: expected_field,
            actual,
        } => {
            assert_eq!(path, target);
            assert_eq!(expected_field, expected);
            assert_eq!(actual, sha256_hex(actual_content));
        }
        other => panic!("expected digest mismatch, got {other:?}"),
    }
    assert_eq!(
        message,
        format!(
            "blob {} does not match expected sha256 {} (actual {})",
            target.display(),
            expected,
            sha256_hex(actual_content)
        )
    );
    assert_eq!(fs::read(&target).unwrap(), actual_content);
}

#[cfg(unix)]
#[test]
fn verify_and_size_of_reject_symlinks() {
    use std::os::unix::fs::symlink;

    let temp = tempdir().unwrap();
    let blobs = BlobStore::open(temp.path().join("blobs")).unwrap();
    let content = b"hello";
    let sha256 = sha256_hex(content);
    let source = temp.path().join("source.bin");
    fs::write(&source, content).unwrap();
    let target = blobs.path_for(&sha256);
    symlink(&source, &target).unwrap();

    assert_eq!(blobs.size_of(&sha256), None);
    assert!(!blobs.contains(&sha256));
    let error = blobs.verify(&sha256).unwrap_err();
    let message = error.to_string();
    match error {
        StoreError::DigestMismatch {
            path,
            expected,
            actual,
        } => {
            assert_eq!(path, target);
            assert_eq!(expected, sha256);
            assert_eq!(actual, "not a regular file");
        }
        other => panic!("expected digest mismatch, got {other:?}"),
    }
    assert!(message.contains("not a regular file"));
    assert_eq!(fs::read(&target).unwrap(), content);
    assert!(
        fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}
