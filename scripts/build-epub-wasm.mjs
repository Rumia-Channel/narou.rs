// Builds the GPL browser EPUB conversion WASM artifact set.
//
//   node scripts/build-epub-wasm.mjs [--install-bindgen]
//   node scripts/build-epub-wasm.mjs --verify [--out <dir>]
//   node scripts/build-epub-wasm.mjs --out <dir>
//
// Pipeline (mirrors scripts/build-transfer-wasm.mjs):
//   1. fingerprint the engine inputs -> build_id (pre-compile, deterministic)
//   2. cargo build narou_epub_wasm --target wasm32-unknown-unknown --release
//      (NAROU_EPUB_BUILD_ID is passed so codec_info().build_id matches)
//   3. wasm-bindgen --target web --out-name epub_wasm --no-typescript
//   4. publish epub_wasm.js + epub_wasm_bg.wasm + manifest.json
//      into target/epub-artifacts/ (or --out)
//   5. probe the compiled glue in Node: codec_info() must report the same
//      build_id / abi_version / schema_version that we publish
//
// The artifact dir is consumed by worker_entry/build.rs (OUT_DIR identity
// copy) and by worker_entry/build_assets.mjs (public/assets/epub-wasm/).
// Modes:
//   (default)           build the full artifact set (cache-aware skip)
//   --verify            only validate an existing artifact directory
// Flags:
//   --install-bindgen   cargo-install wasm-bindgen-cli at the Cargo.lock
//                       version when the CLI is missing or mismatched
//                       (no-op when a matching CLI already exists)
//   --out <dir>         artifact output dir (default: target/epub-artifacts)
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { lstat, mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import process from "node:process";

const scriptsDir = dirname(fileURLToPath(import.meta.url));
const projectDir = resolve(scriptsDir, "..");
const defaultArtifactDir = join(projectDir, "target", "epub-artifacts");
const wasmBinName = "narou_epub_wasm.wasm";
const glueBase = "epub_wasm";
const artifactNames = ["epub_wasm.js", "epub_wasm_bg.wasm"];

/** Schema/ABI constants parsed from the DTO so this script can never drift. */
function dtoConstants() {
  const text = readFileSync(join(projectDir, "src", "application", "browser_epub.rs"), "utf8");
  const read = (name) => {
    const match = text.match(new RegExp("pub const " + name + ": u32 = (\\d+);"));
    if (!match) fail("DTO constant " + name + " not found in browser_epub.rs");
    return Number(match[1]);
  };
  return {
    schemaVersion: read("BROWSER_EPUB_SCHEMA_VERSION"),
    abiVersion: read("BROWSER_EPUB_ABI_VERSION"),
  };
}

const { schemaVersion: EXPECTED_SCHEMA_VERSION, abiVersion: EXPECTED_ABI_VERSION } = dtoConstants();

function fail(message) {
  throw new Error("build-epub-wasm: " + message);
}

function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function run(command, args, options) {
  const env = options && options.env ? Object.assign({}, process.env, options.env) : process.env;
  const result = spawnSync(command, args, {
    cwd: projectDir,
    env: env,
    stdio: "inherit",
    shell: false,
  });
  if (result.error) fail(command + " failed to start: " + result.error.message);
  if (result.status !== 0) fail(command + " " + args.join(" ") + " exited with " + result.status);
}

function capture(command, args) {
  const result = spawnSync(command, args, {
    cwd: projectDir,
    stdio: ["ignore", "pipe", "inherit"],
    shell: false,
    encoding: "utf8",
  });
  if (result.error || result.status !== 0) return null;
  return result.stdout.trim();
}

/** Extracts the locked version of a crate from Cargo.lock text. */
function readLockedVersion(lockText, packageName) {
  const pattern = new RegExp(
    "name = \"" + packageName + "\"\\s*\\nversion = \"([^\"]+)\"",
    "m",
  );
  const match = lockText.match(pattern);
  if (!match) fail("crate " + packageName + " not found in Cargo.lock");
  return match[1];
}

let lockCache = null;
function lockText() {
  if (lockCache === null) {
    const lockPath = join(projectDir, "Cargo.lock");
    if (!existsSync(lockPath)) fail("Cargo.lock is missing; build artifacts require a locked graph");
    lockCache = readFileSync(lockPath, "utf8");
  }
  return lockCache;
}

async function walkFiles(dir, out) {
  const entries = await readdir(dir, { withFileTypes: true });
  for (const entry of entries) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) await walkFiles(path, out);
    else if (entry.isFile()) out.push(path);
  }
}

async function fingerprintFiles(root) {
  const files = [];
  const addTree = async (relativeDir, filter) => {
    const base = join(root, relativeDir);
    if (!existsSync(base)) return;
    const found = [];
    await walkFiles(base, found);
    for (const path of found) {
      if (!filter || filter(path)) files.push(path);
    }
  };
  files.push(join(root, "Cargo.toml"), join(root, "Cargo.lock"));
  for (const name of ["build.rs", ".cargo/config.toml", "rust-toolchain", "rust-toolchain.toml"]) {
    const path = join(root, name);
    if (existsSync(path)) files.push(path);
  }
  await addTree("epub_wasm");
  await addTree("src", (path) => /\.(rs|pest)$/.test(path));
  await addTree("preset");
  await addTree("assets");
  await addTree(join("vendor", "image-webp"));
  await addTree(join("vendor", "async_zip"));
  files.push(join(root, "scripts", "build-epub-wasm.mjs"));
  return Array.from(new Set(files)).sort();
}

/**
 * Deterministic build identity: hash of engine sources, manifests,
 * lockfile and toolchain versions. Computed BEFORE compilation so it can
 * be passed into the build (codec_info().build_id) and written to the
 * manifest unchanged.
 */
export async function computeBuildId(options) {
  const opts = options || {};
  const hasher = createHash("sha256");
  hasher.update("narou-rs browser epub engine build-id v1\n");
  hasher.update("rustc=" + (opts.rustcVersion || "unknown") + "\n");
  hasher.update("wasm-bindgen=" + (opts.bindgenVersion || "unknown") + "\n");
  hasher.update("schema_version=" + EXPECTED_SCHEMA_VERSION + "\n");
  hasher.update("abi_version=" + EXPECTED_ABI_VERSION + "\n");
  hasher.update("rustflags=" + (process.env.CARGO_ENCODED_RUSTFLAGS || process.env.RUSTFLAGS || "") + "\n");
  for (const file of await fingerprintFiles(projectDir)) {
    hasher.update(relative(projectDir, file).split(sep).join("/") + "\0");
    hasher.update(await readFile(file));
    hasher.update("\0");
  }
  return hasher.digest("hex");
}

function cargoTargetDir() {
  const configured = process.env.CARGO_TARGET_DIR;
  return configured ? resolve(projectDir, configured) : join(projectDir, "target");
}

function ensureWasmTarget() {
  const installed = capture("rustup", ["target", "list", "--installed"]);
  if (installed === null) return;
  if (!installed.split(/\r?\n/).includes("wasm32-unknown-unknown")) {
    run("rustup", ["target", "add", "wasm32-unknown-unknown"]);
  }
}

function bindgenCandidates() {
  const cargoBin = join(homedir(), ".cargo", "bin");
  return [
    "wasm-bindgen",
    join(cargoBin, "wasm-bindgen.exe"),
    join(cargoBin, "wasm-bindgen"),
  ];
}

function findBindgen() {
  for (const candidate of bindgenCandidates()) {
    const found = capture(candidate, ["--version"]);
    if (found) {
      const match = found.match(/(\d+\.\d+\.\d+)/);
      return { command: candidate, version: match ? match[1] : null };
    }
  }
  return null;
}

function ensureWasmBindgen(installAllowed) {
  const expected = readLockedVersion(lockText(), "wasm-bindgen");
  const found = findBindgen();
  if (found && found.version === expected) return found;
  if (!installAllowed) {
    fail(
      "wasm-bindgen CLI " + (found ? found.version : "(missing)") +
        " does not match the locked wasm-bindgen crate " + expected +
        ". Install it with cargo install wasm-bindgen-cli --version " + expected +
        " --locked, or pass --install-bindgen.",
    );
  }
  run("cargo", ["install", "wasm-bindgen-cli", "--version", expected, "--locked"]);
  const after = findBindgen();
  if (!after || after.version !== expected) {
    fail("wasm-bindgen CLI is still " + (after ? after.version : "(missing)") + " after install (expected " + expected + ")");
  }
  return after;
}

async function buildWasm(buildId) {
  run(
    "cargo",
    [
      "build",
      "--manifest-path",
      "epub_wasm/Cargo.toml",
      "--target",
      "wasm32-unknown-unknown",
      "--release",
      "--locked",
    ],
    { env: { NAROU_EPUB_BUILD_ID: buildId } },
  );
  const wasmPath = join(cargoTargetDir(), "wasm32-unknown-unknown", "release", wasmBinName);
  if (!existsSync(wasmPath)) fail("expected wasm output is missing: " + wasmPath);
  return wasmPath;
}

/** Initialize the generated glue in Node and read codec_info(). */
async function probeCodecInfo(gluePath, wasmBytes) {
  const glue = await import(pathToFileURL(gluePath).href);
  if (typeof glue.default !== "function") fail("wasm-bindgen glue has no default init export");
  await glue.default({ module_or_path: wasmBytes });
  for (const name of ["codec_info", "convert_epub"]) {
    if (typeof glue[name] !== "function") fail("generated glue is missing required export: " + name);
  }
  const raw = await glue.codec_info();
  const info = typeof raw === "string" ? JSON.parse(raw) : raw;
  if (!info || typeof info !== "object") fail("codec_info() did not return a JSON object");
  return info;
}

function checkCodecInfo(info, buildId) {
  if (info.abi_version !== EXPECTED_ABI_VERSION) {
    fail("codec_info().abi_version is " + info.abi_version + ", expected " + EXPECTED_ABI_VERSION);
  }
  if (info.schema_version !== EXPECTED_SCHEMA_VERSION) {
    fail("codec_info().schema_version is " + info.schema_version + ", expected " + EXPECTED_SCHEMA_VERSION);
  }
  if (info.build_id !== buildId) {
    fail(
      "codec_info().build_id (" + info.build_id + ") does not match the computed build id (" +
        buildId + "). NAROU_EPUB_BUILD_ID did not reach the compiled artifact " +
        "(epub_wasm build.rs needs cargo:rerun-if-env-changed, or the build was stale).",
    );
  }
  return info;
}

function isSafeArtifactName(name) {
  return (
    typeof name === "string" &&
    name.length > 0 &&
    !name.startsWith("/") &&
    !name.includes("\\") &&
    name.split("/").every((part) => part && part !== "." && part !== "..") &&
    /^[A-Za-z0-9._\-/]+$/.test(name)
  );
}

/**
 * Validates an emitted artifact directory. Returns problem strings;
 * an empty array means the set is servable.
 */
export async function verifyArtifactDir(dir) {
  const problems = [];
  const manifestPath = join(dir, "manifest.json");
  if (!existsSync(manifestPath)) return ["manifest.json missing in " + dir];
  let manifest;
  try {
    manifest = JSON.parse(await readFile(manifestPath, "utf8"));
  } catch (error) {
    return ["manifest.json is not valid JSON: " + error.message];
  }
  if (!manifest || typeof manifest !== "object" || Array.isArray(manifest)) {
    return ["manifest.json must contain an object"];
  }
  if (manifest.schema_version !== EXPECTED_SCHEMA_VERSION) {
    problems.push("schema_version must be " + EXPECTED_SCHEMA_VERSION + ", got " + manifest.schema_version);
  }
  if (manifest.abi_version !== EXPECTED_ABI_VERSION) {
    problems.push("abi_version must be " + EXPECTED_ABI_VERSION + ", got " + manifest.abi_version);
  }
  if (typeof manifest.build_id !== "string" || !/^[0-9a-f]{64}$/.test(manifest.build_id)) {
    problems.push("build_id must be a lowercase hex string, got " + manifest.build_id);
  }
  const files = manifest.files;
  if (!files || typeof files !== "object" || Array.isArray(files)) {
    problems.push("files must be an object mapping artifact names to {sha256,size}");
    return problems;
  }
  const names = Object.keys(files).sort();
  if (names.join(",") !== artifactNames.slice().sort().join(",")) {
    problems.push("files must list exactly " + artifactNames.join(", ") + ", got " + names.join(", "));
  }
  for (const name of names) {
    if (!isSafeArtifactName(name)) {
      problems.push("unsafe artifact name " + JSON.stringify(name));
      continue;
    }
    const entry = files[name];
    if (!entry || typeof entry !== "object" || !/^[0-9a-f]{64}$/.test(entry.sha256 || "") || typeof entry.size !== "number") {
      problems.push("invalid manifest entry for " + name);
      continue;
    }
    const path = join(dir, name);
    if (!existsSync(path)) {
      problems.push("listed artifact is missing: " + name);
      continue;
    }
    const bytes = await readFile(path);
    if (bytes.length === 0) problems.push("artifact " + name + " is empty");
    if (bytes.length !== entry.size) {
      problems.push("artifact " + name + " size mismatch (manifest " + entry.size + ", actual " + bytes.length + ")");
    }
    const actual = sha256Hex(bytes);
    if (actual !== entry.sha256) {
      problems.push("artifact " + name + " sha256 mismatch (manifest " + entry.sha256 + ", actual " + actual + ")");
    }
    if (
      name.endsWith(".wasm") &&
      !(bytes.length > 8 && bytes[0] === 0 && bytes[1] === 0x61 && bytes[2] === 0x73 && bytes[3] === 0x6d)
    ) {
      problems.push("artifact " + name + " lacks the wasm magic header");
    }
  }
  return problems;
}

async function verifyCompiledEngine(directory) {
  const manifest = JSON.parse(await readFile(join(directory, "manifest.json"), "utf8"));
  const info = await probeCodecInfo(
    join(directory, "epub_wasm.js"),
    await readFile(join(directory, "epub_wasm_bg.wasm")),
  );
  checkCodecInfo(info, manifest.build_id);
}

function parseArgs(argv) {
  const options = { installBindgen: false, verify: false, out: defaultArtifactDir };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--install-bindgen") {
      options.installBindgen = true;
    } else if (arg === "--verify") {
      options.verify = true;
    } else if (arg === "--out") {
      const value = argv[++index];
      if (!value) fail("--out needs a value");
      options.out = resolve(projectDir, value);
    } else {
      fail("unknown argument: " + arg);
    }
  }
  return options;
}

export async function assertSafeOutputDirectory(directory, root) {
  const base = root || projectDir;
  const relativeName = relative(base, resolve(directory)).split(sep).join("/");
  if (!relativeName.startsWith("target/")) {
    fail("--out must be a generated directory below target/, never a source tree or target/ itself");
  }
  for (let path = resolve(directory); path !== resolve(base); path = dirname(path)) {
    try {
      if ((await lstat(path)).isSymbolicLink()) {
        fail("--out must not traverse a symlink or junction");
      }
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
  }
}

async function main() {
  const options = parseArgs(process.argv.slice(2));

  if (options.verify) {
    const problems = await verifyArtifactDir(options.out);
    if (problems.length > 0) {
      fail("artifact verification failed:\n  - " + problems.join("\n  - "));
    }
    await verifyCompiledEngine(options.out);
    console.log("build-epub-wasm: verified " + options.out);
    return;
  }

  await assertSafeOutputDirectory(options.out);

  ensureWasmTarget();
  const bindgen = ensureWasmBindgen(options.installBindgen);
  const rustcVersion = capture("rustc", ["--version"]) || "unknown";
  const buildId = await computeBuildId({ rustcVersion: rustcVersion, bindgenVersion: bindgen.version });

  // Cache-aware skip: fingerprint (which includes this script) unchanged
  // and the emitted set still verifies -> keep the existing artifacts.
  const skipInputs = createHash("sha256")
    .update(buildId)
    .update(await readFile(fileURLToPath(import.meta.url)))
    .digest("hex");
  const markerPath = join(options.out, ".inputs");
  if (existsSync(markerPath) && (await readFile(markerPath, "utf8")).trim() === skipInputs) {
    if ((await verifyArtifactDir(options.out)).length === 0) {
      await verifyCompiledEngine(options.out);
      console.log("build-epub-wasm: artifacts up to date (build_id " + buildId.slice(0, 12) + ")");
      return;
    }
  }

  // Compile + bindgen into a staging dir, then publish canonical names.
  const staging = await mkdtemp(join(tmpdir(), "narou-epub-wasm-"));
  try {
    const gluePath = join(staging, glueBase + ".js");
    const wasmStagePath = join(staging, glueBase + "_bg.wasm");
    const wasmPath = await buildWasm(buildId);
    run(bindgen.command, [
      wasmPath,
      "--target",
      "web",
      "--out-dir",
      staging,
      "--out-name",
      glueBase,
      "--no-typescript",
    ]);
    if (!existsSync(gluePath) || !existsSync(wasmStagePath)) {
      fail("wasm-bindgen did not emit the expected glue/wasm pair");
    }
    const wasmBytes = await readFile(wasmStagePath);
    const info = await probeCodecInfo(gluePath, wasmBytes);
    checkCodecInfo(info, buildId);

    await rm(options.out, { recursive: true, force: true });
    await mkdir(options.out, { recursive: true });
    const files = {};
    for (const name of artifactNames) {
      const bytes = await readFile(join(staging, name));
      await writeFile(join(options.out, name), bytes);
      files[name] = { sha256: sha256Hex(bytes), size: bytes.length };
    }
    // Lets Node import the web-target glue from the artifact dir during
    // --verify probes; browsers ignore this file.
    await writeFile(join(options.out, "package.json"), "{\"type\":\"module\"}\n");

    const manifest = {
      schema_version: EXPECTED_SCHEMA_VERSION,
      abi_version: EXPECTED_ABI_VERSION,
      build_id: buildId,
      files: files,
    };
    await writeFile(join(options.out, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n");
    await writeFile(markerPath, skipInputs + "\n");

    const problems = await verifyArtifactDir(options.out);
    if (problems.length > 0) {
      fail("artifact verification failed:\n  - " + problems.join("\n  - "));
    }
    console.log(
      "build-epub-wasm: emitted " + artifactNames.join(", ") +
        " (build_id " + buildId.slice(0, 12) + ", abi " + EXPECTED_ABI_VERSION +
        ", schema " + EXPECTED_SCHEMA_VERSION + ")",
    );
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
}

const invokedAsScript =
  process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url;
if (invokedAsScript) {
  main().catch((error) => {
    console.error(error instanceof Error ? error.message : error);
    process.exit(1);
  });
}
