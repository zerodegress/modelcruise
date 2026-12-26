#![allow(dead_code)]

use std::fs;
use std::path::Path;
use std::process::Command;

use flate2::Compression;
use flate2::write::GzEncoder;
use modelcruise_app::SourceEntry;
use sha2::{Digest, Sha256};

pub fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn file_uri(path: &Path) -> String {
    format!("file://{}", path.to_string_lossy())
}

pub fn file_source_block(path: &Path) -> String {
    format!("[source]\nuri = \"{}\"\n", file_uri(path))
}

pub fn write_registry_manifest(root: &Path, name: &str) {
    let text = format!("schema = 1\nname = \"{name}\"\ndescription = \"Test registry\"\n");
    write_file(&root.join("registry.toml"), text.as_bytes());
}

pub fn engine_toml(name: &str, description: &str) -> String {
    format!(
        "schema = 1\nname = \"{name}\"\ndescription = \"{description}\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\nversion_scheme = \"llama-build\"\n\n[exec]\ncommand = [\"bin/llama-server\"]\n"
    )
}

pub fn semver_engine_toml(name: &str, description: &str) -> String {
    format!(
        "schema = 1\nname = \"{name}\"\ndescription = \"{description}\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\n\n[exec]\ncommand = [\"bin/server\"]\n"
    )
}

pub fn wrapped_engine_toml() -> String {
    "schema = 1\nname = \"wrapped\"\ndescription = \"Wrapped engine\"\ntasks = [\"chat\"]\nprotocol = \"openai-http\"\nversion_scheme = \"llama-build\"\n\n[driver]\nname = \"http-driver\"\nversion = \">=0.1.0\"\n\n[exec]\ncommand = [\"bin/wrapped\"]\n".to_string()
}

pub fn package_toml(
    name: &str,
    version: &str,
    variant: &str,
    engine: &str,
    engine_version: &str,
    artifact: &str,
) -> String {
    format!(
        "schema = 1\nkind = \"engine\"\nname = \"{name}\"\nversion = \"{version}\"\nvariant = \"{variant}\"\nentrypoint = \"bin/llama-server\"\nprovides = [{{ engine = \"{engine}\", version = \"{engine_version}\" }}]\n\n[source]\nkind = \"local\"\npath = \"{artifact}\"\n"
    )
}

pub fn driver_package_toml(
    name: &str,
    version: &str,
    engine: &str,
    engine_version: &str,
) -> String {
    format!(
        "schema = 1\nkind = \"driver\"\nname = \"{name}\"\nversion = \"{version}\"\nentrypoint = \"bin/driver\"\nprotocol = \"openai-http\"\nwraps = [{{ engine = \"{engine}\", version = \"{engine_version}\" }}]\n\n[source]\nkind = \"local\"\npath = \"artifacts/driver.bin\"\n"
    )
}

pub fn model_toml(
    name: &str,
    description: &str,
    engine: &str,
    engine_version: Option<&str>,
    source_block: &str,
) -> String {
    let mut text = format!(
        "schema = 1\nname = \"{name}\"\ndescription = \"{description}\"\ntasks = [\"chat\"]\n\n[engine]\nname = \"{engine}\"\n"
    );
    if let Some(version) = engine_version {
        text.push_str(&format!("version = \"{version}\"\n"));
    }
    text.push('\n');
    text.push_str(source_block);
    text
}

pub fn write_engine(root: &Path, name: &str, text: &str) {
    write_file(
        &root.join("engines").join(name).join("engine.toml"),
        text.as_bytes(),
    );
}

pub fn write_model(root: &Path, name: &str, text: &str) {
    write_file(
        &root.join("models").join(name).join("model.toml"),
        text.as_bytes(),
    );
}

pub fn write_package(root: &Path, kind: &str, name: &str, version: &str, text: &str) {
    let path = root
        .join("packages")
        .join(kind)
        .join(name)
        .join(format!("{version}.toml"));
    write_file(&path, text.as_bytes());
}

pub fn build_tar_gz(path: &Path, entries: &[(&str, &[u8], u32)]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let file = fs::File::create(path).unwrap();
    let encoder = GzEncoder::new(file, Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for (entry, data, mode) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(*mode);
        header.set_cksum();
        builder.append_data(&mut header, *entry, *data).unwrap();
    }
    let encoder = builder.into_inner().unwrap();
    encoder.finish().unwrap();
}

pub fn preseed_engine(
    home: &Path,
    name: &str,
    version: &str,
    variant: &str,
    provides: &[(&str, &str)],
    entrypoint: &str,
    digest_hex: &str,
) {
    let root = home
        .join("packages")
        .join("engine")
        .join(name)
        .join(version);
    write_file(&root.join("files").join(entrypoint), b"engine-binary");
    let provides: Vec<serde_json::Value> = provides
        .iter()
        .map(|(engine, version)| serde_json::json!({ "engine": engine, "version": version }))
        .collect();
    let record = serde_json::json!({
        "schema": 1,
        "name": name,
        "version": version,
        "variant": variant,
        "provides": provides,
        "entrypoint": entrypoint,
        "digest": format!("sha256:{digest_hex}"),
    });
    write_file(
        &root.join("install.json"),
        &serde_json::to_vec_pretty(&record).unwrap(),
    );
}

pub fn init_repo(path: &Path) {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q"]);
}

pub fn commit_all(repo: &Path, message: &str) -> String {
    git(repo, &["add", "."]);
    git(
        repo,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", message],
    );
    git(repo, &["rev-parse", "HEAD"])
}

pub fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "ModelCruise Tests")
        .env("GIT_AUTHOR_EMAIL", "tests@example.com")
        .env("GIT_COMMITTER_NAME", "ModelCruise Tests")
        .env("GIT_COMMITTER_EMAIL", "tests@example.com")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub fn source_entry(id: &str, repo: &Path) -> SourceEntry {
    SourceEntry {
        id: id.to_string(),
        git: repo.to_string_lossy().into_owned(),
        r#ref: None,
        root: None,
    }
}

pub struct PreseedDriver<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub protocol: Option<&'a str>,
    pub wraps: &'a [(&'a str, &'a str)],
    pub entrypoint: &'a str,
    pub digest_hex: &'a str,
    pub template_target: Option<&'a str>,
    pub template_content: Option<&'a str>,
}

pub fn preseed_driver(home: &Path, spec: &PreseedDriver<'_>) {
    let root = home
        .join("packages")
        .join("driver")
        .join(spec.name)
        .join(spec.version);
    write_file(&root.join("files").join(spec.entrypoint), b"driver-binary");
    if let Some(content) = spec.template_content {
        write_file(&root.join("template"), content.as_bytes());
    }
    let wraps: Vec<serde_json::Value> = spec
        .wraps
        .iter()
        .map(|(engine, version)| serde_json::json!({ "engine": engine, "version": version }))
        .collect();
    let record = serde_json::json!({
        "schema": 1,
        "kind": "driver",
        "name": spec.name,
        "version": spec.version,
        "variant": null,
        "provides": [],
        "protocol": spec.protocol,
        "wraps": wraps,
        "entrypoint": spec.entrypoint,
        "args": [],
        "lifecycle": {
            "ready_path": null,
            "ready_timeout_secs": null,
            "shutdown_grace_secs": null,
        },
        "template_target": spec.template_target,
        "digest": format!("sha256:{}", spec.digest_hex),
    });
    write_file(
        &root.join("install.json"),
        &serde_json::to_vec_pretty(&record).unwrap(),
    );
}

pub struct ModelInstallSpec<'a> {
    pub engine: &'a str,
    pub engine_version: &'a str,
    pub package_name: &'a str,
    pub package_version: &'a str,
    pub package_digest: &'a str,
    pub driver: Option<(&'a str, &'a str, &'a str)>,
    pub file_name: &'a str,
    pub file_bytes: &'a [u8],
}

pub fn install_model_fixture(home: &Path, name: &str, spec: &ModelInstallSpec<'_>) -> String {
    let sha = sha256_hex(spec.file_bytes);
    write_file(
        &home.join("blobs").join("sha256").join(&sha),
        spec.file_bytes,
    );
    let source_block = "[source]\nuri = \"file:///data/models/example.gguf\"\n";
    let model_text = model_toml(name, "Installed fixture", spec.engine, None, source_block);
    write_file(
        &home.join("models").join(name).join("model.toml"),
        model_text.as_bytes(),
    );
    let driver = spec.driver.map(|(name, version, digest)| {
        serde_json::json!({ "name": name, "version": version, "digest": digest })
    });
    let lock = serde_json::json!({
        "schema": 1,
        "model": name,
        "definition": {
            "source": "local",
            "commit": null,
            "digest": format!("sha256:{}", "0".repeat(64)),
        },
        "model_sources": [{
            "source": {
                "uri": "file:///data/models/example.gguf",
                "revision": null,
                "include": [],
                "exclude": [],
                "sha256": null,
            },
            "revision": null,
            "files": [{
                "path": spec.file_name,
                "digest": format!("sha256:{sha}"),
                "size": spec.file_bytes.len(),
            }],
        }],
        "engine": {
            "engine": spec.engine,
            "engine_version": spec.engine_version,
            "variant": "cpu",
            "package": {
                "name": spec.package_name,
                "version": spec.package_version,
                "digest": spec.package_digest,
            },
            "driver": driver,
        },
    });
    write_file(
        &home.join("models").join(name).join("model.lock.json"),
        &serde_json::to_vec_pretty(&lock).unwrap(),
    );
    sha
}
