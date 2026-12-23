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

// --- schema 2 source-mode tests (render from raw TOC/sections) ---

function unzip2(epubBytes) {
  let eocd2 = -1;
  for (let i = epubBytes.length - 22; i >= 0; i -= 1) {
    if (epubBytes.readUInt32LE(i) === 0x06054b50) { eocd2 = i; break; }
  }
  assert(eocd2 >= 0, "source-mode ZIP eocd missing");
  const count2 = epubBytes.readUInt16LE(eocd2 + 10);
  let cur2 = epubBytes.readUInt32LE(eocd2 + 16);
  const map2 = new Map();
  for (let n = 0; n < count2; n += 1) {
    const method2 = epubBytes.readUInt16LE(cur2 + 10);
    const comp2 = epubBytes.readUInt32LE(cur2 + 20);
    const nameLen2 = epubBytes.readUInt16LE(cur2 + 28);
    const extraLen2 = epubBytes.readUInt16LE(cur2 + 30);
    const commentLen2 = epubBytes.readUInt16LE(cur2 + 32);
    const localOff2 = epubBytes.readUInt32LE(cur2 + 42);
    const name2 = epubBytes.subarray(cur2 + 46, cur2 + 46 + nameLen2).toString("utf8");
    const localNameLen2 = epubBytes.readUInt16LE(localOff2 + 26);
    const localExtraLen2 = epubBytes.readUInt16LE(localOff2 + 28);
    const dataStart2 = localOff2 + 30 + localNameLen2 + localExtraLen2;
    const compBytes2 = epubBytes.subarray(dataStart2, dataStart2 + comp2);
    const content2 = method2 === 0 ? Buffer.from(compBytes2) : inflateRawSync(compBytes2);
    map2.set(name2, content2);
    cur2 += 46 + nameLen2 + extraLen2 + commentLen2;
  }
  return map2;
}

async function runPlan2(planObj, blobMap) {
  const staged2 = new Map();
  const outputs2 = [];
  async function readInput2(key, offset, length) {
    assert(length >= 0 && length <= 65536, "source read_input length over cap: " + length);
    const blob2 = blobMap.get(key);
    assert(blob2, "source unknown input key: " + key);
    return new Uint8Array(blob2.subarray(offset, offset + length));
  }
  async function stagedRead2(key, offset, length) {
    assert(length >= 0 && length <= 65536, "source staged_read length over cap: " + length);
    const parts2 = staged2.get(key);
    assert(parts2, "source unknown staged key: " + key);
    const all2 = Buffer.concat(parts2);
    return new Uint8Array(all2.subarray(offset, offset + length));
  }
  async function stagedWrite2(key, chunk) {
    assert(chunk.length <= 65536, "source staged_write chunk over cap: " + chunk.length);
    if (!staged2.has(key)) staged2.set(key, []);
    staged2.get(key).push(Buffer.from(chunk));
  }
  async function stagedDelete2(key) { staged2.delete(key); }
  async function writeOutput2(chunk) {
    assert(chunk.length <= 65536, "source write_output chunk over cap: " + chunk.length);
    outputs2.push(Buffer.from(chunk));
  }
  function progress2() {}
  const summary2 = JSON.parse(await glue.convert_epub(
    JSON.stringify(planObj), readInput2, stagedRead2, stagedWrite2, stagedDelete2, writeOutput2, progress2,
  ));
  const epub2 = Buffer.concat(outputs2);
  assert(summary2.bytes_written === epub2.length, "source bytes_written mismatch");
  assert(staged2.size === 0, "source-mode staged slots leaked: " + Array.from(staged2.keys()).join(","));
  return { summary: summary2, entries: unzip2(epub2) };
}

function epubTextHas(entries2, needle) {
  return Array.from(entries2.values()).some((content) => content.includes(needle));
}
function epubTextAll(entries2) {
  return Array.from(entries2.values()).map((content) => content.toString("utf8")).join("\n");
}
function epubHasBytes(entries2, needle) {
  return Array.from(entries2.values()).some((content) => content.equals(needle));
}

function defaultSettingsJson(overrides) {
  return Object.assign({
    id: 1, author: "テスト著者", title: "テスト小説", archive_path: "", replace_patterns: [],
    enable_yokogaki: false, enable_inspect: false, enable_convert_num_to_kanji: true,
    enable_kanji_num_with_units: true, enable_kanji_num_with_units_explicit: false,
    kanji_num_with_units_lower_digit_zero: 3, enable_alphabet_force_zenkaku: false,
    disable_alphabet_word_to_zenkaku: false, enable_half_indent_bracket: true,
    enable_auto_indent: true, enable_force_indent: false, enable_auto_join_in_brackets: true,
    enable_auto_join_line: true, enable_enchant_midashi: true, enable_author_comments: true,
    enable_erase_introduction: false, enable_erase_postscript: false, enable_ruby: true,
    enable_illust: true, enable_transform_fraction: false, enable_transform_date: false,
    date_format: "%Y年%m月%d日", enable_convert_horizontal_ellipsis: true,
    enable_convert_page_break: false, to_page_break_threshold: 10, enable_dakuten_font: false,
    enable_display_end_of_book: true, enable_add_date_to_title: false,
    title_date_format: "(%-m/%-d)", title_date_align: "right", title_date_target: "general_lastup",
    enable_ruby_youon_to_big: false, enable_pack_blank_line: true, enable_kana_ni_to_kanji_ni: true,
    enable_insert_word_separator: false, enable_insert_char_separator: false,
    enable_strip_decoration_tag: false, enable_strip_title_prefix: false,
    enable_add_end_to_title: false, enable_prolonged_sound_mark_to_dash: false,
    cut_old_subtitles: 0, slice_size: 0, author_comment_style: "css", novel_author: "",
    novel_title: "", output_filename: "",
  }, overrides || {});
}

function recordJson(overrides) {
  return Object.assign({
    id: 1, author: "テスト著者", title: "テスト小説", file_title: "テスト小説",
    toc_url: "https://example.invalid/novel/", sitename: "example",
    last_update: "2026-01-01T00:00:00Z",
  }, overrides || {});
}

function subtitleJson(o) {
  return Object.assign({
    index: "1", href: "1.html", chapter: "", subchapter: "",
    subtitle: "第一話", file_subtitle: "第一話", subdate: "2026-01-01",
  }, o || {});
}

function sectionYaml(o) {
  const q = (v) => JSON.stringify(v == null ? "" : String(v));
  const src = o || {};
  const lines = [
    "---",
    "index: " + q(src.index || "1"),
    "href: " + q(src.href || "1.html"),
    "chapter: " + q(src.chapter || ""),
    "subchapter: " + q(src.subchapter || ""),
    "subtitle: " + q(src.subtitle || "第一話"),
    "file_subtitle: " + q(src.file_subtitle || "第一話"),
    "subdate: " + q(src.subdate || "2026-01-01"),
    "element:",
    "  data_type: " + q(src.data_type || ""),
    "  introduction: " + q(src.introduction || ""),
    "  postscript: " + q(src.postscript || ""),
    "  body: " + q(src.body || ""),
  ];
  return Buffer.from(lines.join("\n") + "\n", "utf8");
}

function sourcePlan(o) {
  return {
    schema_version: manifest.schema_version,
    engine: plan.engine,
    novel: plan.novel,
    options: Object.assign({}, plan.options, o.options || {}),
    illustration_index: null,
    stored_illustrations: o.stored || [],
    cover_image: o.cover || null,
    object_prefix: o.prefix || "novels/test/book",
    inputs: o.inputs,
    max_images: 512,
    url_ttl_seconds: 300,
    source: o.source,
    illustration_sources: o.illustration_sources || {},
  };
}

// (a) uncached normal novel: one raw section + one illustration, no cover.
{
  const sectionKeyA = "novels/test/book/本文/1 未キャッシュ第一話.yaml";
  const imageKeyA = "novels/test/book/挿絵/0001.png";
  const sectionBytesA = sectionYaml({
    subtitle: "未キャッシュ第一話", file_subtitle: "未キャッシュ第一話",
    body: "これは未キャッシュ本文です。\n［＃挿絵（挿絵/0001.png）入る］\n",
  });
  const planA = sourcePlan({
    stored: ["挿絵/0001.png"],
    inputs: [
      planInput(sectionKeyA, "section", sectionBytesA, sha256Hex(sectionBytesA)),
      planInput(imageKeyA, "illustration", pngBytes, sha256Hex(pngBytes)),
    ],
    source: {
      record: recordJson(),
      settings: defaultSettingsJson(),
      toc: {
        title: "テスト小説", author: "テスト著者", toc_url: "https://example.invalid/novel/",
        subtitles: [subtitleJson({ subtitle: "未キャッシュ第一話", file_subtitle: "未キャッシュ第一話" })],
      },
      sections: [{ input_key: sectionKeyA, override_headings: false }],
      virtual_members: [],
    },
  });
  const blobsA = new Map([[sectionKeyA, sectionBytesA], [imageKeyA, pngBytes]]);
  const outA = await runPlan2(planA, blobsA);
  assert(epubTextHas(outA.entries, "これは未キャッシュ本文です"), "(a) body text missing from EPUB");
  assert(epubTextHas(outA.entries, "未キャッシュ第一話"), "(a) subtitle missing from EPUB");
  assert(epubHasBytes(outA.entries, pngBytes), "(a) illustration bytes missing from EPUB");
  console.log("source (a) uncached PASS");
}

// (b) custom order: override_headings replaces section chapter/subchapter
// with the final-order TOC subtitle headings.
{
  const sectionKeyB0 = "novels/test/book/本文/2 最終順の先頭話.yaml";
  const sectionKeyB1 = "novels/test/book/本文/1 最終順の末尾話.yaml";
  const sectionBytesB0 = sectionYaml({
    index: "2", href: "ep2.html", chapter: "旧章甲", subchapter: "旧話甲",
    subtitle: "最終順の先頭話", file_subtitle: "最終順の先頭話",
    body: "カスタム順の先頭本文です。",
  });
  const sectionBytesB1 = sectionYaml({
    index: "1", href: "ep1.html", chapter: "旧章乙", subchapter: "旧話乙",
    subtitle: "最終順の末尾話", file_subtitle: "最終順の末尾話",
    body: "カスタム順の末尾本文です。",
  });
  const planB = sourcePlan({
    inputs: [
      planInput(sectionKeyB0, "section", sectionBytesB0, sha256Hex(sectionBytesB0)),
      planInput(sectionKeyB1, "section", sectionBytesB1, sha256Hex(sectionBytesB1)),
    ],
    source: {
      record: recordJson(),
      settings: defaultSettingsJson(),
      toc: {
        title: "テスト小説", author: "テスト著者", toc_url: "https://example.invalid/novel/",
        subtitles: [
          subtitleJson({ index: "2", href: "ep2.html", chapter: "カスタム章甲", subchapter: "カスタム話甲", subtitle: "最終順の先頭話", file_subtitle: "最終順の先頭話" }),
          subtitleJson({ index: "1", href: "ep1.html", chapter: "カスタム章乙", subchapter: "カスタム話乙", subtitle: "最終順の末尾話", file_subtitle: "最終順の末尾話" }),
        ],
      },
      sections: [
        { input_key: sectionKeyB0, override_headings: true },
        { input_key: sectionKeyB1, override_headings: true },
      ],
      virtual_members: [],
    },
  });
  const blobsB = new Map([[sectionKeyB0, sectionBytesB0], [sectionKeyB1, sectionBytesB1]]);
  const outB = await runPlan2(planB, blobsB);
  assert(epubTextHas(outB.entries, "カスタム章甲"), "(b) custom chapter 甲 missing");
  assert(epubTextHas(outB.entries, "カスタム話甲"), "(b) custom subchapter 甲 missing");
  assert(epubTextHas(outB.entries, "カスタム章乙"), "(b) custom chapter 乙 missing");
  assert(!epubTextHas(outB.entries, "旧章甲"), "(b) stale chapter 甲 leaked");
  assert(!epubTextHas(outB.entries, "旧章乙"), "(b) stale chapter 乙 leaked");
  const allB = epubTextAll(outB.entries);
  const posFirst = allB.indexOf("カスタム順の先頭本文です");
  const posLast = allB.indexOf("カスタム順の末尾本文です");
  assert(posFirst >= 0 && posLast > posFirst, "(b) custom order not preserved in EPUB");
  console.log("source (b) custom-order PASS");
}

// (c) virtual book: synthetic index/href/chapter, illustration alias
// rewrite to a book-local name, resolved through illustration_sources
// to the member logical object key.
{
  const sectionKeyC = "novels/member3/book/本文/9 仮想第一話.yaml";
  const memberImageKeyC = "novels/member3/book/挿絵/0001.png";
  const sectionBytesC = sectionYaml({
    index: "9", href: "orig.html", chapter: "元章", subchapter: "元話",
    subtitle: "仮想第一話", file_subtitle: "仮想第一話",
    body: "仮想本文です。\n［＃挿絵（https://example.invalid/member.png）入る］\n",
  });
  const planC = sourcePlan({
    stored: [],
    inputs: [
      planInput(sectionKeyC, "section", sectionBytesC, sha256Hex(sectionBytesC)),
      planInput(memberImageKeyC, "illustration", pngBytes, sha256Hex(pngBytes)),
    ],
    illustration_sources: { "挿絵/v3-0.png": memberImageKeyC },
    source: {
      record: recordJson({ title: "仮想小説", file_title: "仮想小説" }),
      settings: defaultSettingsJson(),
      toc: {
        title: "仮想小説", author: "テスト著者", toc_url: "https://example.invalid/novel/",
        subtitles: [subtitleJson({ index: "1", href: "v3-1", chapter: "仮想メンバー章", subtitle: "仮想第一話", file_subtitle: "仮想第一話" })],
      },
      sections: [{
        input_key: sectionKeyC,
        override_headings: false,
        virtual_transform: { member_index: 0, index: "1", href: "v3-1", chapter: "仮想メンバー章" },
      }],
      virtual_members: [{ id: 3, aliases: { "https://example.invalid/member.png": "挿絵/v3-0.png" } }],
    },
  });
  const blobsC = new Map([[sectionKeyC, sectionBytesC], [memberImageKeyC, pngBytes]]);
  const outC = await runPlan2(planC, blobsC);
  assert(epubTextHas(outC.entries, "仮想本文です"), "(c) virtual body text missing");
  assert(epubTextHas(outC.entries, "仮想メンバー章"), "(c) virtual chapter heading missing");
  assert(!epubTextHas(outC.entries, "元章"), "(c) pre-transform chapter leaked");
  assert(!epubTextHas(outC.entries, "example.invalid/member.png"), "(c) original image reference not rewritten");
  assert(epubHasBytes(outC.entries, pngBytes), "(c) aliased illustration missing from EPUB");
  console.log("source (c) virtual PASS");
}
// (d) schema-3 metadata-only virtual book: member identity/index drives
// dynamic alias allocation in wasm (server never read section bodies).
{
  const sectionKeyD = "novels/member3/book/本文/9 仮想第一話.yaml";
  const memberImageKeyD = "novels/member3/book/挿絵/a.png";
  const sectionBytesD = sectionYaml({
    index: "9", href: "orig.html", chapter: "元章", subchapter: "元話",
    subtitle: "仮想第一話", file_subtitle: "仮想第一話",
    body: "動的仮想本文です。\n［＃挿絵（挿絵/a.png）入る］\n",
  });
  const planD = sourcePlan({
    stored: [],
    inputs: [
      planInput(sectionKeyD, "section", sectionBytesD, sha256Hex(sectionBytesD)),
      planInput(memberImageKeyD, "illustration", pngBytes, sha256Hex(pngBytes)),
    ],
    illustration_sources: {},
    source: {
      record: recordJson({ title: "仮想小説", file_title: "仮想小説" }),
      settings: defaultSettingsJson(),
      toc: {
        title: "仮想小説", author: "テスト著者", toc_url: "https://example.invalid/novel/",
        subtitles: [subtitleJson({ index: "1", href: "v3-1", chapter: "仮想メンバー章", subtitle: "仮想第一話", file_subtitle: "仮想第一話" })],
      },
      sections: [{
        input_key: sectionKeyD,
        override_headings: false,
        virtual_transform: { member_index: 0, index: "1", href: "v3-1", chapter: "仮想メンバー章" },
      }],
      virtual_members: [{
        id: 3, aliases: {}, dynamic_aliases: true,
        sitename: "member3", file_title: "book", use_subdirectory: false,
        illustration_index: null,
      }],
    },
  });
  const blobsD = new Map([[sectionKeyD, sectionBytesD], [memberImageKeyD, pngBytes]]);
  const outD = await runPlan2(planD, blobsD);
  assert(epubTextHas(outD.entries, "動的仮想本文です"), "(d) dynamic virtual body text missing");
  assert(epubTextHas(outD.entries, "仮想メンバー章"), "(d) dynamic virtual chapter heading missing");
  assert(!epubTextHas(outD.entries, "元章"), "(d) pre-transform chapter leaked");
  assert(!epubTextHas(outD.entries, "挿絵/a.png"), "(d) original image reference not rewritten dynamically");
  assert(epubHasBytes(outD.entries, pngBytes), "(d) dynamically aliased illustration missing from EPUB");
  console.log("source (d) dynamic virtual PASS");
}
// (e) identical image bytes under different names are embedded once and both
// references are rewritten to the canonical EPUB image path.
{
  const sectionKeyE = "novels/test/book/本文/1 第一話.yaml";
  const imageKeyE1 = "novels/test/book/挿絵/dup-a.png";
  const imageKeyE2 = "novels/test/book/挿絵/dup-b.png";
  const sectionBytesE = sectionYaml({
    body: "重複画像の検証です。\n［＃挿絵（挿絵/dup-a.png）入る］\n間の文章。\n［＃挿絵（挿絵/dup-b.png）入る］\n",
  });
  const planE = sourcePlan({
    stored: ["挿絵/dup-a.png", "挿絵/dup-b.png"],
    inputs: [
      planInput(sectionKeyE, "section", sectionBytesE, sha256Hex(sectionBytesE)),
      planInput(imageKeyE1, "illustration", pngBytes, sha256Hex(pngBytes)),
      planInput(imageKeyE2, "illustration", pngBytes, sha256Hex(pngBytes)),
    ],
    source: {
      record: recordJson(),
      settings: defaultSettingsJson(),
      toc: {
        title: "テスト小説", author: "テスト著者", toc_url: "https://example.invalid/novel/",
        subtitles: [subtitleJson({ index: "1", href: "1.html", chapter: "", subtitle: "第一話", file_subtitle: "第一話" })],
      },
      sections: [{ input_key: sectionKeyE, override_headings: false }],
      virtual_members: [],
    },
  });
  const blobsE = new Map([[sectionKeyE, sectionBytesE], [imageKeyE1, pngBytes], [imageKeyE2, pngBytes]]);
  const outE = await runPlan2(planE, blobsE);
  const imagesE = Array.from(outE.entries.keys()).filter((name) => /^item\/image\//.test(name));
  assert(imagesE.length === 1, "identical image bytes must be embedded once: " + imagesE.join(", "));
  assert(outE.summary.images === 1, "image summary must count the deduplicated image once");
  const textE = epubTextAll(outE.entries);
  assert(textE.includes("重複画像の検証です") && textE.includes("間の文章"), "(e) body text missing");
  assert(!textE.includes("dup-a.png") && !textE.includes("dup-b.png"), "(e) duplicate source references must be rewritten");
  console.log("source (e) duplicate image bytes PASS");
}
console.log("smoke source-mode PASS");
