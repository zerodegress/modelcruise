use std::fs;
use std::io::{Cursor, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use modelcruise_core::config::parse_toml;
use modelcruise_core::engine::{ConfigTemplate, DriverLifecycle, Protocol};
use modelcruise_core::package::{PackageKind, PackageManifest};
use modelcruise_sources::packages::{
    PackagesError, find_installed, find_installed_kind, install_engine_package, install_package,
    list_installed, remove_installed,
};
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

fn unvalidated_manifest(text: &str) -> PackageManifest {
    toml::from_str::<PackageManifest>(text).expect("manifest should deserialize")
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

fn driver_package_text(
    name: &str,
    version: &str,
    entrypoint: &str,
    args: &[&str],
    template: Option<(&str, &str)>,
    path: &str,
    sha256: &str,
) -> String {
    let mut text = String::new();
    text.push_str("schema = 1\nkind = \"driver\"\n");
    text.push_str(&format!("name = \"{name}\"\n"));
    text.push_str(&format!("version = \"{version}\"\n"));
    text.push_str(&format!("entrypoint = \"{entrypoint}\"\n"));
    text.push_str("protocol = \"openai-http\"\n");
    text.push_str("wraps = [{ engine = \"tiny-engine\", version = \">=0.2.0, <0.3.0\" }]\n");
    let quoted_args: Vec<String> = args.iter().map(|arg| format!("\"{arg}\"")).collect();
    text.push_str(&format!("args = [{}]\n", quoted_args.join(", ")));
    text.push_str(
        "\n[lifecycle]\nready_path = \"/health\"\nready_timeout_secs = 10\nshutdown_grace_secs = 5\n",
    );
    if let Some((file, target)) = template {
        text.push_str("\n[template]\n");
        text.push_str(&format!("file = \"{file}\"\n"));
        text.push_str(&format!("target = \"{target}\"\n"));
    }
    text.push_str("\n[source]\nkind = \"local\"\n");
    text.push_str(&format!("path = \"{path}\"\n"));
    text.push_str(&format!("sha256 = \"{sha256}\"\n"));
    text
}

fn write_driver_artifact(registry: &Path) -> (String, String) {
    let archive = tar_gz(&[
        ("bin/driver", b"#!/bin/sh\necho plain\n".as_slice(), 0o755),
        (
            "bin/tiny-driver",
            b"#!/bin/sh\necho driver\n".as_slice(),
            0o755,
        ),
        ("bin/alt-driver", b"#!/bin/sh\necho alt\n".as_slice(), 0o755),
    ]);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/tiny-driver.tar.gz";
    write_file(&registry.join(relative), &archive);
    (relative.to_string(), sha)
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
    assert_eq!(package.kind, PackageKind::Engine);
    assert_eq!(package.name, "tiny-engine");
    assert_eq!(package.version, Version::parse("2026.12.0").unwrap());
    assert_eq!(package.variant.as_deref(), Some("cpu"));
    assert_eq!(package.provides, package_manifest.provides);
    assert_eq!(package.protocol, None);
    assert!(package.wraps.is_empty());
    assert_eq!(package.entrypoint.as_deref(), Some("bin/tiny-engine"));
    assert!(package.args.is_empty());
    assert_eq!(package.lifecycle, DriverLifecycle::default());
    assert_eq!(package.template_target, None);
    assert_eq!(package.digest, format!("sha256:{sha}"));
    assert_eq!(package.read_template().unwrap(), None);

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
    assert_eq!(record_object.len(), 13);
    assert_eq!(record["schema"], serde_json::json!(1));
    assert_eq!(record["kind"], "engine");
    assert_eq!(record["name"], "tiny-engine");
    assert_eq!(record["version"], "2026.12.0");
    assert_eq!(record["variant"], "cpu");
    assert_eq!(
        record["provides"],
        serde_json::json!([{"engine": "tiny-engine", "version": "b5140"}])
    );
    assert_eq!(record["protocol"], serde_json::Value::Null);
    assert_eq!(record["wraps"], serde_json::json!([]));
    assert_eq!(record["entrypoint"], "bin/tiny-engine");
    assert_eq!(record["args"], serde_json::json!([]));
    assert_eq!(
        record["lifecycle"],
        serde_json::json!({
            "ready_path": null,
            "ready_timeout_secs": null,
            "shutdown_grace_secs": null
        })
    );
    assert_eq!(record["template_target"], serde_json::Value::Null);
    assert_eq!(record["digest"], format!("sha256:{sha}"));

    let serialized = serde_json::to_value(&package).unwrap();
    let object = serialized.as_object().unwrap();
    let mut keys: Vec<&str> = object.keys().map(|key| key.as_str()).collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "args",
            "digest",
            "entrypoint",
            "kind",
            "lifecycle",
            "name",
            "protocol",
            "provides",
            "template_target",
            "variant",
            "version",
            "wraps"
        ]
    );
    assert_eq!(serialized["kind"], "engine");
    assert_eq!(serialized["protocol"], serde_json::Value::Null);
    assert_eq!(serialized["wraps"], serde_json::json!([]));
    assert_eq!(serialized["args"], serde_json::json!([]));
    assert_eq!(
        serialized["lifecycle"],
        serde_json::json!({
            "ready_path": null,
            "ready_timeout_secs": null,
            "shutdown_grace_secs": null
        })
    );
    assert_eq!(serialized["template_target"], serde_json::Value::Null);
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
async fn already_installed_reinstalls_when_declared_digest_changes() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive_a = tar_gz(&[("bin/engine", b"engine-a".as_slice(), 0o755)]);
    let archive_b = tar_gz(&[("bin/engine", b"engine-b".as_slice(), 0o755)]);
    let sha_a = sha256_hex(&archive_a);
    let sha_b = sha256_hex(&archive_b);
    let relative_a = "artifacts/engine-a.tar.gz";
    let relative_b = "artifacts/engine-b.tar.gz";
    write_file(&registry.join(relative_a), &archive_a);
    write_file(&registry.join(relative_b), &archive_b);
    let manifest_a = manifest(&local_package_text(
        "tiny-engine",
        "1.0.0",
        Some("bin/engine"),
        relative_a,
        Some(&sha_a),
    ));
    let first = install_engine_package(&manifest_a, &registry, &packages)
        .await
        .unwrap();
    assert!(!first.already_installed);
    assert_eq!(first.package.digest, format!("sha256:{sha_a}"));
    assert_eq!(
        fs::read_to_string(first.package.entrypoint_path().unwrap()).unwrap(),
        "engine-a"
    );
    let unchanged = install_engine_package(&manifest_a, &registry, &packages)
        .await
        .unwrap();
    assert!(unchanged.already_installed);
    assert_eq!(unchanged.package.digest, format!("sha256:{sha_a}"));

    let manifest_b = manifest(&local_package_text(
        "tiny-engine",
        "1.0.0",
        Some("bin/engine"),
        relative_b,
        Some(&sha_b),
    ));
    let changed = install_engine_package(&manifest_b, &registry, &packages)
        .await
        .unwrap();
    assert!(!changed.already_installed);
    assert_eq!(changed.package.digest, format!("sha256:{sha_b}"));
    assert_eq!(
        fs::read_to_string(changed.package.entrypoint_path().unwrap()).unwrap(),
        "engine-b"
    );
    let unchanged_b = install_engine_package(&manifest_b, &registry, &packages)
        .await
        .unwrap();
    assert!(unchanged_b.already_installed);
    assert_eq!(unchanged_b.package.digest, format!("sha256:{sha_b}"));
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
async fn zip_with_too_many_entries_is_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..10_001 {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer
            .start_file(format!("empty/{index}"), options)
            .unwrap();
    }
    let archive = writer.finish().unwrap().into_inner();
    let sha = sha256_hex(&archive);
    let relative = "artifacts/many-entries.zip";
    write_file(&registry.join(relative), &archive);
    let package_manifest = manifest(&local_package_text(
        "tiny-engine",
        "1.0.0",
        Some("bin/engine"),
        relative,
        Some(&sha),
    ));
    let error = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Archive { .. }),
        "unexpected error: {message}"
    );
    assert!(message.contains("limit"), "unexpected message: {message}");
    assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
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
    let package_manifest = unvalidated_manifest(&text);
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
    let error = install_engine_package(&unvalidated_manifest(&text), &registry, &packages)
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
    let error = install_engine_package(&unvalidated_manifest(&text), &registry, &packages)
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
async fn forgejo_release_rejects_non_https_redirect() {
    let route = "/example/tiny-engine/releases/download/v1.0.0/tiny-engine.tar.gz";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/redirected.tar.gz"))
        .mount(&server)
        .await;
    let archive = tar_gz(&[("bin/tiny-engine", b"engine".as_slice(), 0o755)]);
    let sha = sha256_hex(&archive);
    let temp = tempdir().unwrap();
    let packages = temp.path().join("packages");
    let registry = temp.path().join("registry");
    let expected_url = format!("{}{route}", server.uri());
    let text = forgejo_package_text(
        "tiny-engine",
        "1.0.0",
        "bin/tiny-engine",
        &server.uri(),
        "tiny-engine.tar.gz",
        &sha,
    );
    let error = install_engine_package(&unvalidated_manifest(&text), &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Download { url, .. } if url == &expected_url),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("redirect to non-https URL is not allowed"),
        "unexpected message: {message}"
    );
    assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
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

#[tokio::test]
async fn driver_template_install_records_fields_and_reads_template() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let (relative, sha) = write_driver_artifact(&registry);
    let template_content = "driver = \"tiny-driver\"\nport = \"{{port}}\"\n";
    write_file(
        &registry.join("packages/driver/tiny-driver/driver.j2"),
        template_content.as_bytes(),
    );
    let text = driver_package_text(
        "tiny-driver",
        "0.5.0",
        "bin/tiny-driver",
        &["--port", "{port}"],
        Some(("driver.j2", "driver.toml")),
        &relative,
        &sha,
    );
    let package_manifest = manifest(&text);
    let result = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!result.already_installed);
    let package = result.package;
    assert_eq!(package.kind, PackageKind::Driver);
    assert_eq!(package.name, "tiny-driver");
    assert_eq!(package.version, Version::parse("0.5.0").unwrap());
    assert_eq!(package.variant, None);
    assert!(package.provides.is_empty());
    assert_eq!(package.protocol, Some(Protocol::OpenaiHttp));
    assert_eq!(package.wraps, package_manifest.wraps);
    assert_eq!(package.entrypoint.as_deref(), Some("bin/tiny-driver"));
    assert_eq!(
        package.args,
        vec!["--port".to_string(), "{port}".to_string()]
    );
    assert_eq!(package.lifecycle, package_manifest.lifecycle);
    assert_eq!(package.lifecycle.ready_path.as_deref(), Some("/health"));
    assert_eq!(package.lifecycle.ready_timeout_secs, Some(10));
    assert_eq!(package.lifecycle.shutdown_grace_secs, Some(5));
    assert_eq!(package.template_target.as_deref(), Some("driver.toml"));
    assert_eq!(package.digest, format!("sha256:{sha}"));
    assert_eq!(
        package.read_template().unwrap().as_deref(),
        Some(template_content)
    );

    let target = packages.join("driver/tiny-driver/0.5.0");
    let entrypoint = package.entrypoint_path().unwrap();
    assert_eq!(entrypoint, target.join("files/bin/tiny-driver"));
    assert_eq!(
        fs::read_to_string(&entrypoint).unwrap(),
        "#!/bin/sh\necho driver\n"
    );
    assert_ne!(
        fs::metadata(&entrypoint).unwrap().permissions().mode() & 0o111,
        0
    );
    assert_eq!(
        fs::read_to_string(target.join("template")).unwrap(),
        template_content
    );
    assert_eq!(
        fs_entries(&target),
        vec![
            "files".to_string(),
            "install.json".to_string(),
            "template".to_string()
        ]
    );

    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(target.join("install.json")).unwrap()).unwrap();
    assert_eq!(record.as_object().unwrap().len(), 13);
    assert_eq!(record["schema"], serde_json::json!(1));
    assert_eq!(record["kind"], "driver");
    assert_eq!(record["name"], "tiny-driver");
    assert_eq!(record["version"], "0.5.0");
    assert_eq!(record["variant"], serde_json::Value::Null);
    assert_eq!(record["provides"], serde_json::json!([]));
    assert_eq!(record["protocol"], "openai-http");
    assert_eq!(
        record["wraps"],
        serde_json::json!([{"engine": "tiny-engine", "version": ">=0.2.0, <0.3.0"}])
    );
    assert_eq!(record["entrypoint"], "bin/tiny-driver");
    assert_eq!(record["args"], serde_json::json!(["--port", "{port}"]));
    assert_eq!(
        record["lifecycle"],
        serde_json::json!({
            "ready_path": "/health",
            "ready_timeout_secs": 10,
            "shutdown_grace_secs": 5
        })
    );
    assert_eq!(record["template_target"], "driver.toml");
    assert_eq!(record["digest"], format!("sha256:{sha}"));

    let serialized = serde_json::to_value(&package).unwrap();
    let mut keys: Vec<&str> = serialized
        .as_object()
        .unwrap()
        .keys()
        .map(|key| key.as_str())
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "args",
            "digest",
            "entrypoint",
            "kind",
            "lifecycle",
            "name",
            "protocol",
            "provides",
            "template_target",
            "variant",
            "version",
            "wraps"
        ]
    );
    assert_eq!(serialized["kind"], "driver");
    assert_eq!(serialized["protocol"], "openai-http");
    assert_eq!(serialized["template_target"], "driver.toml");

    let listed = list_installed(&packages).unwrap();
    assert_eq!(listed, vec![package.clone()]);
    let version = Version::parse("0.5.0").unwrap();
    let found = find_installed_kind(&packages, PackageKind::Driver, "tiny-driver", &version)
        .unwrap()
        .unwrap();
    assert_eq!(found, package);
    assert_eq!(
        found.read_template().unwrap().as_deref(),
        Some(template_content)
    );
    assert!(
        find_installed_kind(&packages, PackageKind::Engine, "tiny-driver", &version)
            .unwrap()
            .is_none()
    );
    assert!(
        find_installed(&packages, "tiny-driver", &version)
            .unwrap()
            .is_none()
    );
    let error = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    assert!(matches!(error, PackagesError::UnsupportedKind { .. }));

    let removed =
        remove_installed(&packages, PackageKind::Driver, "tiny-driver", &version).unwrap();
    assert_eq!(removed, package);
    assert!(!target.exists());
    assert!(!packages.join("driver/tiny-driver").exists());
    assert!(packages.join("driver").exists());
}

#[tokio::test]
async fn driver_template_already_installed_and_reinstalls_on_changes() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let (relative, sha) = write_driver_artifact(&registry);
    let definition_dir = registry.join("packages/driver/tiny-driver");
    let template_path = definition_dir.join("driver.j2");
    write_file(&template_path, b"template-v1\n");
    let make = |args: &[&str], entrypoint: &str| {
        driver_package_text(
            "tiny-driver",
            "0.5.0",
            entrypoint,
            args,
            Some(("driver.j2", "driver.toml")),
            &relative,
            &sha,
        )
    };

    let first_manifest = manifest(&make(&["--port", "{port}"], "bin/tiny-driver"));
    let first = install_package(&first_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!first.already_installed);
    let first_package = first.package;
    assert_eq!(
        first_package.read_template().unwrap().as_deref(),
        Some("template-v1\n")
    );
    let second = install_package(&first_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(second.already_installed);
    assert_eq!(second.package, first_package);

    let args_manifest = manifest(&make(&["--port", "{port}", "--verbose"], "bin/tiny-driver"));
    let third = install_package(&args_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!third.already_installed);
    assert_eq!(
        third.package.args,
        vec![
            "--port".to_string(),
            "{port}".to_string(),
            "--verbose".to_string()
        ]
    );
    assert_eq!(
        third.package.read_template().unwrap().as_deref(),
        Some("template-v1\n")
    );

    let entry_manifest = manifest(&make(&["--port", "{port}", "--verbose"], "bin/alt-driver"));
    let fourth = install_package(&entry_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!fourth.already_installed);
    assert_eq!(fourth.package.entrypoint.as_deref(), Some("bin/alt-driver"));
    let entrypoint = fourth.package.entrypoint_path().unwrap();
    assert_eq!(
        fs::read_to_string(&entrypoint).unwrap(),
        "#!/bin/sh\necho alt\n"
    );

    write_file(&template_path, b"template-v2\n");
    let fifth = install_package(&entry_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!fifth.already_installed);
    assert_eq!(
        fifth.package.read_template().unwrap().as_deref(),
        Some("template-v2\n")
    );
    assert_eq!(
        fs::read_to_string(packages.join("driver/tiny-driver/0.5.0/template")).unwrap(),
        "template-v2\n"
    );
}

#[tokio::test]
async fn driver_template_errors_preserve_existing_installation() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let (relative, sha) = write_driver_artifact(&registry);
    let definition_dir = registry.join("packages/driver/tiny-driver");
    let template_path = definition_dir.join("driver.j2");
    write_file(&template_path, b"template-v1\n");
    let make = |args: &[&str]| {
        driver_package_text(
            "tiny-driver",
            "0.5.0",
            "bin/tiny-driver",
            args,
            Some(("driver.j2", "driver.toml")),
            &relative,
            &sha,
        )
    };
    let first_manifest = manifest(&make(&["--port", "{port}"]));
    let first = install_package(&first_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!first.already_installed);
    let first_package = first.package;
    let target = packages.join("driver/tiny-driver/0.5.0");
    let version = Version::parse("0.5.0").unwrap();

    let changed_manifest = manifest(&make(&["--port", "{port}", "--changed"]));
    fs::remove_file(&template_path).unwrap();
    let error = install_package(&changed_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Source { .. }),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("template"),
        "unexpected message: {message}"
    );
    let found = find_installed_kind(&packages, PackageKind::Driver, "tiny-driver", &version)
        .unwrap()
        .unwrap();
    assert_eq!(found, first_package);
    assert_eq!(
        fs::read_to_string(target.join("template")).unwrap(),
        "template-v1\n"
    );

    let outside = temp.path().join("outside.j2");
    write_file(&outside, b"outside-template\n");
    std::os::unix::fs::symlink(&outside, &template_path).unwrap();
    let error = install_package(&changed_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Source { .. }),
        "unexpected error: {message}"
    );
    assert!(message.contains("escapes"), "unexpected message: {message}");
    let found = find_installed_kind(&packages, PackageKind::Driver, "tiny-driver", &version)
        .unwrap()
        .unwrap();
    assert_eq!(found, first_package);
    assert_eq!(
        fs::read_to_string(target.join("template")).unwrap(),
        "template-v1\n"
    );
    assert_eq!(
        fs_entries(&packages.join("driver/tiny-driver")),
        vec!["0.5.0".to_string()]
    );
}

#[tokio::test]
async fn driver_template_source_errors_are_source_errors() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let (relative, sha) = write_driver_artifact(&registry);
    let definition_dir = registry.join("packages/driver/tiny-driver");
    fs::create_dir_all(&definition_dir).unwrap();
    let template_path = definition_dir.join("driver.j2");
    let package_manifest = manifest(&driver_package_text(
        "tiny-driver",
        "0.1.0",
        "bin/tiny-driver",
        &["--x"],
        Some(("driver.j2", "driver.toml")),
        &relative,
        &sha,
    ));
    let target = packages.join("driver/tiny-driver/0.1.0");

    let error = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Source { .. }),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("template"),
        "unexpected message: {message}"
    );
    assert!(!target.exists());
    assert!(!packages.exists());

    write_file(&template_path, &[0xff, 0xfe, 0xfd]);
    let error = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Source { .. }),
        "unexpected error: {message}"
    );
    assert!(message.contains("UTF-8"), "unexpected message: {message}");
    assert!(!target.exists());
    assert!(!packages.exists());

    fs::remove_file(&template_path).unwrap();
    fs::create_dir(&template_path).unwrap();
    let error = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Source { .. }),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("regular file"),
        "unexpected message: {message}"
    );
    assert!(!target.exists());
    assert!(!packages.exists());
    fs::remove_dir(&template_path).unwrap();

    let outside = temp.path().join("outside.j2");
    write_file(&outside, b"outside-template\n");
    std::os::unix::fs::symlink(&outside, &template_path).unwrap();
    let error = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Source { .. }),
        "unexpected error: {message}"
    );
    assert!(message.contains("escapes"), "unexpected message: {message}");
    assert!(!target.exists());
    assert!(!packages.exists());

    fs::remove_file(&template_path).unwrap();
    fs::remove_dir_all(&definition_dir).unwrap();
    let error = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Source { .. }),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("definition directory"),
        "unexpected message: {message}"
    );
    assert!(!target.exists());
    assert!(!packages.exists());
}

#[tokio::test]
async fn read_template_reports_missing_non_regular_and_invalid_utf8() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let (relative, sha) = write_driver_artifact(&registry);
    write_file(
        &registry.join("packages/driver/tiny-driver/driver.j2"),
        b"template-v1\n",
    );
    let package_manifest = manifest(&driver_package_text(
        "tiny-driver",
        "0.5.0",
        "bin/tiny-driver",
        &["--port", "{port}"],
        Some(("driver.j2", "driver.toml")),
        &relative,
        &sha,
    ));
    let package = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap()
        .package;
    let template_path = packages.join("driver/tiny-driver/0.5.0/template");
    assert_eq!(
        package.read_template().unwrap().as_deref(),
        Some("template-v1\n")
    );

    fs::remove_file(&template_path).unwrap();
    let error = package.read_template().unwrap_err();
    assert!(
        matches!(&error, PackagesError::InvalidInstalled { name, .. } if name == "tiny-driver"),
        "unexpected error: {error}"
    );
    assert!(
        error.to_string().contains("template"),
        "unexpected message: {error}"
    );

    write_file(&template_path, &[0xff, 0xfe]);
    let error = package.read_template().unwrap_err();
    assert!(
        matches!(&error, PackagesError::InvalidInstalled { name, .. } if name == "tiny-driver"),
        "unexpected error: {error}"
    );
    assert!(
        error.to_string().contains("UTF-8"),
        "unexpected message: {error}"
    );

    fs::remove_file(&template_path).unwrap();
    fs::create_dir(&template_path).unwrap();
    let error = package.read_template().unwrap_err();
    assert!(
        matches!(&error, PackagesError::InvalidInstalled { name, .. } if name == "tiny-driver"),
        "unexpected error: {error}"
    );
    assert!(
        error.to_string().contains("regular file"),
        "unexpected message: {error}"
    );
    fs::remove_dir(&template_path).unwrap();

    let outside = temp.path().join("outside-template");
    write_file(&outside, b"outside-template\n");
    std::os::unix::fs::symlink(&outside, &template_path).unwrap();
    let error = package.read_template().unwrap_err();
    assert!(
        matches!(&error, PackagesError::InvalidInstalled { name, .. } if name == "tiny-driver"),
        "unexpected error: {error}"
    );
    assert!(
        error.to_string().contains("regular file"),
        "unexpected message: {error}"
    );
}

#[tokio::test]
async fn legacy_engine_record_is_readable_and_kind_conflict_rejected() {
    let temp = tempdir().unwrap();
    let packages = temp.path().join("packages");
    let digest = format!("sha256:{}", "a".repeat(64));
    let version = Version::parse("1.0.0").unwrap();
    let write_legacy = |name: &str, extra: Option<(&str, &str)>| {
        let dir = packages.join("engine").join(name).join("1.0.0");
        fs::create_dir_all(dir.join("files/bin")).unwrap();
        fs::write(dir.join("files/bin/engine"), b"engine").unwrap();
        let mut record = serde_json::json!({
            "schema": 1,
            "name": name,
            "version": "1.0.0",
            "variant": "cpu",
            "provides": [{"engine": "tiny-engine", "version": "b5140"}],
            "entrypoint": "bin/engine",
            "digest": digest.clone(),
        });
        if let Some((key, value)) = extra {
            record
                .as_object_mut()
                .unwrap()
                .insert(key.to_string(), serde_json::json!(value));
        }
        write_file(&dir.join("install.json"), record.to_string().as_bytes());
    };
    write_legacy("legacy-engine", None);
    let listed = list_installed(&packages).unwrap();
    assert_eq!(listed.len(), 1);
    let package = listed[0].clone();
    assert_eq!(package.kind, PackageKind::Engine);
    assert_eq!(package.name, "legacy-engine");
    assert_eq!(package.version, version);
    assert_eq!(package.variant.as_deref(), Some("cpu"));
    assert_eq!(package.provides.len(), 1);
    assert_eq!(package.protocol, None);
    assert!(package.wraps.is_empty());
    assert_eq!(package.entrypoint.as_deref(), Some("bin/engine"));
    assert!(package.args.is_empty());
    assert_eq!(package.lifecycle, DriverLifecycle::default());
    assert_eq!(package.template_target, None);
    assert_eq!(package.digest, digest);
    assert_eq!(package.read_template().unwrap(), None);
    assert!(package.entrypoint_path().unwrap().is_file());
    let found = find_installed_kind(&packages, PackageKind::Engine, "legacy-engine", &version)
        .unwrap()
        .unwrap();
    assert_eq!(found, package);
    assert_eq!(
        find_installed(&packages, "legacy-engine", &version)
            .unwrap()
            .unwrap(),
        package
    );
    assert!(
        find_installed_kind(&packages, PackageKind::Driver, "legacy-engine", &version)
            .unwrap()
            .is_none()
    );

    write_legacy("conflict-engine", Some(("kind", "driver")));
    let error = list_installed(&packages).unwrap_err();
    assert!(
        matches!(&error, PackagesError::InvalidInstalled { name, .. } if name == "conflict-engine"),
        "unexpected error: {error}"
    );
    let error = find_installed(&packages, "conflict-engine", &version).unwrap_err();
    assert!(
        matches!(&error, PackagesError::InvalidInstalled { name, .. } if name == "conflict-engine"),
        "unexpected error: {error}"
    );
    let error = find_installed_kind(&packages, PackageKind::Engine, "conflict-engine", &version)
        .unwrap_err();
    assert!(matches!(error, PackagesError::InvalidInstalled { .. }));

    let driver_dir = packages.join("driver/sneaky/1.0.0");
    fs::create_dir_all(driver_dir.join("files/bin")).unwrap();
    fs::write(driver_dir.join("files/bin/engine"), b"engine").unwrap();
    let record = serde_json::json!({
        "schema": 1,
        "kind": "engine",
        "name": "sneaky",
        "version": "1.0.0",
        "variant": null,
        "provides": [],
        "protocol": "openai-http",
        "wraps": [{"engine": "tiny-engine", "version": ">=0.2.0"}],
        "entrypoint": "bin/engine",
        "digest": digest.clone(),
    });
    write_file(
        &driver_dir.join("install.json"),
        record.to_string().as_bytes(),
    );
    let error = find_installed_kind(
        &packages,
        PackageKind::Driver,
        "sneaky",
        &Version::parse("1.0.0").unwrap(),
    )
    .unwrap_err();
    assert!(matches!(error, PackagesError::InvalidInstalled { .. }));
}

#[tokio::test]
async fn remove_installed_removes_package_parent_and_guards() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive = tar_gz(&[("bin/tiny-engine", b"engine".as_slice(), 0o755)]);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/tiny-engine.tar.gz";
    write_file(&registry.join(relative), &archive);
    for version_text in ["1.0.0", "2.0.0"] {
        let text = local_package_text(
            "tiny-engine",
            version_text,
            Some("bin/tiny-engine"),
            relative,
            Some(&sha),
        );
        install_engine_package(&manifest(&text), &registry, &packages)
            .await
            .unwrap();
    }
    let version = Version::parse("1.0.0").unwrap();
    let removed =
        remove_installed(&packages, PackageKind::Engine, "tiny-engine", &version).unwrap();
    assert_eq!(removed.kind, PackageKind::Engine);
    assert_eq!(removed.name, "tiny-engine");
    assert_eq!(removed.version, version);
    assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
    let remaining = list_installed(&packages).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].version, Version::parse("2.0.0").unwrap());
    assert!(packages.join("engine/tiny-engine/2.0.0").exists());

    let version_two = Version::parse("2.0.0").unwrap();
    let removed_two =
        remove_installed(&packages, PackageKind::Engine, "tiny-engine", &version_two).unwrap();
    assert_eq!(removed_two.version, version_two);
    assert!(!packages.join("engine/tiny-engine").exists());
    assert!(packages.join("engine").exists());
    assert!(packages.exists());

    let error =
        remove_installed(&packages, PackageKind::Engine, "tiny-engine", &version).unwrap_err();
    match error {
        PackagesError::NotInstalled {
            kind,
            name,
            version: error_version,
        } => {
            assert_eq!(kind, "engine");
            assert_eq!(name, "tiny-engine");
            assert_eq!(error_version, "1.0.0");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let error = remove_installed(&packages, PackageKind::Engine, "../x", &version).unwrap_err();
    assert!(
        matches!(&error, PackagesError::NotInstalled { .. }),
        "unexpected error: {error}"
    );
    assert!(!packages.join("x").exists());

    let broken = packages.join("engine/broken/1.0.0");
    fs::create_dir_all(broken.join("files/bin")).unwrap();
    fs::write(broken.join("install.json"), "not json").unwrap();
    let error = remove_installed(&packages, PackageKind::Engine, "broken", &version).unwrap_err();
    assert!(
        matches!(&error, PackagesError::InvalidInstalled { name, .. } if name == "broken"),
        "unexpected error: {error}"
    );
    assert!(broken.exists());

    let outside = temp.path().join("outside-package");
    fs::create_dir_all(outside.join("1.0.0/files/bin")).unwrap();
    fs::write(outside.join("1.0.0/files/bin/engine"), b"engine").unwrap();
    let record = serde_json::json!({
        "schema": 1,
        "kind": "engine",
        "name": "linked",
        "version": "1.0.0",
        "variant": "cpu",
        "provides": [{"engine": "tiny-engine", "version": "b5140"}],
        "entrypoint": "bin/engine",
        "digest": format!("sha256:{}", "a".repeat(64)),
    });
    write_file(
        &outside.join("1.0.0/install.json"),
        record.to_string().as_bytes(),
    );
    std::os::unix::fs::symlink(&outside, packages.join("engine/linked")).unwrap();
    let error = remove_installed(
        &packages,
        PackageKind::Engine,
        "linked",
        &Version::parse("1.0.0").unwrap(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, PackagesError::NotInstalled { .. }),
        "unexpected error: {error}"
    );
    assert!(outside.join("1.0.0/files/bin/engine").exists());
    assert!(outside.join("1.0.0/install.json").exists());
}

#[tokio::test]
async fn list_installed_sorts_driver_before_engine() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let engine_archive = tar_gz(&[("bin/engine", b"engine".as_slice(), 0o755)]);
    let engine_sha = sha256_hex(&engine_archive);
    let engine_relative = "artifacts/engine.tar.gz";
    write_file(&registry.join(engine_relative), &engine_archive);
    let (driver_relative, driver_sha) = write_driver_artifact(&registry);
    for (name, version) in [
        ("zeta-engine", "1.0.0"),
        ("alpha-engine", "2.0.0"),
        ("alpha-engine", "1.0.0"),
    ] {
        let text = local_package_text(
            name,
            version,
            Some("bin/engine"),
            engine_relative,
            Some(&engine_sha),
        );
        install_engine_package(&manifest(&text), &registry, &packages)
            .await
            .unwrap();
    }
    for (name, version) in [
        ("zeta-driver", "1.0.0"),
        ("alpha-driver", "2.0.0"),
        ("alpha-driver", "1.0.0"),
    ] {
        let text = driver_package_text(
            name,
            version,
            "bin/driver",
            &["--flag"],
            None,
            &driver_relative,
            &driver_sha,
        );
        install_package(&manifest(&text), &registry, &packages)
            .await
            .unwrap();
    }
    let installed = list_installed(&packages).unwrap();
    let summary: Vec<(&str, &str, String)> = installed
        .iter()
        .map(|package| {
            (
                package.kind.as_str(),
                package.name.as_str(),
                package.version.to_string(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("driver", "alpha-driver", "1.0.0".to_string()),
            ("driver", "alpha-driver", "2.0.0".to_string()),
            ("driver", "zeta-driver", "1.0.0".to_string()),
            ("engine", "alpha-engine", "1.0.0".to_string()),
            ("engine", "alpha-engine", "2.0.0".to_string()),
            ("engine", "zeta-engine", "1.0.0".to_string()),
        ]
    );
    for package in &installed {
        assert!(package.entrypoint_path().unwrap().is_file());
    }
    let driver_version = Version::parse("1.0.0").unwrap();
    assert!(
        find_installed(&packages, "alpha-driver", &driver_version)
            .unwrap()
            .is_none()
    );
    let found_driver = find_installed_kind(
        &packages,
        PackageKind::Driver,
        "alpha-driver",
        &driver_version,
    )
    .unwrap()
    .unwrap();
    assert_eq!(found_driver.kind, PackageKind::Driver);
    assert_eq!(found_driver.template_target, None);
    assert_eq!(found_driver.read_template().unwrap(), None);
    let driver_target = packages.join("driver/alpha-driver/1.0.0");
    assert_eq!(
        fs_entries(&driver_target),
        vec!["files".to_string(), "install.json".to_string()]
    );
    let engine_version = Version::parse("1.0.0").unwrap();
    let found_engine = find_installed(&packages, "alpha-engine", &engine_version)
        .unwrap()
        .unwrap();
    assert_eq!(found_engine.kind, PackageKind::Engine);
    assert!(
        find_installed_kind(
            &packages,
            PackageKind::Driver,
            "alpha-engine",
            &engine_version
        )
        .unwrap()
        .is_none()
    );
}

#[tokio::test]
async fn engine_package_template_is_defensively_rejected() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive = tar_gz(&[("bin/engine", b"engine".as_slice(), 0o755)]);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/engine.tar.gz";
    write_file(&registry.join(relative), &archive);
    let mut package_manifest = manifest(&local_package_text(
        "tiny-engine",
        "1.0.0",
        Some("bin/engine"),
        relative,
        Some(&sha),
    ));
    package_manifest.template = Some(ConfigTemplate {
        file: "engine.j2".to_string(),
        target: "engine.toml".to_string(),
    });
    let error = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(&error, PackagesError::Source { .. }),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("config template"),
        "unexpected message: {message}"
    );
    assert!(!packages.join("engine/tiny-engine/1.0.0").exists());
    let error = install_engine_package(&package_manifest, &registry, &packages)
        .await
        .unwrap_err();
    assert!(matches!(error, PackagesError::Source { .. }));
    assert!(!packages.exists());
}

#[tokio::test]
async fn driver_package_persists_env_and_reinstalls_on_change() {
    let temp = tempdir().unwrap();
    let registry = temp.path().join("registry");
    let packages = temp.path().join("packages");
    let archive = tar_gz(&[("bin/driver", b"driver".as_slice(), 0o755)]);
    let sha = sha256_hex(&archive);
    let relative = "artifacts/driver.tar.gz";
    write_file(&registry.join(relative), &archive);
    let text = format!(
        "schema = 1\nkind = \"driver\"\nname = \"env-driver\"\nversion = \"1.0.0\"\nprotocol = \"openai-http\"\nentrypoint = \"bin/driver\"\nwraps = [{{ engine = \"example\", version = \">=1.0.0\" }}]\n\n[env]\nDRIVER_TOKEN = \"alpha\"\nUPSTREAM = \"http://{{engine.host}}:{{engine.port}}\"\n\n[source]\nkind = \"local\"\npath = \"{relative}\"\nsha256 = \"{sha}\"\n"
    );
    let mut package_manifest = manifest(&text);
    let first = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!first.already_installed);
    assert_eq!(first.package.env["DRIVER_TOKEN"], "alpha");
    assert_eq!(
        first.package.env["UPSTREAM"],
        "http://{engine.host}:{engine.port}"
    );
    let serialized = serde_json::to_value(&first.package).unwrap();
    assert_eq!(serialized["env"]["DRIVER_TOKEN"], "alpha");

    let second = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(second.already_installed);

    package_manifest
        .env
        .insert("DRIVER_TOKEN".to_string(), "beta".to_string());
    let updated = install_package(&package_manifest, &registry, &packages)
        .await
        .unwrap();
    assert!(!updated.already_installed);
    assert_eq!(updated.package.env["DRIVER_TOKEN"], "beta");

    let install_json = packages.join("driver/env-driver/1.0.0/install.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&install_json).unwrap()).unwrap();
    record["env"] = serde_json::json!({"BAD-NAME": "oops"});
    write_file(&install_json, &serde_json::to_vec(&record).unwrap());
    let error = list_installed(&packages).unwrap_err();
    assert!(matches!(error, PackagesError::InvalidInstalled { .. }));
}
