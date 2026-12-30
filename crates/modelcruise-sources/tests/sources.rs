use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use modelcruise_core::sources_config::{SourceEntry, SourcesFile};
use modelcruise_sources::sources::{
    SourcesError, add_source, list_sources, read_sources, registry_root, remove_source,
    update_source, write_sources,
};
use modelcruise_store::Store;
use tempfile::{TempDir, tempdir};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-q"]);
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(repo, &["config", "user.name", "Example"]);
    git(repo, &["config", "user.email", "example@example.com"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
    git(repo, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    git(
        repo,
        &["config", "uploadpack.allowReachableSHA1InWant", "true"],
    );
}

fn commit_file(repo: &Path, relative: &str, content: &str, message: &str) -> String {
    let path = repo.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, content).unwrap();
    git(repo, &["add", relative]);
    git(repo, &["commit", "-q", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

fn test_store() -> (TempDir, Store) {
    let temp = tempdir().unwrap();
    let store = Store::open(temp.path().join("home")).unwrap();
    (temp, store)
}

fn entry(id: &str, git: &str) -> SourceEntry {
    SourceEntry {
        id: id.to_string(),
        git: git.to_string(),
        r#ref: None,
        root: None,
    }
}

fn repo_path(repo: &Path) -> String {
    repo.to_string_lossy().into_owned()
}

fn entry_names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn sources_file_roundtrip_and_defaults() {
    let (_temp, store) = test_store();
    let empty = read_sources(&store).unwrap();
    assert_eq!(
        empty,
        SourcesFile {
            schema: 1,
            sources: Vec::new(),
        }
    );
    let file = SourcesFile {
        schema: 1,
        sources: vec![
            SourceEntry {
                id: "first".to_string(),
                git: "https://git.example.com/first.git".to_string(),
                r#ref: Some("main".to_string()),
                root: Some("registry".to_string()),
            },
            SourceEntry {
                id: "second".to_string(),
                git: "https://git.example.com/second.git".to_string(),
                r#ref: None,
                root: None,
            },
        ],
    };
    write_sources(&store, &file).unwrap();
    let path = store.root().join("sources.toml");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("[[sources]]"));
    assert_eq!(text.matches("ref =").count(), 1);
    assert_eq!(text.matches("root =").count(), 1);
    assert_eq!(read_sources(&store).unwrap(), file);

    let invalid_file = SourcesFile {
        schema: 2,
        sources: Vec::new(),
    };
    let error = write_sources(&store, &invalid_file).unwrap_err();
    assert!(matches!(&error, SourcesError::Invalid { .. }));

    fs::write(&path, "schema = [").unwrap();
    let error = read_sources(&store).unwrap_err();
    assert!(matches!(&error, SourcesError::Invalid { .. }));

    fs::write(
        &path,
        "schema = 1\n[[sources]]\nid = \"Bad\"\ngit = \"https://git.example.com/bad.git\"\n",
    )
    .unwrap();
    let error = read_sources(&store).unwrap_err();
    assert!(matches!(&error, SourcesError::Invalid { .. }));

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let error = read_sources(&store).unwrap_err();
    assert!(matches!(&error, SourcesError::Read { .. }));
}

#[tokio::test]
async fn add_list_update_and_remove_source_with_local_repo() {
    let (temp, store) = test_store();
    let repo: PathBuf = temp.path().join("source-repo");
    init_repo(&repo);
    let first_commit = commit_file(&repo, "model.txt", "v1", "initial");

    let added = add_source(&store, entry("example-source", &repo_path(&repo)))
        .await
        .unwrap();
    assert_eq!(added.id, "example-source");
    assert!(added.cached);
    assert_eq!(added.commit.as_deref(), Some(first_commit.as_str()));
    assert_eq!(added.r#ref, None);
    assert_eq!(added.root, None);

    let cache = store.sources_dir().join("example-source");
    assert!(cache.join(".git").is_dir());
    assert_eq!(fs::read_to_string(cache.join("model.txt")).unwrap(), "v1");
    let listed = list_sources(&store).await.unwrap();
    assert_eq!(listed, vec![added.clone()]);

    let second_commit = commit_file(&repo, "model.txt", "v2", "second");
    assert_ne!(second_commit, first_commit);
    let updated = update_source(&store, "example-source").await.unwrap();
    assert_eq!(updated.commit.as_deref(), Some(second_commit.as_str()));
    assert_eq!(fs::read_to_string(cache.join("model.txt")).unwrap(), "v2");

    let removed = remove_source(&store, "example-source").await.unwrap();
    assert!(removed.cached);
    assert_eq!(removed.commit.as_deref(), Some(second_commit.as_str()));
    assert!(!cache.exists());
    assert!(list_sources(&store).await.unwrap().is_empty());
    assert!(read_sources(&store).unwrap().sources.is_empty());
    assert!(entry_names(store.sources_dir()).is_empty());

    let error = remove_source(&store, "example-source").await.unwrap_err();
    assert!(matches!(&error, SourcesError::NotFound { .. }));
    let error = update_source(&store, "example-source").await.unwrap_err();
    assert!(matches!(&error, SourcesError::NotFound { .. }));
}

#[tokio::test]
async fn add_source_with_branch_ref_clones_requested_branch() {
    let (temp, store) = test_store();
    let repo = temp.path().join("branch-repo");
    init_repo(&repo);
    let main_commit = commit_file(&repo, "model.txt", "main", "main commit");
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    let feature_commit = commit_file(&repo, "model.txt", "feature", "feature commit");
    assert_ne!(main_commit, feature_commit);

    let mut requested = entry("branch-source", &repo_path(&repo));
    requested.r#ref = Some("feature".to_string());
    let summary = add_source(&store, requested).await.unwrap();
    assert_eq!(summary.r#ref.as_deref(), Some("feature"));
    assert!(summary.cached);
    assert_eq!(summary.commit.as_deref(), Some(feature_commit.as_str()));
    let cache = store.sources_dir().join("branch-source");
    assert_eq!(git(&cache, &["rev-parse", "HEAD"]), feature_commit);
    assert_eq!(
        fs::read_to_string(cache.join("model.txt")).unwrap(),
        "feature"
    );
}

#[tokio::test]
async fn add_source_with_commit_sha_ref_falls_back_to_fetch() {
    let (temp, store) = test_store();
    let repo = temp.path().join("sha-repo");
    init_repo(&repo);
    let commit = commit_file(&repo, "model.txt", "sha", "commit");

    let mut requested = entry("sha-source", &repo_path(&repo));
    requested.r#ref = Some(commit.clone());
    let summary = add_source(&store, requested).await.unwrap();
    assert!(summary.cached);
    assert_eq!(summary.commit.as_deref(), Some(commit.as_str()));
    let cache = store.sources_dir().join("sha-source");
    assert_eq!(fs::read_to_string(cache.join("model.txt")).unwrap(), "sha");
}

#[tokio::test]
async fn add_source_rejects_duplicates_and_invalid_entries() {
    let (temp, store) = test_store();
    let repo = temp.path().join("duplicate-repo");
    init_repo(&repo);
    commit_file(&repo, "model.txt", "v1", "initial");
    let valid = entry("dup-source", &repo_path(&repo));
    add_source(&store, valid.clone()).await.unwrap();

    let error = add_source(&store, valid).await.unwrap_err();
    assert!(matches!(&error, SourcesError::AlreadyExists { .. }));

    let invalid_id = entry("Bad Id", &repo_path(&repo));
    let error = add_source(&store, invalid_id).await.unwrap_err();
    assert!(matches!(&error, SourcesError::Invalid { .. }));

    let mut blank_git = entry("blank-git", &repo_path(&repo));
    blank_git.git = "   ".to_string();
    let error = add_source(&store, blank_git).await.unwrap_err();
    assert!(matches!(&error, SourcesError::Invalid { .. }));

    let mut blank_root = entry("blank-root", &repo_path(&repo));
    blank_root.root = Some("   ".to_string());
    let error = add_source(&store, blank_root).await.unwrap_err();
    assert!(matches!(&error, SourcesError::Invalid { .. }));

    assert_eq!(
        entry_names(store.sources_dir()),
        vec!["dup-source".to_string()]
    );
    assert_eq!(read_sources(&store).unwrap().sources.len(), 1);
}

#[tokio::test]
async fn add_source_maps_git_failure_and_cleans_staging() {
    let (temp, store) = test_store();
    let missing_repo = temp.path().join("does-not-exist");
    let error = add_source(&store, entry("missing-source", &repo_path(&missing_repo)))
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, SourcesError::Git { id, operation, .. } if id == "missing-source" && operation == "clone"),
        "unexpected error: {message}"
    );
    assert!(!message.is_empty());
    assert!(entry_names(store.sources_dir()).is_empty());
    assert!(list_sources(&store).await.unwrap().is_empty());

    let mut with_ref = entry("missing-ref-source", &repo_path(&missing_repo));
    with_ref.r#ref = Some("main".to_string());
    let error = add_source(&store, with_ref).await.unwrap_err();
    assert!(matches!(&error, SourcesError::Git { .. }));
    assert!(entry_names(store.sources_dir()).is_empty());
}

#[tokio::test]
async fn update_source_requires_cache_and_reports_missing() {
    let (_temp, store) = test_store();
    let file = SourcesFile {
        schema: 1,
        sources: vec![entry("orphan-source", "https://git.example.com/orphan.git")],
    };
    write_sources(&store, &file).unwrap();
    let error = update_source(&store, "orphan-source").await.unwrap_err();
    assert!(
        matches!(&error, SourcesError::Cache { id, .. } if id == "orphan-source"),
        "unexpected error: {error}"
    );
    fs::create_dir_all(store.sources_dir().join("orphan-source")).unwrap();
    let error = update_source(&store, "orphan-source").await.unwrap_err();
    assert!(matches!(&error, SourcesError::Cache { .. }));
    let error = update_source(&store, "missing-source").await.unwrap_err();
    assert!(matches!(&error, SourcesError::NotFound { .. }));
    let error = remove_source(&store, "missing-source").await.unwrap_err();
    assert!(matches!(&error, SourcesError::NotFound { .. }));
}

#[tokio::test]
async fn update_source_maps_fetch_failure() {
    let (temp, store) = test_store();
    let repo = temp.path().join("fetch-failure-repo");
    init_repo(&repo);
    let first_commit = commit_file(&repo, "model.txt", "v1", "initial");
    let added = add_source(&store, entry("failing-source", &repo_path(&repo)))
        .await
        .unwrap();
    assert_eq!(added.commit.as_deref(), Some(first_commit.as_str()));
    fs::remove_dir_all(&repo).unwrap();

    let error = update_source(&store, "failing-source").await.unwrap_err();
    assert!(
        matches!(&error, SourcesError::Git { id, operation, .. } if id == "failing-source" && operation == "fetch"),
        "unexpected error: {error}"
    );
    let summary = list_sources(&store).await.unwrap();
    assert_eq!(summary.len(), 1);
    assert!(summary[0].cached);
    assert_eq!(summary[0].commit.as_deref(), Some(first_commit.as_str()));
}

#[tokio::test]
async fn list_sources_preserves_order_and_reports_cache_state() {
    let (_temp, store) = test_store();
    let file = SourcesFile {
        schema: 1,
        sources: vec![
            entry("zeta", "https://git.example.com/zeta.git"),
            entry("alpha", "https://git.example.com/alpha.git"),
        ],
    };
    write_sources(&store, &file).unwrap();
    fs::create_dir_all(store.sources_dir().join("zeta")).unwrap();
    fs::create_dir_all(store.sources_dir().join("alpha").join(".git")).unwrap();
    let listed = list_sources(&store).await.unwrap();
    let ids: Vec<&str> = listed.iter().map(|summary| summary.id.as_str()).collect();
    assert_eq!(ids, vec!["zeta", "alpha"]);
    assert!(!listed[0].cached);
    assert_eq!(listed[0].commit, None);
    assert!(listed[1].cached);
    assert_eq!(listed[1].commit, None);
}

#[test]
fn registry_root_validates_and_joins_contained_root() {
    let (_temp, store) = test_store();
    let cache = store.sources_dir().join("example-source");
    let mut base = entry("example-source", "https://git.example.com/example.git");
    assert_eq!(registry_root(&store, &base).unwrap(), cache);
    base.root = Some(".".to_string());
    assert_eq!(registry_root(&store, &base).unwrap(), cache);
    base.root = Some("registry".to_string());
    assert_eq!(
        registry_root(&store, &base).unwrap(),
        cache.join("registry")
    );
    base.root = Some("./nested/./registry".to_string());
    assert_eq!(
        registry_root(&store, &base).unwrap(),
        cache.join("nested").join("registry")
    );
    for root in [
        "",
        "   ",
        "/absolute",
        "../escape",
        "sub/../../escape",
        "C:/escape",
        "a\\b",
    ] {
        base.root = Some(root.to_string());
        let error = registry_root(&store, &base).unwrap_err();
        assert!(
            matches!(&error, SourcesError::Cache { .. }),
            "unexpected error for root {root:?}: {error}"
        );
    }
}

#[tokio::test]
async fn add_source_rejects_option_like_refs() {
    let (temp, store) = test_store();
    let repo = temp.path().join("ref-repo");
    init_repo(&repo);
    commit_file(&repo, "model.txt", "v1", "initial");
    for reference in ["--upload-pack=evil", "-x"] {
        let mut requested = entry("bad-ref", &repo_path(&repo));
        requested.r#ref = Some(reference.to_string());
        let error = add_source(&store, requested).await.unwrap_err();
        let message = error.to_string();
        assert!(
            matches!(&error, SourcesError::Invalid { .. }),
            "unexpected error: {message}"
        );
        assert!(message.contains("ref"), "unexpected message: {message}");
        assert!(!store.sources_dir().join("bad-ref").exists());
    }
    assert!(entry_names(store.sources_dir()).is_empty());
    assert!(!store.root().join("sources.toml").exists());
}

#[tokio::test]
async fn update_source_rejects_option_like_ref_from_file() {
    let (temp, store) = test_store();
    let missing_repo = temp.path().join("missing-repo");
    let mut crafted = entry("option-ref", &repo_path(&missing_repo));
    crafted.r#ref = Some("--upload-pack=evil".to_string());
    let file = SourcesFile {
        schema: 1,
        sources: vec![crafted],
    };
    write_sources(&store, &file).unwrap();
    fs::create_dir_all(store.sources_dir().join("option-ref").join(".git")).unwrap();
    let error = update_source(&store, "option-ref").await.unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, SourcesError::Invalid { .. }),
        "unexpected error: {message}"
    );
    assert!(message.contains("ref"), "unexpected message: {message}");
}

#[tokio::test]
async fn add_source_rejects_ext_remote_helper() {
    let (temp, store) = test_store();
    let marker = temp.path().join("ext-marker");
    let remote = format!("ext::sh -c 'touch {}'", marker.display());
    let error = add_source(&store, entry("ext-source", &remote))
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(
            &error,
            SourcesError::Git { .. } | SourcesError::Invalid { .. }
        ),
        "unexpected error: {message}"
    );
    assert!(!marker.exists(), "remote helper created marker");
    assert!(!store.sources_dir().join("ext-source").exists());
    assert!(entry_names(store.sources_dir()).is_empty());
    assert!(read_sources(&store).unwrap().sources.is_empty());
}
