// Node smoke test for the browser EPUB engine artifacts.
//
//   node scripts/build-epub-wasm.mjs
//   node epub_wasm/tests/smoke.mjs [artifact-dir]
//
// Loads the web-target glue from target/epub-artifacts (or the given dir),
// checks codec_info() against manifest.json, then runs one complete
// conversion of a minimal plan (tiny converted text + 1x1 PNG cover)
// through the real JS callback ABI and inspects the emitted ZIP.
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { inflateRawSync } from "node:zlib";
import { fileURLToPath, pathToFileURL } from "node:url";

const testsDir = dirname(fileURLToPath(import.meta.url));
const artifactDir = process.argv[2]
  ? resolve(process.argv[2])
  : resolve(testsDir, "..", "..", "target", "epub-artifacts");

function assert(condition, message) {
  if (!condition) throw new Error("smoke: " + message);
}

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(bytes) {
  let crc = 0xffffffff;
  for (const byte of bytes) crc = CRC_TABLE[(crc ^ byte) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

const manifest = JSON.parse(await readFile(join(artifactDir, "manifest.json"), "utf8"));
const glue = await import(pathToFileURL(join(artifactDir, "epub_wasm.js")).href);
await glue.default({ module_or_path: await readFile(join(artifactDir, "epub_wasm_bg.wasm")) });

const info = JSON.parse(await glue.codec_info());
assert(info.build_id === manifest.build_id, "codec_info build_id mismatch: " + JSON.stringify(info));
assert(info.abi_version === manifest.abi_version, "codec_info abi_version mismatch");
assert(info.schema_version === manifest.schema_version, "codec_info schema_version mismatch");
console.log("codec_info ok:", JSON.stringify(info));

const textBytes = Buffer.from("テスト小説\nテスト著者\n\n　これはテストです。ルビ《てすと》の確認。\n", "utf8");
const pngBytes = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=",
  "base64",
);
const textKey = "novels/test/book/novel.txt";
const coverKey = "novels/test/book/cover.png";
const blobs = new Map([
  [textKey, textBytes],
  [coverKey, pngBytes],
]);

function planInput(key, role, bytes, sha256) {
  return {
    key: key,
    role: role,
    url: "https://example.invalid/" + key,
    size: bytes.length,
    stored_size: bytes.length,
    encoding: "none",
    crc32: crc32(bytes),
    sha256: sha256 || null,
    expires_at: "2099-01-01T00:00:00Z",
  };
}

const plan = {
  schema_version: manifest.schema_version,
  engine: {
    build_id: manifest.build_id,
    abi_version: manifest.abi_version,
    schema_version: manifest.schema_version,
    manifest_url: "https://example.invalid/assets/epub-wasm/manifest.json",
    loader_url: "https://example.invalid/assets/epub-wasm/epub_wasm.js",
    loader_sha256: manifest.files["epub_wasm.js"].sha256,
    wasm_url: "https://example.invalid/assets/epub-wasm/epub_wasm_bg.wasm",
    wasm_sha256: manifest.files["epub_wasm_bg.wasm"].sha256,
  },
  novel: {
    id: 1,
    revision: "2099-01-01T00:00:00Z",
    title: "テスト小説",
    author: "テスト著者",
    filename: "テスト小説.epub",
  },
  options: {
    title: "テスト小説",
    author: "テスト著者",
    vertical: true,
    cover_from_first_image: false,
    font_always: false,
    line_height: 1.8,
    rotate_image: null,
    image_compress: null,
  },
  illustration_index: null,
  stored_illustrations: ["cover.png"],
  cover_image: "cover.png",
  object_prefix: "novels/test/book",
  inputs: [
    planInput(textKey, "text", textBytes, sha256Hex(textBytes)),
    planInput(coverKey, "illustration", pngBytes, sha256Hex(pngBytes)),
  ],
  max_images: 512,
  url_ttl_seconds: 300,
};

const staged = new Map();
async function readInput(key, offset, length) {
  assert(Number.isInteger(offset) && Number.isInteger(length), "range args must be integers");
  assert(length >= 0 && length <= 65536, "read_input length over cap: " + length);
  const blob = blobs.get(key);
  assert(blob, "unknown input key: " + key);
  return new Uint8Array(blob.subarray(offset, offset + length));
}
async function stagedRead(key, offset, length) {
  assert(length >= 0 && length <= 65536, "staged_read length over cap: " + length);
  const parts = staged.get(key);
  assert(parts, "unknown staged key: " + key);
  const all = Buffer.concat(parts);
  return new Uint8Array(all.subarray(offset, offset + length));
}
async function stagedWrite(key, chunk) {
  assert(chunk.length <= 65536, "staged_write chunk over cap: " + chunk.length);
  if (!staged.has(key)) staged.set(key, []);
  staged.get(key).push(Buffer.from(chunk));
}
async function stagedDelete(key) {
  staged.delete(key);
}
const outputs = [];
async function writeOutput(chunk) {
  assert(chunk.length <= 65536, "write_output chunk over cap: " + chunk.length);
  outputs.push(Buffer.from(chunk));
}
const progressEvents = [];
function progress(phase, done, total) {
  progressEvents.push([phase, done, total]);
}

const summary = JSON.parse(
  await glue.convert_epub(
    JSON.stringify(plan),
    readInput,
    stagedRead,
    stagedWrite,
    stagedDelete,
    writeOutput,
    progress,
  ),
);
const epub = Buffer.concat(outputs);
assert(summary.bytes_written === epub.length, "bytes_written mismatch: " + JSON.stringify(summary));
assert(epub.length > 100, "epub too small: " + epub.length);
assert(staged.size === 0, "staged slots leaked: " + Array.from(staged.keys()).join(","));
console.log("convert ok:", JSON.stringify(summary), "progress:", JSON.stringify(progressEvents));

// Minimal ZIP reader: walk the central directory, inflate entries.
assert(epub[0] === 0x50 && epub[1] === 0x4b, "output is not a ZIP");
let eocd = -1;
for (let i = epub.length - 22; i >= 0; i -= 1) {
  if (epub.readUInt32LE(i) === 0x06054b50) {
    eocd = i;
    break;
  }
}
assert(eocd >= 0, "ZIP end of central directory not found");
const entryCount = epub.readUInt16LE(eocd + 10);
let cursor = epub.readUInt32LE(eocd + 16);
const entries = new Map();
for (let n = 0; n < entryCount; n += 1) {
  assert(epub.readUInt32LE(cursor) === 0x02014b50, "bad central directory entry");
  const method = epub.readUInt16LE(cursor + 10);
  const compressedSize = epub.readUInt32LE(cursor + 20);
  const nameLength = epub.readUInt16LE(cursor + 28);
  const extraLength = epub.readUInt16LE(cursor + 30);
  const commentLength = epub.readUInt16LE(cursor + 32);
  const localOffset = epub.readUInt32LE(cursor + 42);
  const name = epub.subarray(cursor + 46, cursor + 46 + nameLength).toString("utf8");
  const localNameLength = epub.readUInt16LE(localOffset + 26);
  const localExtraLength = epub.readUInt16LE(localOffset + 28);
  const dataStart = localOffset + 30 + localNameLength + localExtraLength;
  const compressed = epub.subarray(dataStart, dataStart + compressedSize);
  const content = method === 0 ? Buffer.from(compressed) : inflateRawSync(compressed);
  entries.set(name, content);
  cursor += 46 + nameLength + extraLength + commentLength;
}
console.log("zip entries:", Array.from(entries.keys()).join(", "));
assert(entries.get("mimetype").toString("utf8") === "application/epub+zip", "mimetype entry mismatch");
assert(Array.from(entries.keys()).some((name) => name.endsWith("container.xml")), "container.xml missing");
assert(Array.from(entries.keys()).some((name) => name.endsWith(".opf")), "opf missing");
const opf = Array.from(entries.values()).find((content) => content.includes("テスト小説"));
assert(opf, "opf does not contain the book title");
console.log("smoke PASS");
