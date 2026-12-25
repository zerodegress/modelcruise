use std::fs;
use std::io::{Cursor, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use mc_core::config::parse_toml;
use mc_core::package::PackageManifest;
use mc_sources::packages::{PackagesError, find_installed, install_engine_package, list_installed};
use semver::Version;
use sha2::{Digest, Sha256};
use tempfile::{TempDir, tempdir};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DRIVER_TEXT: &str = r#"
schema = 1
kind = "driver"
name = "tiny-driver"
version = "0.5.0"
entrypoint = "tiny-driver"
protocol = "openai-http"
wraps = [{ engine = "tiny-engine", version = ">=0.2.0, <0.3.0" }]

[source]
kind = "local"
path = "drivers/tiny-driver"
"#;

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn manifest(text: &str) -> PackageManifest {
    parse_toml::<PackageManifest>(text).unwrap()
}

fn local_package_text(
    name: &str,
    version: &str,
    entrypoint: Option<&str>,
    path: &str,
    sha256: Option<&str>,
) -> String {
    let mut text = String::new();
    text.push_str("schema = 1\nkind = \"engine\"\n");
    text.push_str(&format!("name = \"{name}\"\n"));
    text.push_str(&format!("version = \"{version}\"\n"));
    if let Some(entrypoint) = entrypoint {
        text.push_str(&format!("entrypoint = \"{entrypoint}\"\n"));
    }
    text.push_str(
        "variant = \"cpu\"\nprovides = [{ engine = \"tiny-engine\", version = \"b5140\" }]\n\n[source]\nkind = \"local\"\n",
    );
    text.push_str(&format!("path = \"{path}\"\n"));
    if let Some(sha256) = sha256 {
        text.push_str(&format!("sha256 = \"{sha256}\"\n"));
    }
    text
}

fn forgejo_package_text(
    name: &str,
    version: &str,
    entrypoint: &str,
    server: &str,
    asset: &str,
    sha256: &str,
) -> String {
    let mut text = String::new();
    text.push_str("schema = 1\nkind = \"engine\"\n");
    text.push_str(&format!("name = \"{name}\"\n"));
    text.push_str(&format!("version = \"{version}\"\n"));
    text.push_str(&format!("entrypoint = \"{entrypoint}\"\n"));
    text.push_str(
        "variant = \"cpu\"\nprovides = [{ engine = \"tiny-engine\", version = \"b5140\" }]\n\n[source]\nkind = \"forgejo-release\"\n",
    );
    text.push_str(&format!("server = \"{server}\"\n"));
    text.push_str("repo = \"example/tiny-engine\"\ntag = \"v1.0.0\"\n");
    text.push_str(&format!("asset = \"{asset}\"\n"));
    text.push_str(&format!("sha256 = \"{sha256}\"\n"));
    text
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn fs_entries(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn tar_bytes(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for &(path, data, mode) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(mode);
        header.set_mtime(0);
        builder.append_data(&mut header, path, data).unwrap();
    }
    builder.into_inner().unwrap()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn tar_gz(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    gzip(&tar_bytes(entries))
}

fn zip_bytes(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, data, mode) in entries {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(mode);
        writer.start_file(name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[derive(Clone, Copy)]
struct RawEntry<'a> {
    path: &'a [u8],
    kind: tar::EntryType,
    mode: u32,
    data: &'a [u8],
    link: Option<&'a [u8]>,
}

fn raw_tar(entries: &[RawEntry<'_>]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for entry in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry.kind);
        header.set_size(entry.data.len() as u64);
        header.set_mode(entry.mode);
        header.set_mtime(0);
        {
            let old = header.as_old_mut();
            old.name.fill(0);
            old.name[..entry.path.len()].copy_from_slice(entry.path);
            if let Some(link) = entry.link {
                old.linkname.fill(0);
                old.linkname[..link.len()].copy_from_slice(link);
            }
        }
        header.set_cksum();
        builder.append(&header, entry.data).unwrap();
    }
    builder.into_inner().unwrap()
}

fn local_archive_fixture(
    temp: &TempDir,
    package_name: &str,
) -> (PathBuf, PathBuf, PackageManifest, String) {
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive = tar_gz(&[
        (
            "bin/tiny-engine",
            b"#!/bin/sh\necho tiny\n".as_slice(),
            0o755,
        ),
        ("share/data.txt", b"data".as_slice(), 0o644),
    ]);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/tiny-engine.tar.gz";
    write_file(&registry.join(relative), &archive);
    let text = local_package_text(
        package_name,
        "2026.12.0",
        Some("bin/tiny-engine"),
        relative,
        Some(&sha),
    );
    (registry, packages, manifest(&text), sha)
}

#[tokio::test]
async fn local_tar_gz_install_records_digest_and_executable() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive = tar_gz(&[
        (
            "bin/tiny-engine",
            b"#!/bin/sh\necho tiny\n".as_slice(),
            0o755,
        ),
        ("share/data.txt", b"data".as_slice(), 0o644),
    ]);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/tiny-engine-2026.12.0.tar.gz";
    write_file(&registry.join(relative), &archive);
    let text = local_package_text(
        "tiny-engine",
        "2026.12.0",
        Some("bin/tiny-engine"),
        relative,
        Some(&sha.to_uppercase()),
    );
    let package_manifest = manifest(&text);

    let result = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!result.already_installed);
    let package = result.package;
    assert_eq!(package.name, "tiny-engine");
    assert_eq!(package.version, Version::parse("2026.12.0").unwrap());
    assert_eq!(package.variant.as_deref(), Some("cpu"));
    assert_eq!(package.provides, package_manifest.provides);
    assert_eq!(package.entrypoint.as_deref(), Some("bin/tiny-engine"));
    assert_eq!(package.digest, format!("sha256:{sha}"));

    let target = packages.join("engine/tiny-engine/2026.12.0");
    let entrypoint = package.entrypoint_path().unwrap();
    assert_eq!(entrypoint, target.join("files/bin/tiny-engine"));
    assert_eq!(
        fs::read_to_string(&entrypoint).unwrap(),
        "#!/bin/sh\necho tiny\n"
    );
    let mode = fs::metadata(&entrypoint).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0);
    let data_path = target.join("files/share/data.txt");
    let data_mode = fs::metadata(&data_path).unwrap().permissions().mode();
    assert_eq!(data_mode & 0o111, 0);
    assert_eq!(fs::read(&data_path).unwrap(), b"data");
    assert_eq!(
        fs_entries(&target),
        vec!["files".to_string(), "install.json".to_string()]
    );
    assert_eq!(
        fs_entries(target.parent().unwrap()),
        vec!["2026.12.0".to_string()]
    );

    let record_text = fs::read_to_string(target.join("install.json")).unwrap();
    let record: serde_json::Value = serde_json::from_str(&record_text).unwrap();
    let record_object = record.as_object().unwrap();
    assert_eq!(record_object.len(), 7);
    assert_eq!(record["schema"], serde_json::json!(1));
    assert_eq!(record["name"], "tiny-engine");
    assert_eq!(record["version"], "2026.12.0");
    assert_eq!(record["variant"], "cpu");
    assert_eq!(
        record["provides"],
        serde_json::json!([{"engine": "tiny-engine", "version": "b5140"}])
    );
    assert_eq!(record["entrypoint"], "bin/tiny-engine");
    assert_eq!(record["digest"], format!("sha256:{sha}"));

    let serialized = serde_json::to_value(&package).unwrap();
    let object = serialized.as_object().unwrap();
    let mut keys: Vec<&str> = object.keys().map(|key| key.as_str()).collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "digest",
            "entrypoint",
            "name",
            "provides",
            "variant",
            "version"
        ]
    );
    assert_eq!(serialized["version"], "2026.12.0");
}

#[tokio::test]
async fn already_installed_reuses_record_and_reinstalls_corrupt() {
    let temp = tempdir().unwrap();
    let (registry, packages, package_manifest, sha) = local_archive_fixture(&temp, "tiny-engine");
    let first = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!first.already_installed);
    let second = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(second.already_installed);
    assert_eq!(second.package, first.package);

    let target = packages.join("engine/tiny-engine/2026.12.0");
    fs::write(target.join("install.json"), "not json").unwrap();
    let third = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!third.already_installed);
    assert_eq!(third.package.digest, format!("sha256:{sha}"));
    let entrypoint = third.package.entrypoint_path().unwrap();
    assert!(entrypoint.is_file());

    fs::remove_file(&entrypoint).unwrap();
    let fourth = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!fourth.already_installed);
    assert!(fourth.package.entrypoint_path().unwrap().is_file());
}

#[tokio::test]
async fn local_zip_install_marks_entrypoint_executable() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive = zip_bytes(&[
        ("bin/engine", b"zip-engine".as_slice(), 0o644),
        ("share/notes.txt", b"notes".as_slice(), 0o644),
    ]);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/engine.zip";
    write_file(&registry.join(relative), &archive);
    let package_manifest = manifest(&local_package_text(
        "zip-engine",
        "1.2.3",
        Some("bin/engine"),
        relative,
        Some(&sha),
    ));
    let result = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    let package = result.package;
    assert_eq!(package.digest, format!("sha256:{sha}"));
    let entrypoint = package.entrypoint_path().unwrap();
    assert_eq!(fs::read_to_string(&entrypoint).unwrap(), "zip-engine");
    let mode = fs::metadata(&entrypoint).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0);
    let target = packages.join("engine/zip-engine/1.2.3");
    assert_eq!(
        fs::read_to_string(target.join("files/share/notes.txt")).unwrap(),
        "notes"
    );
    assert_eq!(
        fs_entries(&target),
        vec!["files".to_string(), "install.json".to_string()]
    );
}

#[tokio::test]
async fn local_tar_zst_install_succeeds() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let tar = tar_bytes(&[("bin/engine", b"zst-engine".as_slice(), 0o755)]);
    let archive = zstd::stream::encode_all(tar.as_slice(), 3).unwrap();
    let sha = sha256_hex(&archive);
    let relative = "artifacts/engine.tar.zst";
    write_file(&registry.join(relative), &archive);
    let package_manifest = manifest(&local_package_text(
        "zst-engine",
        "2.0.0",
        Some("bin/engine"),
        relative,
        Some(&sha),
    ));
    let result = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!result.already_installed);
    let entrypoint = result.package.entrypoint_path().unwrap();
    assert_eq!(fs::read_to_string(&entrypoint).unwrap(), "zst-engine");
    let mode = fs::metadata(&entrypoint).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0);
}

#[tokio::test]
async fn local_checksum_mismatch_reports_expected_and_actual() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive = tar_gz(&[("bin/engine", b"engine".as_slice(), 0o755)]);
    let actual = sha256_hex(&archive);
    let relative = "artifacts/engine.tar.gz";
    write_file(&registry.join(relative), &archive);
    let expected = "0".repeat(64);
    let package_manifest = manifest(&local_package_text(
        "tiny-engine",
        "1.0.0",
        Some("bin/engine"),
        relative,
        Some(&expected),
    ));
    let error = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains(relative));
    match error {
        PackagesError::ChecksumMismatch {
            url,
            expected: error_expected,
            actual: error_actual,
        } => {
            assert_eq!(url, relative);
            assert_eq!(error_expected, expected);
            assert_eq!(error_actual, actual);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
    assert!(list_installed(&packages).unwrap().is_empty());
}

#[tokio::test]
async fn local_path_escape_missing_and_absolute_are_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    write_file(&temp.path().join("outside.tar.gz"), b"not an archive");
    let cases = [
        ("../outside.tar.gz", None),
        ("artifacts/../outside.tar.gz", None),
        ("/absolute/archive.tar.gz", None),
        ("artifacts/missing.tar.gz", None),
    ];
    for (path, sha) in cases {
        let package_manifest = manifest(&local_package_text(
            "missing-artifact",
            "1.0.0",
            Some("bin/engine"),
            path,
            sha,
        ));
        let error = install_engine_package(&package_manifest, &registry, &packages)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, PackagesError::Source { .. }),
            "unexpected error for {path}: {error}"
        );
        assert!(!packages.join("engine/missing-artifact/1.0.0").exists());
    }
    assert_eq!(
        fs::read(temp.path().join("outside.tar.gz")).unwrap(),
        b"not an archive"
    );
    assert!(list_installed(&packages).unwrap().is_empty());
}

#[tokio::test]
async fn unknown_archive_suffix_is_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let relative = "artifacts/engine.rar";
    write_file(&registry.join(relative), b"rar-bytes");
    let package_manifest = manifest(&local_package_text(
        "unsupported-archive",
        "1.0.0",
        Some("bin/engine"),
        relative,
        None,
    ));
    let error = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("engine.rar"));
    match error {
        PackagesError::Archive { name, message } => {
            assert_eq!(name, "engine.rar");
            assert!(message.contains("unsupported"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!packages.join("engine/unsupported-archive/1.0.0").exists());
}

#[tokio::test]
async fn tar_unsafe_entries_and_escaping_links_are_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let escaped_file = temp.path().join("escaped.txt");
    let absolute_bytes = escaped_file.to_string_lossy().into_owned().into_bytes();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "dotdot",
            raw_tar(&[RawEntry {
                path: b"../escaped.txt".as_slice(),
                kind: tar::EntryType::Regular,
                mode: 0o644,
                data: b"escape".as_slice(),
                link: None,
            }]),
        ),
        (
            "absolute",
            raw_tar(&[RawEntry {
                path: absolute_bytes.as_slice(),
                kind: tar::EntryType::Regular,
                mode: 0o644,
                data: b"escape".as_slice(),
                link: None,
            }]),
        ),
        (
            "symlink-escape",
            raw_tar(&[RawEntry {
                path: b"link".as_slice(),
                kind: tar::EntryType::Symlink,
                mode: 0o777,
                data: b"".as_slice(),
                link: Some(b"../escaped-link".as_slice()),
            }]),
        ),
        (
            "symlink-absolute",
            raw_tar(&[RawEntry {
                path: b"link".as_slice(),
                kind: tar::EntryType::Symlink,
                mode: 0o777,
                data: b"".as_slice(),
                link: Some(b"/absolute-target".as_slice()),
            }]),
        ),
        (
            "hardlink-escape",
            raw_tar(&[RawEntry {
                path: b"hardlink".as_slice(),
                kind: tar::EntryType::Link,
                mode: 0o644,
                data: b"".as_slice(),
                link: Some(b"../escaped.txt".as_slice()),
            }]),
        ),
        (
            "backslash",
            raw_tar(&[RawEntry {
                path: b"bin\\escape.txt".as_slice(),
                kind: tar::EntryType::Regular,
                mode: 0o644,
                data: b"escape".as_slice(),
                link: None,
            }]),
        ),
    ];
    for (index, (label, tar)) in cases.iter().enumerate() {
        let archive = gzip(tar);
        let relative = format!("artifacts/{label}.tar.gz");
        write_file(&registry.join(&relative), &archive);
        let sha = sha256_hex(&archive);
        let packages = temp.path().join(format!("packages-{index}"));
        let package_manifest = manifest(&local_package_text(
            "tiny-engine",
            "1.0.0",
            Some("bin/engine"),
            &relative,
            Some(&sha),
        ));
        let error = install_engine_package(&package_manifest, &registry, &packages)
            .await
            .unwrap_err();
        let message = error.to_string();
        assert!(
            matches!(&error, PackagesError::Archive { .. }),
            "case {label}: {message}"
        );
        assert!(
            !packages.join("engine/tiny-engine/1.0.0").exists(),
            "case {label}"
        );
        let name_dir = packages.join("engine/tiny-engine");
        if name_dir.exists() {
            let leftovers: Vec<String> = fs::read_dir(&name_dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with('.'))
                .collect();
            assert!(leftovers.is_empty(), "case {label}: {leftovers:?}");
        }
    }
    assert!(!escaped_file.exists());
}

#[tokio::test]
async fn tar_contained_relative_symlinks_and_hardlinks_are_allowed() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let tar = raw_tar(&[
        RawEntry {
            path: b"bin/tiny-engine".as_slice(),
            kind: tar::EntryType::Regular,
            mode: 0o755,
            data: b"engine".as_slice(),
            link: None,
        },
        RawEntry {
            path: b"share/data.txt".as_slice(),
            kind: tar::EntryType::Regular,
            mode: 0o644,
            data: b"data".as_slice(),
            link: None,
        },
        RawEntry {
            path: b"bin/current".as_slice(),
            kind: tar::EntryType::Symlink,
            mode: 0o777,
            data: b"".as_slice(),
            link: Some(b"tiny-engine".as_slice()),
        },
        RawEntry {
            path: b"bin/data-link".as_slice(),
            kind: tar::EntryType::Symlink,
            mode: 0o777,
            data: b"".as_slice(),
            link: Some(b"../share/data.txt".as_slice()),
        },
        RawEntry {
            path: b"bin/chain".as_slice(),
            kind: tar::EntryType::Symlink,
            mode: 0o777,
            data: b"".as_slice(),
            link: Some(b"current".as_slice()),
        },
        RawEntry {
            path: b"share/hard.txt".as_slice(),
            kind: tar::EntryType::Link,
            mode: 0o644,
            data: b"".as_slice(),
            link: Some(b"share/data.txt".as_slice()),
        },
    ]);
    let archive = gzip(&tar);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/links.tar.gz";
    write_file(&registry.join(relative), &archive);
    let package_manifest = manifest(&local_package_text(
        "tiny-engine",
        "1.0.0",
        Some("bin/tiny-engine"),
        relative,
        Some(&sha),
    ));
    let result = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    let target = packages.join("engine/tiny-engine/1.0.0");
    let current = target.join("files/bin/current");
    assert!(
        fs::symlink_metadata(&current)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_link(&current).unwrap(),
        PathBuf::from("tiny-engine")
    );
    assert_eq!(fs::read_to_string(&current).unwrap(), "engine");
    assert_eq!(
        fs::read_to_string(target.join("files/bin/data-link")).unwrap(),
        "data"
    );
    assert_eq!(
        fs::read_to_string(target.join("files/bin/chain")).unwrap(),
        "engine"
    );
    assert_eq!(
        fs::read_to_string(target.join("files/share/hard.txt")).unwrap(),
        "data"
    );
    assert!(result.package.entrypoint_path().unwrap().is_file());
}

#[tokio::test]
async fn tar_chained_symlink_escapes_are_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "chained",
            raw_tar(&[
                RawEntry {
                    path: b"x".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b".".as_slice()),
                },
                RawEntry {
                    path: b"x/y".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b"..".as_slice()),
                },
                RawEntry {
                    path: b"x/y/pwn.txt".as_slice(),
                    kind: tar::EntryType::Regular,
                    mode: 0o644,
                    data: b"pwned".as_slice(),
                    link: None,
                },
            ]),
        ),
        (
            "deeper",
            raw_tar(&[
                RawEntry {
                    path: b"x".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b".".as_slice()),
                },
                RawEntry {
                    path: b"x/y".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b"..".as_slice()),
                },
                RawEntry {
                    path: b"x/y/z".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b"..".as_slice()),
                },
                RawEntry {
                    path: b"x/y/z/pwn.txt".as_slice(),
                    kind: tar::EntryType::Regular,
                    mode: 0o644,
                    data: b"pwned".as_slice(),
                    link: None,
                },
            ]),
        ),
        (
            "target-dotdot",
            raw_tar(&[
                RawEntry {
                    path: b"b".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b".".as_slice()),
                },
                RawEntry {
                    path: b"link".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b"b/..".as_slice()),
                },
            ]),
        ),
        (
            "hardlink-through-symlink",
            raw_tar(&[
                RawEntry {
                    path: b"x".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b".".as_slice()),
                },
                RawEntry {
                    path: b"hard".as_slice(),
                    kind: tar::EntryType::Link,
                    mode: 0o644,
                    data: b"".as_slice(),
                    link: Some(b"x/pwn.txt".as_slice()),
                },
            ]),
        ),
        (
            "write-through-symlink",
            raw_tar(&[
                RawEntry {
                    path: b"x".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b".".as_slice()),
                },
                RawEntry {
                    path: b"x/pwn.txt".as_slice(),
                    kind: tar::EntryType::Regular,
                    mode: 0o644,
                    data: b"pwned".as_slice(),
                    link: None,
                },
            ]),
        ),
    ];
    for (index, (label, tar)) in cases.iter().enumerate() {
        let archive = gzip(tar);
        let relative = format!("artifacts/chained-{label}.tar.gz");
        write_file(&registry.join(&relative), &archive);
        let sha = sha256_hex(&archive);
        let packages = temp.path().join(format!("chained-packages-{index}"));
        let package_manifest = manifest(&local_package_text(
            "tiny-engine",
            "1.0.0",
            Some("bin/engine"),
            &relative,
            Some(&sha),
        ));
        let error = install_engine_package(&package_manifest, &registry, &packages)
            .await
            .unwrap_err();
        let message = error.to_string();
        assert!(
            matches!(&error, PackagesError::Archive { .. }),
            "case {label}: {message}"
        );
        let name_dir = packages.join("engine/tiny-engine");
        assert!(
            !packages.join("engine/tiny-engine/1.0.0").exists(),
            "case {label}"
        );
        if name_dir.exists() {
            let leftovers: Vec<String> = fs::read_dir(&name_dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(leftovers.is_empty(), "case {label}: {leftovers:?}");
        }
        assert!(
            !packages.join("engine/tiny-engine/pwn.txt").exists(),
            "case {label}"
        );
        assert!(!temp.path().join("pwn.txt").exists(), "case {label}");
    }
}

#[tokio::test]
async fn tar_out_of_order_symlink_escapes_are_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "order-a",
            raw_tar(&[
                RawEntry {
                    path: b"L".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b"x/y/../..".as_slice()),
                },
                RawEntry {
                    path: b"x".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b".".as_slice()),
                },
                RawEntry {
                    path: b"y".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b".".as_slice()),
                },
                RawEntry {
                    path: b"bin/engine".as_slice(),
                    kind: tar::EntryType::Regular,
                    mode: 0o755,
                    data: b"engine".as_slice(),
                    link: None,
                },
            ]),
        ),
        (
            "order-b",
            raw_tar(&[
                RawEntry {
                    path: b"dir/keep".as_slice(),
                    kind: tar::EntryType::Regular,
                    mode: 0o644,
                    data: b"keep".as_slice(),
                    link: None,
                },
                RawEntry {
                    path: b"L".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b"dir/../escape".as_slice()),
                },
                RawEntry {
                    path: b"dir".as_slice(),
                    kind: tar::EntryType::Symlink,
                    mode: 0o777,
                    data: b"".as_slice(),
                    link: Some(b".".as_slice()),
                },
                RawEntry {
                    path: b"bin/engine".as_slice(),
                    kind: tar::EntryType::Regular,
                    mode: 0o755,
                    data: b"engine".as_slice(),
                    link: None,
                },
            ]),
        ),
    ];
    for (index, (label, tar)) in cases.iter().enumerate() {
        let archive = gzip(tar);
        let relative = format!("artifacts/ordering-{label}.tar.gz");
        write_file(&registry.join(&relative), &archive);
        let sha = sha256_hex(&archive);
        let packages = temp.path().join(format!("ordering-packages-{index}"));
        let package_manifest = manifest(&local_package_text(
            "tiny-engine",
            "1.0.0",
            Some("bin/engine"),
            &relative,
            Some(&sha),
        ));
        let error = install_engine_package(&package_manifest, &registry, &packages)
            .await
            .unwrap_err();
        let message = error.to_string();
        assert!(
            matches!(&error, PackagesError::Archive { .. }),
            "case {label}: {message}"
        );
        let name_dir = packages.join("engine/tiny-engine");
        assert!(
            !packages.join("engine/tiny-engine/1.0.0").exists(),
            "case {label}"
        );
        if name_dir.exists() {
            let leftovers: Vec<String> = fs::read_dir(&name_dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(leftovers.is_empty(), "case {label}: {leftovers:?}");
        }
        assert!(
            !packages.join("engine/tiny-engine/escape").exists(),
            "case {label}"
        );
        assert!(
            !packages.join("engine/tiny-engine/pwn").exists(),
            "case {label}"
        );
        assert!(!temp.path().join("escape").exists(), "case {label}");
    }
}

#[tokio::test]
async fn local_artifact_symlink_containment_is_enforced() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let artifacts = registry.join("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let archive = tar_gz(&[("bin/engine", b"engine".as_slice(), 0o755)]);
    let sha = sha256_hex(&archive);
    let outside = temp.path().join("outside.tar.gz");
    write_file(&outside, &archive);
    std::os::unix::fs::symlink(&outside, artifacts.join("escape.tar.gz")).unwrap();
    let escaping = manifest(&local_package_text(
        "escape-engine",
        "1.0.0",
        Some("bin/engine"),
        "artifacts/escape.tar.gz",
        Some(&sha),
    ));
    let error = install_engine_package(&escaping, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Source { .. }),
        "unexpected error: {message}"
    );
    assert!(message.contains("escapes"), "unexpected message: {message}");
    assert!(!packages.join("engine/escape-engine/1.0.0").exists());

    write_file(&artifacts.join("real.tar.gz"), &archive);
    std::os::unix::fs::symlink("real.tar.gz", artifacts.join("link.tar.gz")).unwrap();
    let contained = manifest(&local_package_text(
        "link-engine",
        "1.0.0",
        Some("bin/engine"),
        "artifacts/link.tar.gz",
        Some(&sha),
    ));
    let result = install_engine_package(&contained, &registry, &packages)
        .await
        .unwrap();
    assert!(!result.already_installed);
    assert_eq!(result.package.digest, format!("sha256:{sha}"));
    assert_eq!(
        fs::read_to_string(result.package.entrypoint_path().unwrap()).unwrap(),
        "engine"
    );
}

#[tokio::test]
async fn zip_relative_and_absolute_escapes_are_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let escaped_file = temp.path().join("zip-escaped.txt");
    let absolute_name = escaped_file.to_string_lossy().into_owned();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "relative",
            zip_bytes(&[
                ("bin/engine", b"engine".as_slice(), 0o755),
                ("../zip-escaped.txt", b"escape".as_slice(), 0o644),
            ]),
        ),
        (
            "absolute",
            zip_bytes(&[
                ("bin/engine", b"engine".as_slice(), 0o755),
                (absolute_name.as_str(), b"escape".as_slice(), 0o644),
            ]),
        ),
    ];
    for (index, (label, archive)) in cases.iter().enumerate() {
        let relative = format!("artifacts/zip-{label}.zip");
        write_file(&registry.join(&relative), archive);
        let sha = sha256_hex(archive);
        let packages = temp.path().join(format!("zip-packages-{index}"));
        let package_manifest = manifest(&local_package_text(
            "tiny-engine",
            "1.0.0",
            Some("bin/engine"),
            &relative,
            Some(&sha),
        ));
        let error = install_engine_package(&package_manifest, &registry, &packages)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, PackagesError::Archive { .. }),
            "case {label}: {error}"
        );
        assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
    }
    assert!(!escaped_file.exists());
}

#[tokio::test]
async fn forgejo_release_download_installs_package() {
    let server = MockServer::start().await;
    let archive = tar_gz(&[("bin/tiny-engine", b"downloaded-engine".as_slice(), 0o755)]);
    let sha = sha256_hex(&archive);
    let route = "/example/tiny-engine/releases/download/v1.0.0/tiny-engine.tar.gz";
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive.clone()))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let packages = temp.path().join("packages");
    let server_base = format!("{}/", server.uri());
    let text = forgejo_package_text(
        "tiny-engine",
        "2026.12.0",
        "bin/tiny-engine",
        &server_base,
        "tiny-engine.tar.gz",
        &sha,
    );
    let package_manifest = manifest(&text);
    let result =
        install_engine_package(&package_manifest, &temp.path().join("registry"), &packages)
            .await
            .unwrap();
    assert!(!result.already_installed);
    assert_eq!(result.package.digest, format!("sha256:{sha}"));
    let entrypoint = result.package.entrypoint_path().unwrap();
    assert_eq!(
        fs::read_to_string(&entrypoint).unwrap(),
        "downloaded-engine"
    );
    assert_ne!(
        fs::metadata(&entrypoint).unwrap().permissions().mode() & 0o111,
        0
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.path(), route);
    assert!(requests[0].url.query().is_none());
    let target = packages.join("engine/tiny-engine/2026.12.0");
    assert_eq!(
        fs_entries(&target),
        vec!["files".to_string(), "install.json".to_string()]
    );
    server.verify().await;
}

#[tokio::test]
async fn forgejo_release_reports_http_and_checksum_errors() {
    let route = "/example/tiny-engine/releases/download/v1.0.0/tiny-engine.tar.gz";
    let archive = tar_gz(&[("bin/tiny-engine", b"engine".as_slice(), 0o755)]);
    let sha = sha256_hex(&archive);
    let temp = tempdir().unwrap();
    let packages = temp.path().join("packages");
    let registry = temp.path().join("registry");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
        .mount(&server)
        .await;
    let base = server.uri();
    let expected_url = format!("{base}{route}");
    let text = forgejo_package_text(
        "tiny-engine",
        "1.0.0",
        "bin/tiny-engine",
        &server.uri(),
        "tiny-engine.tar.gz",
        &sha,
    );
    let error = install_engine_package(&manifest(&text), &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("404"), "unexpected message: {message}");
    match error {
        PackagesError::Download { url, .. } => assert_eq!(url, expected_url),
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);

    let server = MockServer::start().await;
    let base = server.uri();
    let route_url = format!("{base}{route}");
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive.clone()))
        .mount(&server)
        .await;
    let expected = "0".repeat(64);
    let text = forgejo_package_text(
        "tiny-engine",
        "1.0.0",
        "bin/tiny-engine",
        &server.uri(),
        "tiny-engine.tar.gz",
        &expected,
    );
    let error = install_engine_package(&manifest(&text), &registry, &packages)
        .await
        .unwrap_err();
    match error {
        PackagesError::ChecksumMismatch {
            url,
            expected: error_expected,
            actual,
        } => {
            assert_eq!(url, route_url);
            assert_eq!(error_expected, expected);
            assert_eq!(actual, sha);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
}

#[tokio::test]
async fn driver_package_is_rejected() {
    let temp = tempdir().unwrap();
    let packages = temp.path().join("packages");
    let driver = manifest(DRIVER_TEXT);
    let error = install_engine_package(&driver, temp.path(), &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("driver"));
    match error {
        PackagesError::UnsupportedKind { name, kind } => {
            assert_eq!(name, "tiny-driver");
            assert_eq!(kind, "driver");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!packages.exists());
}

#[tokio::test]
async fn missing_blank_and_escaping_entrypoints_are_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let no_entry = local_package_text(
        "tiny-engine",
        "1.0.0",
        None,
        "artifacts/engine.tar.gz",
        None,
    );
    let error = install_engine_package(&manifest(&no_entry), &registry, &packages)
        .await
        .unwrap_err();
    assert!(matches!(&error, PackagesError::MissingEntrypoint { name } if name == "tiny-engine"));
    let mut blank = manifest(&local_package_text(
        "tiny-engine",
        "1.0.0",
        Some("bin/engine"),
        "artifacts/engine.tar.gz",
        None,
    ));
    blank.entrypoint = Some("   ".to_string());
    let error = install_engine_package(&blank, &registry, &packages)
        .await
        .unwrap_err();
    assert!(matches!(&error, PackagesError::Source { .. }));
    for entrypoint in ["../escape", "/absolute/engine", "bin/../../escape"] {
        let mut package = manifest(&local_package_text(
            "tiny-engine",
            "1.0.0",
            Some("bin/engine"),
            "artifacts/engine.tar.gz",
            None,
        ));
        package.entrypoint = Some(entrypoint.to_string());
        let error = install_engine_package(&package, &registry, &packages)
            .await
            .unwrap_err();
        let message = error.to_string();
        assert!(
            matches!(&error, PackagesError::Source { .. }),
            "unexpected error for {entrypoint}: {message}"
        );
    }
    assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
}

#[tokio::test]
async fn archive_without_entrypoint_is_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive = tar_gz(&[("bin/other", b"other".as_slice(), 0o755)]);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/no-entrypoint.tar.gz";
    write_file(&registry.join(relative), &archive);
    let package_manifest = manifest(&local_package_text(
        "tiny-engine",
        "1.0.0",
        Some("bin/missing"),
        relative,
        Some(&sha),
    ));
    let error = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, PackagesError::Io { .. }),
        "unexpected error: {error}"
    );
    assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
}

#[tokio::test]
async fn list_and_find_installed_sort_packages() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive = tar_gz(&[("bin/tiny-engine", b"engine".as_slice(), 0o755)]);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/tiny-engine.tar.gz";
    write_file(&registry.join(relative), &archive);
    for (name, version) in [("beta", "1.0.0"), ("alpha", "2.0.0"), ("alpha", "1.0.0")] {
        let text = local_package_text(name, version, Some("bin/tiny-engine"), relative, Some(&sha));
        let result = install_engine_package(&manifest(&text), &registry, &packages)
            .await
            .unwrap();
        assert!(!result.already_installed);
    }
    let installed = list_installed(&packages).unwrap();
    let summary: Vec<(&str, String)> = installed
        .iter()
        .map(|package| (package.name.as_str(), package.version.to_string()))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("alpha", "1.0.0".to_string()),
            ("alpha", "2.0.0".to_string()),
            ("beta", "1.0.0".to_string()),
        ]
    );
    for package in &installed {
        assert!(package.entrypoint_path().unwrap().is_file());
        assert!(package.digest.starts_with("sha256:"));
    }
    let alpha_two = Version::parse("2.0.0").unwrap();
    let found = find_installed(&packages, "alpha", &alpha_two)
        .unwrap()
        .unwrap();
    assert_eq!(found.name, "alpha");
    assert_eq!(found.version, alpha_two);
    assert_eq!(found.digest, format!("sha256:{sha}"));
    assert!(found.entrypoint_path().unwrap().is_file());
    assert!(
        find_installed(&packages, "alpha", &Version::parse("9.9.9").unwrap())
            .unwrap()
            .is_none()
    );
    assert!(
        find_installed(&packages, "missing", &alpha_two)
            .unwrap()
            .is_none()
    );
    assert!(
        find_installed(&packages, "../alpha", &alpha_two)
            .unwrap()
            .is_none()
    );
    assert!(
        list_installed(&temp.path().join("missing-packages"))
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn list_installed_ignores_hidden_and_recordless_directories() {
    let temp = tempdir().unwrap();
    let packages = temp.path().join("packages");
    let engine = packages.join("engine");
    fs::create_dir_all(engine.join(".hidden/1.0.0")).unwrap();
    fs::write(engine.join(".hidden/1.0.0/install.json"), "not json").unwrap();
    fs::create_dir_all(engine.join("no-record/1.0.0/files")).unwrap();
    fs::create_dir_all(engine.join("good/.staging-123/files")).unwrap();
    fs::write(engine.join("good/.staging-123/install.json"), "not json").unwrap();
    fs::write(engine.join("not-a-directory"), "file").unwrap();
    fs::create_dir_all(engine.join("other/not-semver")).unwrap();
    let installed = list_installed(&packages).unwrap();
    assert!(installed.is_empty());
}

#[tokio::test]
async fn list_and_find_report_invalid_installed_records() {
    let temp = tempdir().unwrap();
    let digest = format!("sha256:{}", "a".repeat(64));
    let valid = |name: &str, version: &str| {
        serde_json::json!({
            "schema": 1,
            "name": name,
            "version": version,
            "variant": "cpu",
            "provides": [{"engine": "tiny-engine", "version": "b5140"}],
            "entrypoint": "bin/engine",
            "digest": digest.clone(),
        })
    };
    let mut unknown = valid("bad", "1.0.0");
    unknown
        .as_object_mut()
        .unwrap()
        .insert("bogus".to_string(), serde_json::json!(true));
    let mut wrong_schema = valid("bad", "1.0.0");
    wrong_schema["schema"] = serde_json::json!(2);
    let mut bad_digest = valid("bad", "1.0.0");
    bad_digest["digest"] = serde_json::json!("sha256:abc");
    let mut missing_field = valid("bad", "1.0.0");
    missing_field.as_object_mut().unwrap().remove("provides");

    let cases: Vec<(&str, String, bool)> = vec![
        ("invalid-json", "{ not json".to_string(), true),
        ("missing-field", missing_field.to_string(), true),
        ("unknown-field", unknown.to_string(), true),
        ("bad-version", valid("bad", "not-semver").to_string(), true),
        ("wrong-schema", wrong_schema.to_string(), true),
        ("bad-digest", bad_digest.to_string(), true),
        (
            "missing-entrypoint",
            valid("bad", "1.0.0").to_string(),
            false,
        ),
    ];
    for (label, record, create_entry) in cases {
        let packages = temp.path().join(format!("packages-{label}"));
        let dir = packages.join("engine/bad/1.0.0");
        fs::create_dir_all(dir.join("files/bin")).unwrap();
        if create_entry {
            fs::write(dir.join("files/bin/engine"), b"engine").unwrap();
        }
        fs::write(dir.join("install.json"), record).unwrap();
        let list_error = list_installed(&packages).unwrap_err();
        assert!(
            matches!(&list_error, PackagesError::InvalidInstalled { name, .. } if name == "bad"),
            "case {label}: {list_error}"
        );
        let find_error =
            find_installed(&packages, "bad", &Version::parse("1.0.0").unwrap()).unwrap_err();
        assert!(
            matches!(&find_error, PackagesError::InvalidInstalled { name, .. } if name == "bad"),
            "case {label}: {find_error}"
        );
    }
}
