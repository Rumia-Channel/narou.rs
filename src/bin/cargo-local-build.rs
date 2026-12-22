use sha2::{Digest, Sha256};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("cargo local-build: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let options = Options::parse(env::args_os().skip(1))?;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target_dir = root.join("target");
    let target_release_dir = match &options.target {
        Some(target) => target_dir.join(target).join("release"),
        None => target_dir.join("release"),
    };
    let exe_suffix = env::consts::EXE_SUFFIX;
    let app_binary = target_release_dir.join(format!("narou_rs{exe_suffix}"));
    let updater_binary = target_release_dir.join(format!("narou_rs_updater{exe_suffix}"));
    let backup_binary = target_release_dir.join(format!("narou_rs_backup{exe_suffix}"));
    let login_binary = target_release_dir.join(format!("narou_rs_login{exe_suffix}"));
    let mcp_binary = target_release_dir.join(format!("narou_rs_mcp{exe_suffix}"));
    // A local package must ship with the real browser transfer codec; building
    // it is part of the package, not an optional extra (no fallback path).
    build_transfer_wasm_artifacts(&root)?;
    if options.gpl {
        build_epub_wasm_artifacts(&root)?;
    }

    build_release_binary(&options, "narou_rs_updater")?;
    build_release_binary(&options, "narou_rs_backup")?;
    build_release_binary(&options, "narou_rs_login")?;
    build_release_binary(&options, "narou_rs_mcp")?;
    let updater_hash = sha256_file(&updater_binary)
        .map_err(|err| format!("failed to hash {}: {err}", updater_binary.display()))?;
    build_app_binary(&options, &updater_hash)?;
    create_local_package(
        &root,
        &app_binary,
        &updater_binary,
        &backup_binary,
        &login_binary,
        &mcp_binary,
        options.gpl,
    )?;

    println!("Created {}", root.join("narou").display());
    Ok(())
}

struct Options {
    locked: bool,
    gpl: bool,
    target: Option<String>,
}

impl Options {
    fn parse(args: impl Iterator<Item = OsString>) -> Result<Self, String> {
        let mut locked = false;
        let mut gpl = false;
        let mut target = None;
        let mut iter = args.peekable();
        while let Some(arg) = iter.next() {
            let arg = arg
                .into_string()
                .map_err(|_| "arguments must be valid UTF-8".to_string())?;
            match arg.as_str() {
                "--locked" => locked = true,
                "--gpl" => gpl = true,
                "--release" => {}
                "--target" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--target requires a value".to_string())?
                        .into_string()
                        .map_err(|_| "--target value must be valid UTF-8".to_string())?;
                    target = Some(value);
                }
                "-h" | "--help" => return Err(help_text()),
                other if other.starts_with("--target=") => {
                    target = Some(other["--target=".len()..].to_string());
                }
                other => return Err(format!("unsupported argument: {other}\n\n{}", help_text())),
            }
        }
        Ok(Self { locked, gpl, target })
    }
}

fn help_text() -> String {
    "usage: cargo local-build [--gpl] [--locked] [--target <triple>]\n\
     Builds release binaries and creates a local narou/ package directory.\n\
     --gpl embeds AozoraEpub3_Lite + browser epub_wasm and includes the GPL license notice."
        .to_string()
}

fn build_release_binary(options: &Options, bin: &str) -> Result<(), String> {
    let mut command = cargo_build_command(options);
    command.args(["--bin", bin]);
    run_command(&mut command, &format!("failed to build {bin}"))
}

fn build_app_binary(options: &Options, updater_hash: &str) -> Result<(), String> {
    let mut command = cargo_build_command(options);
    command.args(["--bin", "narou_rs"]);
    if options.gpl {
        command.args(["--features", "lite"]);
        // The GPL Native binary embeds the browser EPUB wasm engine; fail
        // closed if the artifact set was not produced for this build.
        command.env("NAROU_RS_REQUIRE_EPUB_ARTIFACTS", "1");
    }
    command.env("NAROU_RS_RELEASE_BUILD", "1");
    command.env("NAROU_RS_LOCAL_BUILD", "1");
    command.env("NAROU_RS_UPDATER_SHA256", updater_hash);
    command.env("NAROU_RS_REQUIRE_TRANSFER_ARTIFACTS", "1");
    run_command(&mut command, "failed to build narou_rs")
}

/// Runs `scripts/build-transfer-wasm.mjs` so `build.rs` can embed the real
/// browser codec (glue/wasm/worker). Fails closed like the rest of the
/// package: a distributable build without the artifacts must not silently
/// degrade, and there is no server-side ZIP path to fall back to.
fn build_transfer_wasm_artifacts(root: &Path) -> Result<(), String> {
    let script = root.join("scripts").join("build-transfer-wasm.mjs");
    let mut command = Command::new("node");
    command.arg(&script).current_dir(root);
    run_command(&mut command, "failed to build transfer WASM artifacts")
}

/// GPL (`--gpl`) packages include the browser EPUB wasm engine in the binary,
/// matching the GPL release archives. Standard packages never build or embed it.
fn build_epub_wasm_artifacts(root: &Path) -> Result<(), String> {
    let script = root.join("scripts").join("build-epub-wasm.mjs");
    let mut command = Command::new("node");
    command.arg(&script).arg("--install-bindgen").current_dir(root);
    run_command(&mut command, "failed to build browser EPUB WASM artifacts")
}

fn cargo_build_command(options: &Options) -> Command {
    let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo")));
    command.args(["build", "--release"]);
    if options.locked {
        command.arg("--locked");
    }
    if let Some(target) = &options.target {
        command.args(["--target", target]);
    }
    command
}

fn run_command(command: &mut Command, context: &str) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|err| format!("{context}: failed to spawn command: {err}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{context}: command exited with {status}"))
    }
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path)?;
    let digest = Sha256::digest(&bytes);
    Ok(hex::encode(digest))
}
fn create_local_package(
    root: &Path,
    app_binary: &Path,
    updater_binary: &Path,
    backup_binary: &Path,
    login_binary: &Path,
    mcp_binary: &Path,
    gpl: bool,
) -> Result<(), String> {
    let package_root = root.join("narou");
    if !app_binary.is_file() {
        return Err(format!("binary not found: {}", app_binary.display()));
    }
    if !updater_binary.is_file() {
        return Err(format!(
            "updater binary not found: {}",
            updater_binary.display()
        ));
    }
    if !backup_binary.is_file() {
        return Err(format!(
            "backup binary not found: {}",
            backup_binary.display()
        ));
    }
    if !login_binary.is_file() {
        return Err(format!(
            "login binary not found: {}",
            login_binary.display()
        ));
    }

    if package_root.exists() {
        fs::remove_dir_all(&package_root)
            .map_err(|err| format!("failed to remove {}: {err}", package_root.display()))?;
    }
    fs::create_dir_all(&package_root)
        .map_err(|err| format!("failed to create {}: {err}", package_root.display()))?;

    copy_file(app_binary, &package_root.join(file_name(app_binary)?))?;
    let updater_name = format!("{}.new", file_name(updater_binary)?);
    copy_file(updater_binary, &package_root.join(updater_name))?;
    copy_file(backup_binary, &package_root.join(file_name(backup_binary)?))?;
    copy_file(login_binary, &package_root.join(file_name(login_binary)?))?;
    if !mcp_binary.is_file() {
        return Err(format!(
            "mcp binary not found: {}",
            mcp_binary.display()
        ));
    }
    copy_file(mcp_binary, &package_root.join(file_name(mcp_binary)?))?;

    for dir in ["webnovel", "preset"] {
        copy_dir_recursive(&root.join(dir), &package_root.join(dir))?;
    }
    for file in ["LICENSE", "README.md"] {
        let source = root.join(file);
        if source.is_file() {
            copy_file(&source, &package_root.join(file))?;
        }
    }
    // Match the release archive's notice selection for the chosen variant.
    let notice = root.join(if gpl {
        "Third-Party-License.md"
    } else {
        "Third-Party-License-non-GPL.md"
    });
    if notice.is_file() {
        copy_file(&notice, &package_root.join("Third-Party-License.md"))?;
    }
    fs::write(
        package_root.join("commitversion"),
        resolve_commit_version(root),
    )
    .map_err(|err| format!("failed to write commitversion: {err}"))?;
    Ok(())
}

fn file_name(path: &Path) -> Result<String, String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .ok_or_else(|| format!("path has no valid file name: {}", path.display()))
}

fn copy_file(source: &Path, dest: &Path) -> Result<(), String> {
    fs::copy(source, dest).map(|_| ()).map_err(|err| {
        format!(
            "failed to copy {} to {}: {err}",
            source.display(),
            dest.display()
        )
    })
}

fn copy_dir_recursive(source: &Path, dest: &Path) -> Result<(), String> {
    if !source.is_dir() {
        return Err(format!(
            "required resource directory not found: {}",
            source.display()
        ));
    }
    fs::create_dir_all(dest)
        .map_err(|err| format!("failed to create {}: {err}", dest.display()))?;
    for entry in
        fs::read_dir(source).map_err(|err| format!("failed to read {}: {err}", source.display()))?
    {
        let entry = entry.map_err(|err| format!("failed to read directory entry: {err}"))?;
        let source_path = entry.path();
        let dest_path = dest.join(entry.file_name());
        if source_path.is_dir() {
            copy_dir_recursive(&source_path, &dest_path)?;
        } else if source_path.is_file() {
            copy_file(&source_path, &dest_path)?;
        }
    }
    Ok(())
}

fn resolve_commit_version(root: &Path) -> String {
    let output = Command::new("git")
        .args(["describe", "--always"])
        .current_dir(root)
        .output();
    if let Ok(output) = output
        && output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !text.is_empty() {
                return text;
            }
        }
    env!("CARGO_PKG_VERSION").to_string()
}
