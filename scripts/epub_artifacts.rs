//! Shared build-time verification for GPL browser EPUB artifacts (Native GPL builds).

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};

pub struct ArtifactFile {
    pub sha256: String,
    pub size: u64,
}

pub struct Artifacts {
    pub json: String,
    pub build_id: String,
    pub schema_version: u32,
    pub abi_version: u32,
    pub files: BTreeMap<String, ArtifactFile>,
}

fn is_hex_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\\')
        && name.split('/').all(|part| !matches!(part, "" | "." | ".."))
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/'))
}

fn verify_file(path: &Path, file: &ArtifactFile) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(format!("{} is not a nonempty regular artifact", path.display()));
    }
    if metadata.len() != file.size {
        return Err(format!("artifact size mismatch: {} (expected {}, got {})", path.display(), file.size, metadata.len()));
    }
    let mut input = fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut first = true;
    loop {
        let count = input.read(&mut buffer).map_err(|error| format!("cannot hash artifact: {error}"))?;
        if count == 0 { break; }
        if first
            && path.extension().is_some_and(|extension| extension == "wasm")
            && (count < 8 || buffer[..8] != [0, b'a', b's', b'm', 1, 0, 0, 0])
        {
            return Err("browser EPUB wasm is not a WebAssembly version 1 module".into());
        }
        first = false;
        hasher.update(&buffer[..count]);
    }
    let digest = hasher.finalize();
    let actual: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    if actual != file.sha256 {
        return Err(format!("artifact SHA-256 mismatch: {}", path.display()));
    }
    Ok(())
}

pub fn load(directory: &Path) -> Result<Artifacts, String> {
    let manifest_path = directory.join("manifest.json");
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    let json = fs::read_to_string(&manifest_path).map_err(|error| format!("{}: {error}", manifest_path.display()))?;
    let Value::Object(mut fields) = serde_json::from_str(&json).map_err(|error| format!("invalid browser EPUB manifest: {error}"))? else {
        return Err("browser EPUB manifest must be an object".into());
    };
    let schema_version = fields.get("schema_version").and_then(Value::as_u64).and_then(|value| u32::try_from(value).ok()).filter(|value| *value == 1).ok_or("browser EPUB manifest schema_version must be 1")?;
    let abi_version = fields.get("abi_version").and_then(Value::as_u64).and_then(|value| u32::try_from(value).ok()).filter(|value| *value == 1).ok_or("browser EPUB manifest abi_version must be 1")?;
    let build_id = fields.get("build_id").and_then(Value::as_str).ok_or("browser EPUB manifest build_id must be a string")?.to_owned();
    if !is_hex_digest(&build_id) {
        return Err("browser EPUB manifest build_id must contain 64 lowercase hex digits".into());
    }
    let Some(Value::Object(entries)) = fields.remove("files") else {
        return Err("browser EPUB manifest files must be an object".into());
    };
    let mut files = BTreeMap::new();
    for (name, value) in entries {
        if !is_safe_name(&name) || name == "manifest.json" {
            return Err(format!("invalid browser EPUB artifact name: {name}"));
        }
        let Some(object) = value.as_object() else {
            return Err(format!("browser EPUB artifact entry must be an object: {name}"));
        };
        let sha256 = object.get("sha256").and_then(Value::as_str).unwrap_or("").to_owned();
        if !is_hex_digest(&sha256) {
            return Err(format!("browser EPUB artifact sha256 is invalid: {name}"));
        }
        let Some(size) = object.get("size").and_then(Value::as_u64) else {
            return Err(format!("browser EPUB artifact size is invalid: {name}"));
        };
        let path = directory.join(&name);
        println!("cargo:rerun-if-changed={}", path.display());
        let file = ArtifactFile { sha256, size };
        verify_file(&path, &file)?;
        files.insert(name, file);
    }
    for required in ["epub_wasm.js", "epub_wasm_bg.wasm"] {
        if !files.contains_key(required) {
            return Err(format!("browser EPUB manifest is missing {required}"));
        }
    }
    Ok(Artifacts { json, build_id, schema_version, abi_version, files })
}
