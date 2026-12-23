// 読み取り配信 Worker (reader) と更新 Worker (writer) の分離 smoke。
//
//   node worker_entry/tests/read_worker.mjs            # ビルド済み成果物を使う
//   node worker_entry/tests/read_worker.mjs --keep     # 失敗後も成果物を残す
//
// 前提: `worker-build --release` (worker_entry) でビルド済みであること。
//
// 構成:
//   - 実際の Worker/Wasm (build/worker/shim.mjs) を 2 つ起動する。
//     reader は NAROU_WORKER_ROLE=reader と NAROU_WRITER service binding を持ち、
//     writer は NAROU_WORKER_ROLE=writer。1 つの workerd 内の独立した
//     2 Worker が、同じ D1 インスタンスと S3 fixture を共有する。
//   - S3 は HTTP fixture (実 GET/PUT/DELETE/LIST/multipart) が実際に Serve する。
//   - reader の D1 は probe wrapper が書き込みを拒否する (lazy 初期化も検出する)。
//
// 隔離: 設定・資格情報・D1 は .wrangler/read-worker-* に作る。
// 開発用の .dev.vars と .wrangler/state には触らない。
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';
import { brotliCompressSync, constants, deflateSync, inflateRawSync } from 'node:zlib';
import {
  assertEpubShape,
  createS3Fixture,
  createWorkspace,
  crc32,
  epubText,
  freePort,
  renderConfigs,
  requireBuild,
  root,
  runWrangler,
  startDev,
  writeDevVars,
  STAGING_PREFIX,
} from './read_worker_fixture.mjs';

const keep = process.argv.includes('--keep');
const adminToken = 'read-worker-smoke-token';
const loginKey = Buffer.alloc(32, 7).toString('base64');
const allowedOrigin = 'https://books.example.test';
const bucket = 'narou-read-smoke';
const prefix = 'narou/smoke';
const writerName = 'narou-read-smoke-writer';
const readerName = 'narou-read-smoke-reader';


const steps = [];
async function check(name, fn, { fatal = false } = {}) {
  try {
    await fn();
    steps.push({ name, ok: true });
    console.log(`PASS ${name}`);
  } catch (error) {
    steps.push({ name, ok: false, error });
    console.error(`FAIL ${name}\n${error?.stack ?? error}`);
    if (fatal) throw error;
  }
}

// --- 投入するライブラリ ---------------------------------------------------

const NOVEL = {
  id: 1,
  sitename: 'Read Smoke',
  fileTitle: 'ReadNovel',
  title: 'Reader Smoke Novel',
  author: 'Smoke Author',
  ncode: 'n1111aa',
  tocUrl: 'https://example.test/n1111aa/',
  sections: [
    {
      index: '1',
      subtitle: '第一話',
      body: '読み取り配信用の第一話の本文です。',
      marker: '読み取り配信用の第一話の本文',
    },
    {
      index: '2',
      subtitle: '第二話',
      body: '読み取り配信用の第二話の本文です。',
      marker: '読み取り配信用の第二話の本文',
    },
  ],
};
const MEMBER = {
  id: 3,
  sitename: 'Read Smoke',
  fileTitle: 'ReadMember',
  title: 'Reader Member Novel',
  author: 'Smoke Author',
  ncode: 'n2222bb',
  tocUrl: 'https://example.test/n2222bb/',
  // Like archives made by narou.rb, the TOC has a timestamp but the body does not.
  tocDownloadTime: '2021-01-24 20:20:55.807706000 +09:00',
  sections: [
    {
      index: '1',
      subtitle: '第三話',
      body: '読み取り配信用のメンバー第三話の本文です。',
      marker: '読み取り配信用のメンバー第三話の本文',
    },
  ],
};
const VIRTUAL = {
  id: 2,
  sitename: 'Read Smoke',
  fileTitle: 'ReadVirtual',
  title: 'Reader Virtual Novel',
  author: 'Smoke Author',
  ncode: 'vs_2',
  tocUrl: 'https://narou.rs/virtual/vs_2',
  sections: [],
  members: [NOVEL.id, MEMBER.id],
};

// More than two fingerprint batches; image-free and missing-image workloads
// must be measured separately rather than charging every book for misses.
const PLAIN = {
  ...NOVEL,
  id: 4,
  fileTitle: 'ReadPlain',
  title: 'Reader Plain Novel',
  ncode: 'n3333aa',
  tocUrl: 'https://example.test/n3333aa/',
  withIllustration: false,
  sections: Array.from({ length: 205 }, (_, index) => ({
    index: String(index + 1),
    subtitle: `検証話${index + 1}`,
    body: '挿絵なし検証本文です。',
    marker: '挿絵なし検証本文',
  })),
};
const MISSING_IMAGE = {
  ...PLAIN,
  id: 5,
  fileTitle: 'ReadMissingImage',
  title: 'Reader Missing Image Novel',
  ncode: 'n4444aa',
  tocUrl: 'https://example.test/n4444aa/',
  withIllustration: true,
};

const pngChunk = (name, data) => {
  const type = Buffer.from(name);
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length);
  const checksum = Buffer.alloc(4);
  checksum.writeUInt32BE(crc32(Buffer.concat([type, data])));
  return Buffer.concat([length, type, data, checksum]);
};
const imageHeader = Buffer.alloc(13);
imageHeader.writeUInt32BE(1, 0);
imageHeader.writeUInt32BE(1, 4);
imageHeader[8] = 8;
imageHeader[9] = 6;
const BUDGET_IMAGE = Buffer.concat([
  Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
  pngChunk('IHDR', imageHeader),
  pngChunk('IDAT', deflateSync(Buffer.from([0, 0, 0, 0, 255]))),
  pngChunk('IEND', Buffer.alloc(0)),
]);
const budgetImageHash = createHash('sha256').update(BUDGET_IMAGE).digest('hex');
const IMAGE_BUDGET = {
  ...NOVEL, id: 6, fileTitle: 'ReadImageBudget', title: 'Reader Image Budget',
  ncode: 'n5555aa', tocUrl: 'https://example.test/n5555aa/', withIllustration: false,
  sections: [{
    index: '1', subtitle: '画像の境界', marker: '画像境界検証本文',
    body: '画像境界検証本文です。' +
      Array.from({ length: 512 }, (_, index) => `<img src="挿絵/missing-${index}.png">`).join('') +
      `<img src="挿絵/${budgetImageHash}.png">`,
  }],
};

// Synthetic long download: 210 Brotli sections and three distinct pooled
// PNGs. Keep this fixture independent of any real novel or production data.
function seededNumbers(seed) {
  return () => {
    seed ^= seed << 13;
    seed ^= seed >>> 17;
    seed ^= seed << 5;
    return seed >>> 0;
  };
}
const latencyImages = [1, 2, 3].map(seed => {
  const next = seededNumbers(seed);
  const header = Buffer.from(imageHeader);
  header.writeUInt32BE(400, 0);
  header.writeUInt32BE(500, 4);
  header[9] = 2;
  const pixels = Buffer.alloc(500 * 1201);
  for (let i = 0; i < pixels.length; i++) if (i % 1201) pixels[i] = next() & 255;
  const png = Buffer.concat([
    BUDGET_IMAGE.subarray(0, 8), pngChunk('IHDR', header),
    pngChunk('IDAT', deflateSync(pixels)), pngChunk('IEND', Buffer.alloc(0)),
  ]);
  return { png, hash: createHash('sha256').update(png).digest('hex') };
});
const LONG = {
  ...PLAIN, id: 7, fileTitle: 'ReadLong', title: 'Long download',
  ncode: 'n6666aa', tocUrl: 'https://example.test/n6666aa/',
  sections: Array.from({ length: 210 }, (_, i) => {
    const next = seededNumbers(i + 123);
    const marker = '長編の本文を検証します。';
    const paragraphs = Array.from({ length: 50 }, () => {
      const line = Array.from({ length: 46 }, () => String.fromCharCode(0x4e00 + next() % 1500)).join('');
      return line + '。窓の外に風が吹き、遠くの街の明かりが水面に映っている。'.repeat(2);
    });
    const image = i % 70 === 0 ? `<img src="挿絵/${latencyImages[i / 70].hash}.png">` : '';
    return { index: String(i + 1), subtitle: `長編検証話${i + 1}`, marker,
      body: marker + paragraphs.join('</p><p>') + image };
  }),
};

const novelPrefix = (novel) => `novels/${novel.sitename}/${novel.fileTitle}`;
const subtitleOf = (novel, section) => ({
  index: section.index,
  href: `${novel.tocUrl}${section.index}/`,
  chapter: '',
  subchapter: '',
  subtitle: section.subtitle,
  file_subtitle: section.subtitle,
  subdate: '2026-10-15',
});
const tocOf = (novel) => ({
  title: novel.title,
  author: novel.author,
  toc_url: novel.tocUrl,
  story: '',
  subtitles: novel.sections.map((section) => ({
    ...subtitleOf(novel, section),
    ...(novel.tocDownloadTime ? { download_time: novel.tocDownloadTime } : {}),
  })),
  novel_type: 1,
});
const sectionOf = (novel, section) => ({
  ...subtitleOf(novel, section),
  element: {
    data_type: 'html',
    introduction: '',
    // The original fixtures exercise missing-illustration reporting; the plain
    // workload omits images so its request count measures section I/O alone.
    body: `<p>${section.body}</p>${novel.withIllustration === false ? '' : '<img src="挿絵/illust.png">'}`,
    postscript: '',
  },
});

/** 小説 1 件分の保存オブジェクト (論理 key -> 値)。 */
function novelObjects(novel) {
  const base = novelPrefix(novel);
  const objects = new Map();
  objects.set(`${base}/toc.yaml`, tocOf(novel));
  objects.set(`${base}/setting.ini`, 'enable_illust=true\n');
  objects.set(`${base}/replace.txt`, '');
  objects.set(`${base}/converter.yaml`, {});
  objects.set(`${base}/.illustration_cache.yaml`, {});
  for (const section of novel.sections) {
    objects.set(`${base}/本文/${section.index} ${section.subtitle}.yaml`, sectionOf(novel, section));
  }
  return objects;
}

const quote = (value) => `'${String(value).replaceAll("'", "''")}'`;

function novelInsert(novel) {
  return (
    `INSERT INTO novels(id,author,author_fold,title,title_fold,file_title,toc_url,toc_url_fold,` +
    `sitename,sitename_fold,last_update,ncode,ncode_fold,general_all_no,length,use_subdirectory) ` +
    `VALUES (${novel.id},${quote(novel.author)},${quote(novel.author.toLowerCase())},` +
    `${quote(novel.title)},${quote(novel.title.toLowerCase())},${quote(novel.fileTitle)},` +
    `${quote(novel.tocUrl)},${quote(novel.tocUrl)},${quote(novel.sitename)},${quote(novel.sitename.toLowerCase())},` +
    `'2026-10-15T00:00:00Z',${quote(novel.ncode)},${quote(novel.ncode)},${novel.sections.length},1200,0);`
  );
}

// --- 実行 -----------------------------------------------------------------

let workspace;
let fixture;
let writer;
let reader;
let exitCode = 1;

try {
  requireBuild();
  workspace = createWorkspace();
  fixture = await createS3Fixture({ bucket, prefix });

  const port = await freePort();
  const { writerPath, readerPath, reader: readerConfig } = renderConfigs({
    work: workspace.work,
    writerName,
    readerName,
    s3Endpoint: fixture.endpoint,
    bucket,
    prefix,
    main: join(root, 'tests', 'read_worker_writer.mjs').replaceAll('\\', '/'),
    assetsDirectory: join(root, 'public').replaceAll('\\', '/'),
    migrationsDirectory: join(root, 'migrations').replaceAll('\\', '/'),
    readerVars: {
      NAROU_READ_PROBE_REPORT: `${fixture.endpoint}/_probe/d1-write`,
    },
  });
  // reader は probe 経由 (D1 書き込みを拒否する wrapper) で起動する。
  const readerProbe = join(root, 'tests', 'read_worker_probe.mjs').replaceAll('\\', '/');
  writeFileSync(
    readerPath,
    readerConfig.replace(/^main = .*$/m, `main = ${JSON.stringify(readerProbe)}`),
  );

  writeDevVars(workspace.devVars, {
    NAROU_ADMIN_TOKEN: adminToken,
    NAROU_RS_LOGIN_KEY: loginKey,
    S3_ACCESS_KEY_ID: 'read-worker-key',
    S3_SECRET_ACCESS_KEY: 'read-worker-secret',
  });

  // --- 1. D1 の準備と投入 ------------------------------------------------
  await check(
    'migrations apply to an isolated local D1',
    () => {
      runWrangler(
        [
          'd1',
          'migrations',
          'apply',
          'DB',
          '--local',
          '--config',
          writerPath,
          '--persist-to',
          workspace.persist,
        ],
        { cwd: root },
      );
    },
    { fatal: true },
  );

  const seeded = [NOVEL, MEMBER, VIRTUAL, PLAIN, MISSING_IMAGE, IMAGE_BUDGET, LONG];
  const allObjects = new Map();
  for (const novel of seeded) {
    for (const [key, value] of novelObjects(novel)) allObjects.set(key, value);
  }
  fixture.objects.set(
    `/${bucket}/${prefix}/illustrations/${Buffer.from(budgetImageHash, 'hex').toString('base64url')}.png`,
    BUDGET_IMAGE,
  );

  for (const { png, hash } of latencyImages) {
    fixture.objects.set(`/${bucket}/${prefix}/illustrations/${Buffer.from(hash, 'hex').toString('base64url')}.png`, png);
  }
  let decodedBytes = 0;
  let storedBytes = 0;
  // --- 2. 投入 (legacy D1 と S3 参照の両方) -------------------------------
  await check(
    'seed novels, TOC, sections and a virtual novel',
    () => {
      // 先に content_backend を d1 にして、legacy 本文の投入 trigger を通す。
      const statements = [
        `INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('inv','content_backend','"d1"','d1');`,
        `INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('inv','favorite_tags','{"tags":["favorites"]}','{"tags":["favorites"]}');`,
        `INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('global','external-api.allowed-origins','{}',${quote(allowedOrigin)});`,
        `INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('inv','virtual_novel_members','{"2":[1,3]}','{"2":[1,3]}');`,
        novelInsert(NOVEL),
        novelInsert(MEMBER),
        novelInsert(VIRTUAL),
        novelInsert(PLAIN),
        novelInsert(MISSING_IMAGE),
        novelInsert(IMAGE_BUDGET),
        novelInsert(LONG),
        'UPDATE novel_id_sequence SET next_id=8;',
      ];
      let blobIndex = 0;
      for (const [key, value] of allObjects) {
        const bytes = Buffer.from(typeof value === 'string' ? value : JSON.stringify(value));
        const longBody = key.startsWith(`${novelPrefix(LONG)}/本文/`);
        if (!longBody) statements.push(
          `INSERT INTO objects(object_key,size,updated_at,encoding,crc32,data) VALUES (${quote(key)},` +
            `${bytes.length},'2026-10-15T00:00:00+00:00','none',${crc32(bytes)},X'${bytes.toString('hex')}');`,
        );
        // 本文 (本文/ 配下) は content key なので S3 参照も作る。
        if (key.includes('/本文/')) {
          blobIndex += 1;
          const blobKey = `content/seed-${blobIndex}.bin`;
          const stored = longBody
            ? brotliCompressSync(bytes, { params: { [constants.BROTLI_PARAM_QUALITY]: 3 } }) : bytes;
          if (longBody) { decodedBytes += bytes.length; storedBytes += stored.length; }
          const digest = createHash('sha256').update(bytes).digest('hex');
          statements.push(
            `INSERT INTO content_objects(object_key,blob_key,size,stored_size,encoding,crc32,sha256,updated_at,content_type,verified) ` +
              `VALUES (${quote(key)},${quote(blobKey)},${bytes.length},${stored.length},'${longBody ? 'brotli' : 'none'}',${crc32(bytes)},` +
              `${quote(digest)},'2026-10-15T00:00:00+00:00','application/yaml',1);`,
          );
          fixture.objects.set(`/${bucket}/${prefix}/${blobKey}`, stored);
        }
      }
      // 移行済み相当へ切り替える (本文は S3 参照が優先される)。
      statements.push(
        `UPDATE app_state SET value_json='"s3"',value_yaml='s3' WHERE scope='inv' AND key='content_backend';`,
      );
      const file = join(workspace.work, 'seed.sql');
      writeFileSync(file, statements.join('\n'));
      runWrangler(
        [
          'd1',
          'execute',
          'DB',
          '--local',
          '--config',
          writerPath,
          '--persist-to',
          workspace.persist,
          '--file',
          file,
        ],
        { cwd: root },
      );
    },
    { fatal: true },
  );


  // --- 3. Worker を起動 ---------------------------------------------------
  await check(
    'writer and reader start as independent scripts',
    async () => {
      reader = await startDev({
        config: [readerPath, writerPath],
        port,
        persist: workspace.persist,
        cwd: root,
      });
      writer = { base: `${reader.base}/__writer` };
    },
    { fatal: true },
  );

  const fetchOn = (base, path, init = {}) => fetch(`${base}${path}`, {
    ...init,
    headers: { Connection: 'close', ...(init.headers ?? {}) },
    signal: init.signal ?? AbortSignal.timeout(120000),
  });

  // The running workerd owns D1; never start a CLI workerd against its SQLite.
  const sql = async (query) => {
    const response = await fetchOn(writer.base, '/__fixture__/sql', {
      method: 'POST',
      headers: { Authorization: `Bearer ${adminToken}`, 'content-type': 'application/json' },
      body: JSON.stringify({ queries: Array.isArray(query) ? query : [query] }),
    });
    assert.equal(response.status, 200, await response.clone().text());
    return response.json();
  };
  const scalar = async query => Object.values((await sql(query))[0].results[0])[0];
  let tableNames;
  const snapshot = async () => {
    tableNames ??= (await sql(
      "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_cf_%' ORDER BY name",
    ))[0].results.map(row => row.name);
    const results = await sql(tableNames.map(table => `SELECT * FROM "${table}"`));
    return Object.fromEntries(tableNames.map((table, index) => [
      table, results[index].results.map(row => JSON.stringify(row)).sort(),
    ]));
  };
  const admin = (base, path, init = {}) =>
    fetchOn(base, path, {
      ...init,
      headers: {
        Authorization: `Bearer ${adminToken}`,
        ...(init.headers ?? {}),
      },
    });

  const expectStatus = async (response, expected, label) => {
    if (response.status === expected) return;
    const body = await response.clone().text().catch(() => '');
    assert.equal(response.status, expected, `${label} must be ${expected}: ${body.slice(0, 400)}`);
  };

  // Writer readiness performs source initialization; reader readiness must not.
  await check(
    'both scripts can read the shared D1',
    async () => {
      for (const base of [writer.base, reader.base]) {
        const response = await admin(base, '/health/ready');
        await expectStatus(response, 200, `${base} readiness`);
        assert.equal((await response.json()).status, 'ready');
      }
    },
    { fatal: true },
  );

  // --- 4. 外部 API (reader が配信する) -----------------------------------
  let apiToken = null;
  await check('writer issues an external API token for the reader to use', async () => {
    const created = await admin(writer.base, '/api/external_api/token', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ name: 'read-worker-smoke' }),
    });
    await expectStatus(created, 200, 'POST /api/external_api/token');
    const body = await created.json();
    apiToken = body?.token?.token;
    assert.equal(typeof apiToken, 'string');
  });

  const external = (path, init = {}) =>
    fetchOn(reader.base, path, {
      ...init,
      headers: { Authorization: `Bearer ${apiToken}`, ...(init.headers ?? {}) },
    });

  await check('reader serves /api/v1 in json, jsonl and xml', async () => {
    const json = await external('/api/v1/novels?limit=10');
    await expectStatus(json, 200, 'GET /api/v1/novels');
    const payload = await json.json();
    assert(Array.isArray(payload?.data), 'the external list must return a data array');
    const titles = payload.data.map((entry) => entry.title);
    // 既定 (virtual=group) は Web UI と同じ 1 行にまとめるので、メンバー
    // ではなくバーチャル小説の行が並ぶ。
    assert(titles.includes(VIRTUAL.title), `the virtual novel must be listed: ${titles}`);
    assert(!titles.includes(NOVEL.title), `grouped members must not be listed: ${titles}`);

    const expanded = await external('/api/v1/novels?limit=10&virtual=expand');
    await expectStatus(expanded, 200, 'GET /api/v1/novels?virtual=expand');
    const expandedTitles = (await expanded.json()).data.map((entry) => entry.title);
    assert(
      expandedTitles.includes(NOVEL.title) && expandedTitles.includes(MEMBER.title),
      `expanded members must be listed individually: ${expandedTitles}`,
    );

    const jsonl = await external('/api/v1/novels?limit=10&format=jsonl');
    await expectStatus(jsonl, 200, 'GET /api/v1/novels?format=jsonl');
    const lines = (await jsonl.text()).split('\n').filter((line) => line.trim() !== '');
    assert(lines.length >= 1, `jsonl must contain one record per line: ${lines.length}`);
    for (const line of lines) JSON.parse(line);

    const xml = await external('/api/v1/novels?limit=10&format=xml');
    await expectStatus(xml, 200, 'GET /api/v1/novels?format=xml');
    const document = await xml.text();
    assert(document.startsWith('<?xml'), `xml output must be a document: ${document.slice(0, 40)}`);
    assert(document.includes(NOVEL.title), 'xml output must contain the novel title');
  });

  await check('reader refuses the external API without a credential', async () => {
    const response = await fetchOn(reader.base, '/api/v1/novels');
    await expectStatus(response, 401, 'GET /api/v1/novels without a token');
    const body = await response.text();
    assert(!body.includes(NOVEL.title), 'the library must not leak without a credential');
  });

  await check('reader serves the external API detail, TOC and section routes', async () => {
    const single = await external(`/api/v1/novels/${NOVEL.id}`);
    await expectStatus(single, 200, 'GET /api/v1/novels/1');
    const novel = await single.json();
    assert.equal(novel?.data?.title ?? novel?.title, NOVEL.title);

    const toc = await external(`/api/v1/novels/${NOVEL.id}/toc`);
    await expectStatus(toc, 200, 'GET /api/v1/novels/1/toc');
    const tocBody = await toc.text();
    for (const section of NOVEL.sections) {
      assert(tocBody.includes(section.subtitle), `the TOC must list ${section.subtitle}`);
    }

    const sections = await external(`/api/v1/novels/${NOVEL.id}/sections`);
    await expectStatus(sections, 200, 'GET /api/v1/novels/1/sections');
    const sectionsBody = await sections.text();
    for (const section of NOVEL.sections) {
      assert(sectionsBody.includes(section.body), `the body of ${section.subtitle} must be readable`);
    }
  });

  await check('reader serves MCP over POST', async () => {
    const response = await external('/api/v1/mcp', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' }),
    });
    await expectStatus(response, 200, 'POST /api/v1/mcp');
    const payload = await response.json();
    assert.equal(payload?.jsonrpc, '2.0');
    assert(Array.isArray(payload?.result?.tools), 'MCP must return its tool list');
  });
  // reader はキュー binding を持たないため、MCP のジョブ投入は必ず writer
  // へ転送される必要がある (転送されないと create_job が組立に失敗する)。
  await check('reader forwards MCP job tools to the writer', async () => {
    const mcp = async (method, params, id) => {
      const response = await external('/api/v2/mcp', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ jsonrpc: '2.0', id, method, params }),
      });
      await expectStatus(response, 200, `POST /api/v2/mcp ${method}`);
      const payload = await response.json();
      assert.equal(payload?.jsonrpc, '2.0');
      assert(!payload?.error, `MCP ${method} must not be a JSON-RPC error: ${JSON.stringify(payload?.error)}`);
      return payload?.result;
    };
    const listed = await mcp('tools/list', {}, 1);
    const names = (listed?.tools ?? []).map((tool) => tool.name);
    assert(names.includes('create_job') && names.includes('get_job_status'),
      `MCP must expose the job tools: ${names}`);
    const target = `999${Math.floor(Math.random() * 900000000) + 100000000}`;
    const created = await mcp('tools/call', {
      name: 'create_job',
      arguments: { kind: 'update', targets: [target] },
    }, 2);
    const createdText = created?.content?.[0]?.text ?? '';
    assert.equal(created?.isError, false, `create_job must succeed through the reader: ${createdText.slice(0, 300)}`);
    const createdBody = JSON.parse(createdText);
    assert.equal(createdBody?.jobs?.length, 1, JSON.stringify(createdBody));
    assert.equal(createdBody.jobs[0].status, 'queued', JSON.stringify(createdBody));
    assert.equal(typeof createdBody.jobs[0].job_id, 'string');
    const status = await mcp('tools/call', {
      name: 'get_job_status',
      arguments: { job_id: createdBody.jobs[0].job_id },
    }, 3);
    const statusText = status?.content?.[0]?.text ?? '';
    assert.equal(status?.isError, false, `get_job_status must succeed: ${statusText.slice(0, 300)}`);
    const statusBody = JSON.parse(statusText);
    assert.equal(statusBody?.kind, 'update');
    assert.equal(statusBody?.target, target);
  });

  // --- 5. ブラウザ read API (認証・CORS) ---------------------------------
  await check('reader enforces read API authentication', async () => {
    const anonymous = await fetchOn(reader.base, '/api/read/v1/novels');
    await expectStatus(anonymous, 401, 'GET /api/read/v1/novels without a credential');
    await anonymous.text();
    const authorized = await admin(reader.base, '/api/read/v1/novels');
    await expectStatus(authorized, 200, 'GET /api/read/v1/novels');
    const payload = await authorized.json();
    assert(Array.isArray(payload?.data), 'the read API must return a data array');
  });

  await check('reader applies the browser read API CORS policy', async () => {
    const allowed = await admin(reader.base, '/api/read/v1/novels', {
      headers: { Origin: allowedOrigin },
    });
    await expectStatus(allowed, 200, 'GET /api/read/v1/novels with an allowed origin');
    await allowed.text();
    assert.equal(
      allowed.headers.get('access-control-allow-origin'),
      allowedOrigin,
      'an allowed origin must be echoed back',
    );
    assert.equal(allowed.headers.get('access-control-allow-credentials'), 'true');

    const denied = await admin(reader.base, '/api/read/v1/novels', {
      headers: { Origin: 'https://attacker.example.test' },
    });
    await expectStatus(denied, 403, 'GET /api/read/v1/novels with a foreign origin');
    await denied.text();
    assert.equal(denied.headers.get('access-control-allow-origin'), null);

    const preflight = await fetchOn(reader.base, '/api/read/v1/novels', {
      method: 'OPTIONS',
      headers: {
        Origin: allowedOrigin,
        'Access-Control-Request-Method': 'GET',
        'Access-Control-Request-Headers': 'Range',
      },
    });
    await expectStatus(preflight, 204, 'OPTIONS /api/read/v1/novels');
    await preflight.text();
    assert.equal(preflight.headers.get('access-control-allow-origin'), allowedOrigin);

    const deniedPreflight = await fetchOn(reader.base, '/api/read/v1/novels', {
      method: 'OPTIONS',
      headers: {
        Origin: allowedOrigin,
        'Access-Control-Request-Method': 'POST',
      },
    });
    await expectStatus(deniedPreflight, 403, 'OPTIONS with a write method');
    await deniedPreflight.text();
  });

  await check('reader serves the browser favorite tags', async () => {
    const response = await admin(reader.base, '/api/read/v1/favorite-tags');
    await expectStatus(response, 200, 'GET /api/read/v1/favorite-tags');
    const payload = await response.json();
    assert.deepEqual(
      payload?.tags,
      ['favorites'],
      `unexpected favorite tags: ${JSON.stringify(payload)}`,
    );
  });

  await check('buffered listings and tag counts work without content storage or writer access', async () => {
    const first = 880001;
    const last = first + 50;
    const tag = 'お気に入り';
    const headers = { 'x-test-metadata-only': '1' };
    const ids = Array.from({ length: 51 }, (_, i) => first + i);
    await sql([
      ...ids.map(id => novelInsert({
        ...NOVEL, id, title: `Metadata ${id}`, fileTitle: `Metadata-${id}`,
        ncode: `m${id}`, tocUrl: `https://example.test/meta-${id}/`, sections: [],
      })),
      `UPDATE novels SET tags_json=json_array(${quote(tag)}, 'vs_991') WHERE id BETWEEN ${first} AND ${last}`,
      `INSERT INTO novel_tags(novel_id,position,tag,tag_fold)
       SELECT id,0,${quote(tag)},${quote(tag)} FROM novels WHERE id BETWEEN ${first} AND ${last}`,
    ]);
    try {
      const query = `?limit=50&offset=1&tag=${encodeURIComponent(tag)}`;
      for (const version of ['read/v1', 'v1', 'v2']) {
        const path = `/api/${version}/novels${query}`;
        const response = version === 'read/v1'
          ? await admin(reader.base, path, { headers })
          : await external(path, { headers });
        await expectStatus(response, 200, path);
        const page = await response.json();
        assert.equal(page.records_filtered, 51);
        assert.equal(page.offset, 1);
        assert.deepEqual(page.data.map(row => row.id), ids.slice(1));
        assert.deepEqual(page.data[0].tags, [tag]);
      }
      const list = await admin(reader.base, '/api/novels?q=Metadata&limit=50&start=1', { headers });
      await expectStatus(list, 200, 'internal metadata list');
      assert.deepEqual((await list.json()).data.map(row => row.id), ids.slice(1));
      for (const path of [`/api/novels/${first}`, `/api/read/v1/novels/${first}`]) {
        const detail = await admin(reader.base, path, { headers });
        await expectStatus(detail, 200, path);
        assert.equal((await detail.json()).title, `Metadata ${first}`);
      }
      const tags = await external('/api/v1/tags', { headers });
      await expectStatus(tags, 200, 'external tag counts');
      const counts = await tags.json();
      assert.equal(counts.find(row => row.name === tag)?.count, 51);
      assert(!counts.some(row => row.name === 'vs_991'));
      const mcp = await external('/api/v2/mcp', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          jsonrpc: '2.0', id: 17, method: 'tools/call',
          params: { name: 'list_novels', arguments: { tag, limit: 50, offset: 1 } },
        }),
      });
      await expectStatus(mcp, 200, 'MCP list');
      const payload = await mcp.json();
      assert.deepEqual(JSON.parse(payload.result.content[0].text).data.map(row => row.id), ids.slice(1));
      // MCP の list_tags が配信構成 (reader → writer 転送) で機能することを確認
      // する。Worker の MCP は HTTP の /api/v1/tags と同じ D1 スナップショット
      // 集計 (ExternalMetadataSource) を通る。
      const mcpTags = await external('/api/v2/mcp', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          jsonrpc: '2.0', id: 18, method: 'tools/call',
          params: { name: 'list_tags', arguments: {} },
        }),
      });
      await expectStatus(mcpTags, 200, 'MCP list_tags');
      const mcpTagsPayload = await mcpTags.json();
      const tagRows = JSON.parse(mcpTagsPayload.result.content[0].text);
      assert.equal(tagRows.find(row => row.name === tag)?.count, 51);
      assert(!tagRows.some(row => row.name === 'vs_991'));
      const count = await admin(reader.base, '/api/novels/count', { headers });
      await expectStatus(count, 200, 'library count');
      assert.equal((await count.json()).count, seeded.length + 51);
      const allIds = await admin(reader.base, '/api/novels/all_ids', { headers });
      await expectStatus(allIds, 200, 'all library IDs');
      assert.deepEqual((await allIds.json()).ids.slice(-51), ids);
    } finally {
      await sql(`DELETE FROM novels WHERE id BETWEEN ${first} AND ${last}`);
    }
  });

  // --- 6. EPUB (reader が生成する) ---------------------------------------
  const assertEpubBody = async (response, expected) => {
    await expectStatus(response, 200, 'EPUB response');
    assert.equal(response.headers.get('content-type'), 'application/epub+zip');
    const bytes = Buffer.from(await response.arrayBuffer());
    assertEpubShape(bytes);
    const text = epubText(bytes);
    for (const body of expected) {
      assert(text.includes(body), `the EPUB must contain ${body}`);
    }
    return bytes;
  };

  await check('reader serves the legacy EPUB route with real content', async () => {
    const response = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
    await assertEpubBody(
      response,
      NOVEL.sections.map((section) => section.marker),
    );
  });

  for (const novel of [PLAIN, MISSING_IMAGE]) {
    await check(
      novel.withIllustration
        ? 'repeated missing illustrations are probed once per EPUB'
        : 'image-free EPUB reads each immutable section only once',
      async () => {
        await sql([
          'CREATE TABLE fixture_epub_renewals (renewed INTEGER NOT NULL)',
          `CREATE TRIGGER fixture_epub_renewal AFTER UPDATE OF expires_at ON novel_reader_leases
           WHEN NEW.prefix = ${quote(novelPrefix(novel))}
           BEGIN INSERT INTO fixture_epub_renewals VALUES (1); END`,
        ]);
        try {
        const startIndex = fixture.requests.length;
        const start = performance.now();
        // With #1 blocked at most four GETs can open. With #4 blocked,
        // #1-3 can drain, so #5-7 must open before #4 returns.
        const blocked = novel.withIllustration ? 4 : 1;
        const held = novel.sections[blocked - 1];
        const heldKey = `${novelPrefix(novel)}/本文/${held.index} ${held.subtitle}.yaml`;
        fixture.holdNextSourceRead(await scalar(`SELECT blob_key FROM content_objects WHERE object_key=${quote(heldKey)}`));
        const pending = admin(reader.base, `/api/novels/${novel.id}/download.epub`, {
          headers: { 'x-test-epub-reads': '1' },
        });
        let overlapped = 0;
        {
          try {
            const deadline = Date.now() + 15000;
            while (Date.now() < deadline) {
              overlapped = fixture.requests.slice(startIndex).filter(request =>
                request.method === 'GET' && request.logicalKey.startsWith('content/')).length;
              if (fixture.heldCount() && overlapped >= blocked + 3) break;
              await new Promise(resolve => setTimeout(resolve, 25));
            }
          } finally {
            fixture.releaseHolds();
          }
        }
        const response = await pending;
        const headersMs = performance.now() - start;
        const reads = JSON.parse(response.headers.get('x-test-epub-reads'));
        const bytes = await assertEpubBody(response, [PLAIN.sections[0].marker]);
        assert.equal(
          (epubText(bytes).match(/挿絵なし検証本文/g) ?? []).length,
          novel.sections.length,
          'every section must survive bounded snapshot verification',
        );
        const requests = fixture.requests.slice(startIndex);
        const bodyReads = requests.filter(request =>
          request.method === 'GET' && request.logicalKey.startsWith('content/'));
        const imageProbes = requests.filter(request =>
          request.method === 'GET' &&
          request.logicalKey === `${novelPrefix(novel)}/挿絵/illust.png`);
        const renewals = await scalar('SELECT COUNT(*) FROM fixture_epub_renewals');
        console.log('    EPUB I/O ' + JSON.stringify({
          images: novel.withIllustration ? 'repeated-missing' : 'none',
          sections: novel.sections.length, bodyReads: bodyReads.length,
          renewals, reads, overlapped,
          imageProbes: imageProbes.length, totalRequests: requests.length,
          headersMs: Math.round(headersMs), totalMs: Math.round(performance.now() - start),
        }));
        assert.equal(overlapped, blocked + 3, 'refill each free slot while staying four-wide');
        const batches = Math.ceil(novel.sections.length / 100);
        assert.equal(reads.contentBatches, batches, 'one content lookup per snapshot window');
        assert.equal(reads.transferBatches, batches + 1, 'one transfer lookup per window plus settings');
        assert.equal(reads.coverBatches, 1, 'all absent cover candidates share one D1 query');
        assert.equal(reads.settings, 1, 'the three settings share a transfer lookup');
        assert.equal(reads.staging, 0, 'private stages must not probe logical transfer references');
        assert.equal(reads.singleContent, 0, 'individual section lookups must not return');
        assert(reads.singleTransfer < 40, 'only fixed metadata can use individual transfer lookups');
        assert.equal(bodyReads.length, novel.sections.length,
          'snapshot validation must not download the same immutable bodies again');
        assert.equal(imageProbes.length, novel.withIllustration ? 1 : 0,
          'missing-image probes must be bounded by distinct references');
        assert(renewals < novel.sections.length / 2,
          `opening chapters must not write a lease on every open (observed ${renewals} renewals)`);
        } finally {
          await sql(['DROP TRIGGER fixture_epub_renewal', 'DROP TABLE fixture_epub_renewals']);
        }
      },
    );
  }

  await check('long EPUB completes under simulated D1 and object-store latency', async () => {
    const startIndex = fixture.requests.length;
    fixture.simulateLatency(true);
    const start = performance.now();
    try {
      const response = await admin(reader.base, `/api/read/v1/novels/${LONG.id}/epub`, {
        headers: { 'x-test-epub-reads': 'delayed' },
        signal: AbortSignal.timeout(30_000),
      });
      const headersMs = Math.round(performance.now() - start);
      await expectStatus(response, 200, 'long EPUB');
      const epub = Buffer.from(await response.arrayBuffer());
      const totalMs = Math.round(performance.now() - start);
      const reads = JSON.parse(response.headers.get('x-test-epub-reads'));
      const bodies = fixture.requests.slice(startIndex).filter(r =>
        r.method === 'GET' && r.logicalKey.startsWith('content/'));
      const images = [...assertEpubShape(epub)].filter(([path]) => /\.(png|jpe?g)$/i.test(path));
      console.log('    Long EPUB ' + JSON.stringify({
        headersMs, totalMs, storedBytes, decodedBytes, reads, sections: bodies.length,
        images: images.length, bytes: epub.length,
      }));
      assert.equal((epubText(epub).match(/長編の本文を検証します。/g) ?? []).length, LONG.sections.length);
      assert.equal(images.length, latencyImages.length);
      assert.equal(bodies.length, LONG.sections.length);
      assert.equal(reads.staging, 0);
      assert(reads.calls >= 10, 'D1 latency instrumentation must be active');
      assert(totalMs < 30_000, 'the client deadline includes the complete ZIP');
    } finally {
      fixture.simulateLatency(false);
    }
  });

  await check('EPUB prefers transferred sections and ignores tombstoned covers', async () => {
    const base = novelPrefix(NOVEL);
    const first = NOVEL.sections[0];
    const sectionKey = `${base}/本文/${first.index} ${first.subtitle}.yaml`;
    const blob = 'content/reader-transferred-section.bin';
    const marker = '転送後の本文';
    const bytes = Buffer.from(JSON.stringify(sectionOf(NOVEL, { ...first, body: marker })));
    const sha = createHash('sha256').update(bytes).digest('hex');
    const jpg = `${base}/cover.jpg`;
    const png = `${base}/cover.png`;
    const now = "'2026-10-15T00:00:00+00:00'";
    fixture.objects.set(`/${bucket}/${prefix}/${blob}`, bytes);
    try {
      await sql([
        `INSERT INTO objects(object_key,size,updated_at,encoding,crc32,data) VALUES
          (${quote(jpg)},1,${now},'none',${crc32(Buffer.from([0]))},X'00'),
          (${quote(png)},${BUDGET_IMAGE.length},${now},'none',${crc32(BUDGET_IMAGE)},X'${BUDGET_IMAGE.toString('hex')}')`,
        `INSERT INTO transfer_object_refs(object_key,blob_key,size,sha256,backend,updated_at) VALUES
          (${quote(jpg)},'',0,'','deleted',${now}),
          (${quote(sectionKey)},${quote(blob)},${bytes.length},${quote(sha)},'s3',${now})`,
      ]);
      const response = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
      const epub = await assertEpubBody(response, [marker, NOVEL.sections[1].marker]);
      assert(!epubText(epub).includes(first.marker), 'superseded section must stay hidden');
      const images = [...assertEpubShape(epub)].filter(([name]) => /\.(?:png|jpe?g)$/i.test(name));
      assert.equal(images.length, 1, 'only the visible cover should be packaged');
      assert.deepEqual(images[0][1].subarray(0, 8), BUDGET_IMAGE.subarray(0, 8));
    } finally {
      fixture.objects.delete(`/${bucket}/${prefix}/${blob}`);
      await sql([
        `DELETE FROM transfer_object_refs WHERE object_key IN (${quote(jpg)},${quote(sectionKey)})`,
        `DELETE FROM objects WHERE object_key IN (${quote(jpg)},${quote(png)})`,
      ]);
    }
  });

  await check('resolved images survive a full bounded missing-image probe cache', async () => {
    const response = await admin(reader.base, `/api/novels/${IMAGE_BUDGET.id}/download.epub`);
    const bytes = await assertEpubBody(response, [IMAGE_BUDGET.sections[0].marker]);
    const entries = assertEpubShape(bytes);
    const images = [...entries].filter(([name]) => /\.(?:png|jpe?g|gif|webp)$/.test(name));
    assert.equal(images.length, 1, 'unlisted pooled images must still be resolved after 512 misses');
    assert.deepEqual(images[0][1].subarray(0, 8), BUDGET_IMAGE.subarray(0, 8));
    assert(epubText(bytes).includes(images[0][0].split('/').at(-1)),
      'the resolved image must be referenced by the book, not merely bundled');
  });

  await check('reader serves the UI EPUB route with real content', async () => {
    const response = await admin(reader.base, `/novels/${NOVEL.id}/download`);
    await assertEpubBody(
      response,
      NOVEL.sections.map((section) => section.marker),
    );
  });

  await check('reader serves the browser read API EPUB', async () => {
    const response = await admin(reader.base, `/api/read/v1/novels/${NOVEL.id}/epub`);
    await assertEpubBody(
      response,
      NOVEL.sections.map((section) => section.marker),
    );
  });

  await check('reader serves the browser read API EPUB for a virtual novel', async () => {
    const response = await fetchOn(
      reader.base,
      `/api/read/v1/novels/${VIRTUAL.id}/epub`,
      {
        headers: { Authorization: `Bearer ${adminToken}` },
        signal: AbortSignal.timeout(45000),
      },
    );
    await assertEpubBody(response, [
      ...NOVEL.sections.map((section) => section.marker),
      MEMBER.sections[0].marker,
    ]);
  });

  await check('reader serves the external API EPUB', async () => {
    const response = await external(`/api/v1/novels/${NOVEL.id}/epub`);
    await assertEpubBody(
      response,
      NOVEL.sections.map((section) => section.marker),
    );
  });

  await check('HEAD on the EPUB routes answers metadata without preparing the book', async () => {
    const probes = [
      ['HEAD /api/novels/{id}/download.epub',
        () => admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`, { method: 'HEAD' })],
      ['HEAD /novels/{id}/download',
        () => admin(reader.base, `/novels/${NOVEL.id}/download`, { method: 'HEAD' })],
      ['HEAD /api/read/v1/novels/{id}/epub',
        () => admin(reader.base, `/api/read/v1/novels/${NOVEL.id}/epub`, { method: 'HEAD' })],
      ['HEAD /api/v1/novels/{id}/epub',
        () => external(`/api/v1/novels/${NOVEL.id}/epub`, { method: 'HEAD' })],
      ['HEAD /api/virtual_novels/{id}/download.epub',
        () => admin(reader.base, `/api/virtual_novels/${VIRTUAL.id}/download.epub`, { method: 'HEAD' })],
    ];
    for (const [label, probe] of probes) {
      const startIndex = fixture.requests.length;
      const response = await probe();
      await expectStatus(response, 200, label);
      assert.equal(response.headers.get('content-type'), 'application/epub+zip',
        `${label} must keep the EPUB type`);
      assert(response.headers.get('content-disposition'),
        `${label} must keep the download name`);
      assert.equal(response.headers.get('content-length'), null,
        `${label} must not claim a body length`);
      assert.equal(response.headers.get('accept-ranges'), null,
        `${label} must not claim range support`);
      assert.equal((await response.arrayBuffer()).byteLength, 0,
        `${label} must not carry a body`);
      const requests = fixture.requests.slice(startIndex);
      const bodyReads = requests.filter(request =>
        request.method === 'GET' && request.logicalKey.startsWith('content/'));
      assert.equal(bodyReads.length, 0,
        `${label} must not read the novel body (the book is not prepared)`);
      const staged = requests.filter(request => request.logicalKey.startsWith(STAGING_PREFIX));
      assert.equal(staged.length, 0, `${label} must not stage anything`);
    }
  });

  await check('a HEAD probe leaves the EPUB capacity free for the next download', async () => {
    // 本文を用意しない HEAD は、重い処理の枠を保持したまま終わってはいけない
    // (保持したままだと次の EPUB が 503 memory_capacity になる)。
    const head = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`, { method: 'HEAD' });
    await expectStatus(head, 200, 'HEAD /api/novels/{id}/download.epub');
    await head.arrayBuffer();
    const response = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
    await assertEpubBody(
      response,
      NOVEL.sections.map((section) => section.marker),
    );
  });

  await check('normalized external EPUB HEAD routes do not prepare or retain a book', async () => {
    for (const path of [
      `/api/v1/novels/${NOVEL.id}/epub/`,
      `/api/v1//novels//${NOVEL.id}///epub//`,
    ]) {
      const startIndex = fixture.requests.length;
      const head = await external(path, { method: 'HEAD' });
      await expectStatus(head, 200, `HEAD ${path}`);
      assert.equal((await head.arrayBuffer()).byteLength, 0);
      const requests = fixture.requests.slice(startIndex);
      assert.equal(requests.filter(request =>
        request.method === 'GET' && request.logicalKey.startsWith('content/')).length, 0,
      `HEAD ${path} must not read the novel body`);
      assert.equal(requests.filter(request =>
        request.logicalKey.startsWith(STAGING_PREFIX)).length, 0,
      `HEAD ${path} must not stage anything`);
      await assertEpubBody(
        await external(path),
        NOVEL.sections.map(section => section.marker),
      );
    }
  });

  await check('reader serves the virtual novel EPUB with an unstamped legacy member', async () => {
    const response = await admin(reader.base, `/api/virtual_novels/${VIRTUAL.id}/download.epub`);
    await assertEpubBody(response, [
      ...NOVEL.sections.map((section) => section.marker),
      MEMBER.sections[0].marker,
    ]);
  });

  await check('reader delivers EPUB console lines to the writer PushHub', async () => {

    // 挿絵を解決できない EPUB は警告行を PushHub へ配信する。その行が
    // writer 側の履歴に届くこと (= reader が writer の DO を更新できたこと)。
    const response = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
    await assertEpubBody(
      response,
      NOVEL.sections.map((section) => section.marker),
    );

    let history = '';
    const deadline = Date.now() + 30000;
    while (Date.now() < deadline) {
      const hub = await admin(writer.base, '/api/history?stream=stdout');
      await expectStatus(hub, 200, 'GET /api/history');
      history = await hub.text();
      if (history.includes('挿絵')) break;
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
    assert(
      history.includes('挿絵'),
      `the reader EPUB warning must reach the writer PushHub: ${history.slice(0, 300)}`,
    );
  });

  // --- 7. 変更系は writer へ転送 (認証はそのまま) -------------------------
  await check('reader forwards mutations to the writer without bypassing auth', async () => {
    const anonymous = await fetchOn(reader.base, '/api/novels/freeze', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ ids: [NOVEL.id] }),
    });
    await expectStatus(anonymous, 401, 'POST /api/novels/freeze without a credential');
    await anonymous.text();
    const rejected = await sql('SELECT COUNT(*) AS count FROM frozen_novels');
    assert.equal(rejected[0].results[0].count, 0, 'a rejected mutation must not reach the writer state');

    const authorized = await admin(reader.base, '/api/novels/freeze', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ ids: [NOVEL.id] }),
    });
    await expectStatus(authorized, 200, 'POST /api/novels/freeze');
    await authorized.text();
    const applied = await sql(
      `SELECT COUNT(*) AS count FROM frozen_novels WHERE novel_id=${NOVEL.id};`,
    );
    assert.equal(
      applied[0].results[0].count,
      1,
      'the forwarded mutation must be applied by the writer',
    );

    const unfrozen = await admin(reader.base, '/api/novels/unfreeze', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ ids: [NOVEL.id] }),
    });
    await expectStatus(unfrozen, 200, 'POST /api/novels/unfreeze');
    await unfrozen.text();
    const cleared = await sql(
      `SELECT COUNT(*) AS count FROM frozen_novels WHERE novel_id=${NOVEL.id};`,
    );
    assert.equal(
      cleared[0].results[0].count,
      0,
      'the forwarded unfreeze must be applied by the writer',
    );
  });

  // epub_order の GET は reader がローカル実行し、POST は writer へ転送される。
  await check('reader serves epub_order reads and forwards writes to the writer', async () => {
    const anonymous = await fetchOn(reader.base, `/api/novels/${NOVEL.id}/epub_order`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ revision: 'fixture', order: [2, 1] }),
    });
    await expectStatus(anonymous, 401, 'POST epub_order without a credential');
    await anonymous.text();

    const dates = async () => {
      const response = await admin(reader.base, `/api/read/v1/novels/${NOVEL.id}`);
      await expectStatus(response, 200, 'browser read API novel dates');
      const body = await response.json();
      const novel = body.data ?? body;
      return { published: novel.general_lastup, updated: Date.parse(novel.last_update) };
    };
    const before = await dates();
    const view = await admin(reader.base, `/api/novels/${NOVEL.id}/epub_order`);
    await expectStatus(view, 200, 'GET epub_order via the reader');
    const first = await view.json();
    assert.equal(first.custom, false, 'a fresh novel must report the source order');
    assert.deepEqual(first.episodes.map((episode) => episode.position), [1, 2]);

    const posted = await admin(reader.base, `/api/novels/${NOVEL.id}/epub_order`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ revision: first.revision, order: [2, 1] }),
    });
    await expectStatus(posted, 200, 'POST epub_order forwarded to the writer');
    const updated = await posted.json();
    assert.equal(updated.custom, true);
    const changed = await dates();
    assert.equal(changed.published, before.published);
    assert(changed.updated > before.updated);
    assert.deepEqual(updated.episodes.map((episode) => episode.position), [2, 1]);

    // Read-after-write は service binding 越しにも成立する: reader の
    // 次の GET と EPUB 本文が writer が確定した並びを返す。
    const reread = await admin(reader.base, `/api/novels/${NOVEL.id}/epub_order`);
    await expectStatus(reread, 200, 'GET epub_order after the forwarded write');
    assert.deepEqual(
      (await reread.json()).episodes.map((episode) => episode.position),
      [2, 1],
      'the reader must observe the writer-applied order',
    );

    const epub = await admin(reader.base, `/api/read/v1/novels/${NOVEL.id}/epub`);
    const bytes = await assertEpubBody(epub, NOVEL.sections.map((section) => section.marker));
    const orderedText = epubText(bytes);
    assert(
      orderedText.indexOf(NOVEL.sections[1].marker) < orderedText.indexOf(NOVEL.sections[0].marker),
      'the reader EPUB body must follow the stored order',
    );

    const reset = await admin(reader.base, `/api/novels/${NOVEL.id}/epub_order`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ revision: updated.revision, reset: true }),
    });
    await expectStatus(reset, 200, 'POST epub_order reset via the reader');
    assert.equal((await reset.json()).custom, false, 'reset must restore the source order');
    const restored = await dates();
    assert.equal(restored.published, before.published);
    assert(restored.updated > changed.updated);
  });

  // --- 8. reader は source を書き換えない --------------------------------
  await check('reader performs no D1 write and no S3 source write', async () => {
    const before = await snapshot();
    const s3Before = fixture.requests.length;
    const reportBefore = fixture.reports.length;

    const response = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
    await assertEpubBody(
      response,
      NOVEL.sections.map((section) => section.marker),
    );
    const list = await external('/api/v1/novels?limit=10');
    await expectStatus(list, 200, 'GET /api/v1/novels');
    await list.text();

    const probe = await fetchOn(reader.base, '/__probe__/d1-writes');
    await expectStatus(probe, 200, 'GET /__probe__/d1-writes');
    const attempts = (await probe.json())?.attempts ?? [];
    assert.deepEqual(attempts, [], `the reader must not write D1: ${JSON.stringify(attempts)}`);
    assert.deepEqual(
      fixture.reports.slice(reportBefore),
      [],
      'the reader must not attempt a D1 write in any isolate',
    );

    const writes = fixture.requests
      .slice(s3Before)
      .filter((request) => request.method === 'PUT' || request.method === 'DELETE');
    const sourceWrites = writes.filter(
      (request) =>
        !request.logicalKey.startsWith('.narou-staging/') &&
        !request.logicalKey.startsWith('.narou-stage-journal/'),
    );
    assert.deepEqual(
      sourceWrites.map((request) => `${request.method} ${request.logicalKey}`),
      [],
      'the reader must not write or delete S3 source objects',
    );
    const staged = writes.filter(request => request.logicalKey.startsWith('.narou-staging/'));
    assert(staged.length > 0, 'the reader must stage EPUB data privately');

    assert.deepEqual(await snapshot(), before, 'the reader must not change the shared D1 database');
  });

  await check('reader removes its private staging objects after the EPUB', async () => {
    const deadline = Date.now() + 20000;
    let staged = fixture.stagedKeys();
    while (staged.length > 0 && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 250));
      staged = fixture.stagedKeys();
    }
    assert.deepEqual(staged, [], 'private staging objects must be cleaned up');
  });

  // --- 9. writer の重い処理を保持しても reader は配信を続ける --------------
  await check('reader keeps serving while the writer holds a heavy operation', async () => {
    // writer の EPUB 生成|source fixture でブロックする (実 OOM は起こさない)。
    fixture.holdNextSourceRead();
    const blocked = fetch(
      `${writer.base}/api/novels/${NOVEL.id}/download.epub`,
      {
        headers: { Authorization: `Bearer ${adminToken}`, Connection: 'close' },
        signal: AbortSignal.timeout(120000),
      },
    ).catch((error) => error);
    const deadline = Date.now() + 60000;
    while (fixture.heldCount() === 0 && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    assert(fixture.heldCount() > 0, 'the writer EPUB must be blocked on the source fixture');
    const busy = await admin(writer.base, `/api/novels/${NOVEL.id}/download.epub`);
    await expectStatus(busy, 503, 'a second heavy operation on the writer');
    assert.equal((await busy.json()).error, 'memory_capacity');
    const head = await admin(writer.base, `/api/novels/${NOVEL.id}/download.epub`, { method: 'HEAD' });
    await expectStatus(head, 200, 'HEAD must not compete for the occupied EPUB capacity');
    assert.equal((await head.arrayBuffer()).byteLength, 0);

    const list = await external('/api/v1/novels?limit=10');
    await expectStatus(list, 200, 'GET /api/v1/novels while the writer is busy');
    const payload = await list.json();
    assert(Array.isArray(payload?.data));

    const epub = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
    await assertEpubBody(
      epub,
      NOVEL.sections.map((section) => section.marker),
    );

    fixture.releaseHolds();
    const writerResult = await blocked;
    if (writerResult instanceof Error) {
      assert.fail(`the released writer request failed unexpectedly: ${writerResult.message}`);
    }
    await assertEpubBody(writerResult, NOVEL.sections.map(section => section.marker));
  });

  // --- 10. 配備 smoke (tests/read_worker_deployed.mjs) も同じ実 Worker で ----
  await check('the deployment smoke script passes against the reader', async () => {
    const script = join(root, 'tests', 'read_worker_deployed.mjs');
    const child = spawn(process.execPath, [script], {
      cwd: root,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: {
        ...process.env,
        BASE_URL: reader.base,
        NAROU_ADMIN_TOKEN: adminToken,
        CF_ACCESS_CLIENT_ID: '',
        CF_ACCESS_CLIENT_SECRET: '',
      },
    });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', chunk => { stdout += chunk; });
    child.stderr.on('data', chunk => { stderr += chunk; });
    const status = await new Promise((resolve, reject) => {
      child.once('error', reject);
      child.once('exit', resolve);
    });
    assert.equal(status, 0, `deployed reader smoke failed: ${stdout}\n${stderr}`);
    for (const line of stdout.trim().split('\n')) {
      console.log(`    ${line}`);
    }
  });

  // Failed producers may leave expiry-journal reservations for recovery.
  // Inject faults after checking cleanup of successful EPUB requests.
  await check('EPUB batches mutable D1 rechecks without reopening neighboring S3 chapters', async () => {
    const keys = PLAIN.sections.slice(0, 35).map(s =>
      `${novelPrefix(PLAIN)}/本文/${s.index} ${s.subtitle}.yaml`);
    const filter = `WHERE object_key IN (${keys.map(quote).join(',')})`;
    const marker = mode => `UPDATE app_state SET value_json='${JSON.stringify(mode)}',value_yaml='${mode}' WHERE scope='inv' AND key='content_backend'`;
    // As in initial seeding, only the isolated writer can install legacy
    // bodies in d1 mode. Every test read sees the restored migration marker.
    const writeLegacy = (statements, mode = 'migrating') =>
      sql([marker('d1'), ...statements, marker(mode)]);
    await sql([
      `CREATE TABLE fixture_saved_refs AS SELECT * FROM content_objects ${filter}`,
      `CREATE TABLE fixture_saved_bodies AS SELECT * FROM objects ${filter}`,
    ]);
    try {
      await writeLegacy([
        `DELETE FROM content_objects ${filter}`,
        ...keys.map((key, i) => {
          const section = PLAIN.sections[i];
          // Cross the verification byte limit several times with Brotli data.
          const bytes = Buffer.from(JSON.stringify(sectionOf(PLAIN, {
            ...section, body: section.body + '。'.repeat(5000),
          })));
          const data = brotliCompressSync(bytes);
          return `INSERT OR REPLACE INTO objects(object_key,size,updated_at,encoding,crc32,data) VALUES
            (${quote(key)},${bytes.length},'2026-10-15T00:00:00+00:00','brotli',${crc32(bytes)},X'${data.toString('hex')}')`;
        }),
      ]);
      const first = fixture.requests.length;
      const response = await admin(reader.base, `/api/read/v1/novels/${PLAIN.id}/epub`, {
        headers: { 'x-test-epub-reads': '1' },
      });
      const epub = await assertEpubBody(response, [PLAIN.sections[0].marker]);
      const reads = JSON.parse(response.headers.get('x-test-epub-reads'));
      const s3 = fixture.requests.slice(first).filter(r =>
        r.method === 'GET' && r.logicalKey.startsWith('content/')).length;
      console.log('    Mixed EPUB ' + JSON.stringify({ reads, d1: keys.length, s3 }));
      assert.equal((epubText(epub).match(/挿絵なし検証本文/g) ?? []).length, PLAIN.sections.length);
      assert.equal(s3, PLAIN.sections.length - keys.length);
      assert.equal(reads.inlineSections, keys.length * 2, 'each mutable body must be read and rehashed');
      assert.equal(reads.singleContent, 0);
      assert(reads.singleTransfer < keys.length);
      assert(reads.contentBatches > 3 && reads.contentBatches < keys.length);

      // The next S3 GET starts after the D1 run. Change an already-read
      // section, including its CRC, while the immutable read is paused.
      fixture.holdNextSourceRead();
      const pending = admin(reader.base, `/api/read/v1/novels/${PLAIN.id}/epub`).catch(error => error);
      try {
        const deadline = Date.now() + 15000;
        while (fixture.heldCount() === 0 && Date.now() < deadline) {
          await new Promise(resolve => setTimeout(resolve, 25));
        }
        assert.equal(fixture.heldCount(), 1);
        const revised = Buffer.from(JSON.stringify(sectionOf(PLAIN, PLAIN.sections[0])));
        await writeLegacy([`UPDATE objects SET size=${revised.length},encoding='none',crc32=${crc32(revised)},
          data=X'${revised.toString('hex')}' WHERE object_key=${quote(keys[0])}`]);
      } finally {
        fixture.releaseHolds();
        const result = await pending;
        if (result instanceof Error) throw result;
        await expectStatus(result, 500, 'a changed D1 body with a valid CRC');
        await result.text();
      }
      await writeLegacy([`UPDATE objects SET crc32=crc32+1 WHERE object_key=${quote(keys[0])}`]);
      const damaged = await admin(reader.base, `/api/read/v1/novels/${PLAIN.id}/epub`);
      await expectStatus(damaged, 500, 'an invalid inline D1 checksum');
      await damaged.text();
    } finally {
      await writeLegacy([
        `DELETE FROM objects ${filter}`,
        'INSERT INTO objects SELECT * FROM fixture_saved_bodies',
        'INSERT OR REPLACE INTO content_objects SELECT * FROM fixture_saved_refs',
        'DROP TABLE fixture_saved_refs', 'DROP TABLE fixture_saved_bodies',
      ], 's3');
    }
  });

  const assertSnapshotMutation = async (mutate) => {
    const key = `${novelPrefix(NOVEL)}/本文/${NOVEL.sections[0].index} ${NOVEL.sections[0].subtitle}.yaml`;
    const original = (await sql(`SELECT * FROM content_objects WHERE object_key=${quote(key)}`))[0].results[0];
    fixture.holdNextSourceRead();
    const pending = admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`)
      .catch(error => error);
    try {
      const deadline = Date.now() + 15000;
      while (fixture.heldCount() === 0 && Date.now() < deadline) {
        await new Promise(resolve => setTimeout(resolve, 25));
      }
      assert.equal(fixture.heldCount(), 1, 'the original immutable body must be pinned before publication');
      await mutate(original, key);
      fixture.releaseHolds();
      const response = await pending;
      if (response instanceof Error) throw response;
      await expectStatus(response, 500, 'an invalidated snapshot');
      assert.notEqual(response.headers.get('content-type'), 'application/epub+zip');
      await response.text();
    } finally {
      fixture.releaseHolds();
      const response = await pending;
      if (!(response instanceof Error) && !response.bodyUsed) await response.text();
      const columns = Object.keys(original);
      await sql(`INSERT OR REPLACE INTO content_objects(${columns.join(',')}) VALUES (` +
        columns.map(column => original[column] == null ? 'NULL' : quote(original[column])).join(',') + ')');
    }
  };

  await check('reader rejects a body republished after its first read', async () => {
    const blobKey = 'content/changed-during-epub.bin';
    const changed = Buffer.from(JSON.stringify(sectionOf(NOVEL, {
      ...NOVEL.sections[0], body: '取得中に差し替えた別の本文です。',
    })));
    fixture.objects.set(`/${bucket}/${prefix}/${blobKey}`, changed);
    try {
      await assertSnapshotMutation(async (_original, key) => {
        await sql(`UPDATE content_objects SET blob_key=${quote(blobKey)},` +
          `size=${changed.length},stored_size=${changed.length},encoding='none',` +
          `crc32=${crc32(changed)},sha256=${quote(createHash('sha256').update(changed).digest('hex'))} ` +
          `WHERE object_key=${quote(key)}`);
      });
    } finally {
      fixture.objects.delete(`/${bucket}/${prefix}/${blobKey}`);
    }
  });

  await check('reader rejects a body reference removed after its first read', async () => {
    await assertSnapshotMutation(async (_original, key) => {
      await sql(`DELETE FROM content_objects WHERE object_key=${quote(key)}`);
    });
  });

  await check('reader still validates the first S3 body against its published checksum', async () => {
    const key = `${novelPrefix(NOVEL)}/本文/${NOVEL.sections[0].index} ${NOVEL.sections[0].subtitle}.yaml`;
    const row = (await sql(`SELECT blob_key FROM content_objects WHERE object_key=${quote(key)}`))[0].results[0];
    const path = `/${bucket}/${prefix}/${row.blob_key}`;
    const original = fixture.objects.get(path);
    const damaged = Buffer.from(original.toString('utf8').replace('読み取り', '書き取り'));
    fixture.objects.set(path, damaged);
    try {
      const response = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
      await expectStatus(response, 500, 'a corrupt S3 body');
      assert.notEqual(response.headers.get('content-type'), 'application/epub+zip');
      await response.text();
    } finally {
      fixture.objects.set(path, original);
    }
  });

  // --- 11. 旧構成のマーカーが無い状態 -------------------------------------
  await check('reader keeps working without the legacy init markers', async () => {
    await sql("DELETE FROM app_state WHERE scope='inv' AND key IN ('content_backend','work_type_attributes_v2')");
    const before = await snapshot();

    const list = await external('/api/v1/novels?limit=10');
    await expectStatus(list, 200, 'GET /api/v1/novels');
    const payload = await list.json();
    assert(
      payload?.data?.some((entry) => entry.title === VIRTUAL.title),
      'the reader must still list the library',
    );

    const response = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
    await assertEpubBody(response, NOVEL.sections.map(section => section.marker));

    const probe = await fetchOn(reader.base, '/__probe__/d1-writes');
    const attempts = (await probe.json())?.attempts ?? [];
    assert.deepEqual(attempts, [], `the reader must not write D1: ${JSON.stringify(attempts)}`);
    assert.deepEqual(
      fixture.reports.filter((report) => report.path.includes('d1-write')),
      [],
      'the reader must not attempt a D1 write in any isolate',
    );
    assert.equal(
      await scalar(
        "SELECT COUNT(*) AS count FROM app_state WHERE scope='inv' AND key='content_backend'",
      ),
      0,
      'the reader must not recreate the content_backend marker',
    );
    assert.deepEqual(await snapshot(), before, 'the reader must not change the shared D1 database');
  });

  // --- 12. reader admission は writer 制御路でだけ行う -------------------
  await check('the novel-access control path rejects unauthenticated and forged calls', async () => {
    const control = (body, token) =>
      fetchOn(reader.base, '/api/control/novel-access', {
        method: 'POST',
        headers: {
          'content-type': 'application/json',
          ...(token ? { Authorization: `Bearer ${token}` } : {}),
        },
        body: JSON.stringify(body),
      });
    const prefix = novelPrefix(NOVEL);
    for (const token of [undefined, 'forged-token-0000']) {
      for (const op of [
        { op: 'admit', prefix, reader_id: 'forged-public' },
        { op: 'renew', prefix, lease: { reader_id: 'forged-public', epoch: 0, expires_at: 0 } },
        { op: 'release', prefix, lease: { reader_id: 'forged-public', epoch: 0, expires_at: 0 } },
        { op: 'gate_info', prefix },
      ]) {
        const response = await control(op, token);
        await expectStatus(response, 401, `${op.op} with${token ? ' a forged token' : 'out a token'}`);
        await response.text();
      }
    }
    // 認証済みでも存在しない lease の renew は gate が拒否する (CAS と同じ
    // 判定): 他 reader の lease を偽装できない。
    const forged = await control(
      { op: 'renew', prefix, lease: { reader_id: 'forged-nonexistent-reader', epoch: 0, expires_at: 1 } },
      adminToken,
    );
    await expectStatus(forged, 200, 'renew returns a domain verdict');
    const verdict = await forged.json();
    assert.equal(verdict.ok, false, 'a fabricated lease must not renew');
    // 偽造 release は他 reader の lease を消せない。
    const admitted = await control(
      { op: 'admit', prefix, reader_id: 'control-probe-reader', lease_secs: 30 },
      adminToken,
    );
    await expectStatus(admitted, 200, 'control admit');
    const admission = await admitted.json();
    assert.equal(admission.ok, true);
    assert.equal(admission.payload.lease.reader_id, 'control-probe-reader');
    const gateEpoch = await scalar(
      `SELECT epoch FROM novel_access_gates WHERE prefix=${quote(prefix)}`,
    );
    assert.equal(
      admission.payload.lease.epoch,
      gateEpoch,
      'the issued lease must pin the current gate epoch',
    );
    const spoofed = await control(
      {
        op: 'release',
        prefix,
        lease: { ...admission.payload.lease, reader_id: 'control-probe-impostor' },
      },
      adminToken,
    );
    await expectStatus(spoofed, 200, 'spoofed release');
    assert.equal((await spoofed.json()).ok, true, 'release is idempotent but scoped');
    assert.equal(
      await scalar(
        `SELECT COUNT(*) AS count FROM novel_reader_leases WHERE prefix=${quote(prefix)} ` +
          `AND reader_id='control-probe-reader'`,
      ),
      1,
      'a forged reader_id must not release another reader',
    );
    const released = await control(
      { op: 'release', prefix, lease: admission.payload.lease },
      adminToken,
    );
    await expectStatus(released, 200, 'release');
    assert.equal((await released.json()).ok, true);
    assert.equal(
      await scalar(
        `SELECT COUNT(*) AS count FROM novel_reader_leases WHERE prefix=${quote(prefix)} ` +
          `AND reader_id='control-probe-reader'`,
      ),
      0,
      'the real lease must be released at the authority',
    );
  });

  await check('closed or replaced gates reject reader delivery and stale leases', async () => {
    const prefix = novelPrefix(NOVEL);
    try {
      // writer が gate を閉じた状態 (= drain/commit 中) を再現する。
      await sql(
        `UPDATE novel_access_gates SET closed=1,owner='smoke-writer',epoch=epoch+1,` +
          `updated_at=unixepoch() WHERE prefix=${quote(prefix)}`,
      );
      const blocked = await external(`/api/v1/novels/${NOVEL.id}`);
      await expectStatus(blocked, 503, 'delivery must refuse admission on a closed gate');
      const body = await blocked.text();
      assert.match(body, /novel_recovering/, 'the rejection must report the closed gate');
      // The grouped row is open, but its member's title is still protected.
      const list = await external('/api/v1/novels');
      await expectStatus(list, 503, 'grouped list must reject a closed member');
      assert.equal((await list.json()).error.code, 'novel_recovering');
      const tags = await external('/api/v1/tags');
      await expectStatus(tags, 503, 'tag counts must reject a closed record');
      assert.equal((await tags.json()).error.code, 'novel_recovering');
      const epubBlocked = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
      await expectStatus(epubBlocked, 503, 'EPUB generation must refuse admission on a closed gate');
      assert.match(await epubBlocked.text(), /novel_recovering/, 'the EPUB failure must report the closed gate');
      // gate が (閉鎖→再公開で) 置き換わると旧 epoch の lease は CAS で拒否される。
      const stale = await fetchOn(reader.base, '/api/control/novel-access', {
        method: 'POST',
        headers: { 'content-type': 'application/json', Authorization: `Bearer ${adminToken}` },
        body: JSON.stringify({
          op: 'renew',
          prefix,
          lease: { reader_id: 'vanished-reader', epoch: 0, expires_at: 1 },
        }),
      });
      await expectStatus(stale, 200, 'renew verdict');
      const staleVerdict = await stale.json();
      assert.equal(staleVerdict.ok, false, 'a stale-epoch lease must not renew');
      assert.match(staleVerdict.error ?? '', /novel_recovering/, 'a closed gate must be reported as novel_recovering');
      await sql(
        `UPDATE novel_access_gates SET closed=0,owner=NULL,updated_at=unixepoch() ` +
          `WHERE prefix=${quote(prefix)}`,
      );
      // gate が開いたまま同じ epoch なら、リース行の死滅は novel_lease_expired、
      // 別 epoch の行が残る置き換えは novel_recovering と区別される。
      const openEpoch = await scalar(
        `SELECT epoch FROM novel_access_gates WHERE prefix=${quote(prefix)}`,
      );
      const missingRow = await fetchOn(reader.base, '/api/control/novel-access', {
        method: 'POST',
        headers: { 'content-type': 'application/json', Authorization: `Bearer ${adminToken}` },
        body: JSON.stringify({
          op: 'renew',
          prefix,
          lease: { reader_id: 'vanished-reader', epoch: openEpoch, expires_at: 1 },
        }),
      });
      await expectStatus(missingRow, 200, 'open-gate renew verdict');
      const missingVerdict = await missingRow.json();
      assert.equal(missingVerdict.ok, false, 'a missing lease row must not renew');
      assert.match(missingVerdict.error ?? '', /novel_lease_expired/, 'a dead lease row must be reported as novel_lease_expired');
      await sql(
        `INSERT INTO novel_reader_leases(prefix,reader_id,epoch,expires_at) ` +
          `VALUES (${quote(prefix)},'stale-reader',${openEpoch + 1},${Math.floor(Date.now() / 1000) + 60})`,
      );
      const staleRow = await fetchOn(reader.base, '/api/control/novel-access', {
        method: 'POST',
        headers: { 'content-type': 'application/json', Authorization: `Bearer ${adminToken}` },
        body: JSON.stringify({
          op: 'renew',
          prefix,
          lease: { reader_id: 'stale-reader', epoch: openEpoch, expires_at: 1 },
        }),
      });
      await expectStatus(staleRow, 200, 'other-epoch renew verdict');
      const staleRowVerdict = await staleRow.json();
      assert.equal(staleRowVerdict.ok, false, 'a replaced lease row must not renew');
      assert.match(staleRowVerdict.error ?? '', /novel_recovering/, 'a lease row at another epoch must be reported as novel_recovering');
      await sql(
        `DELETE FROM novel_reader_leases WHERE prefix=${quote(prefix)} AND reader_id='stale-reader'`,
      );
      const recovered = await external(`/api/v1/novels/${NOVEL.id}`);
      await expectStatus(recovered, 200, 'delivery resumes once the gate reopens');
      await recovered.text();
    } finally {
      await sql(
        `UPDATE novel_access_gates SET closed=0,owner=NULL WHERE prefix=${quote(prefix)}`,
      );
      await sql(`DELETE FROM novel_reader_leases WHERE prefix=${quote(prefix)}`);
    }
  });

  await check('an in-flight read holds the delegated lease until EOF or safe expiry', async () => {
    const prefix = novelPrefix(NOVEL);
    try {
      fixture.holdNextSourceRead();
      const pending = admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
      const deadline = Date.now() + 30000;
      while (fixture.heldCount() === 0 && Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 50));
      }
      assert.equal(fixture.heldCount(), 1, 'the read must be in flight before inspecting its lease');
      const rows = (
        await sql(`SELECT reader_id,epoch,expires_at FROM novel_reader_leases WHERE prefix=${quote(prefix)}`)
      )[0].results;
      assert.equal(rows.length, 1, 'the in-flight reader must hold exactly one delegated lease');
      const gateEpoch = await scalar(
        `SELECT epoch FROM novel_access_gates WHERE prefix=${quote(prefix)}`,
      );
      assert.equal(
        rows[0].epoch,
        gateEpoch,
        'the lease delegated through the writer keeps the admitted epoch',
      );
      const now = Math.floor(Date.now() / 1000);
      assert(
        rows[0].expires_at > now && rows[0].expires_at <= now + 31,
        `the lease must carry its bounded TTL: ${JSON.stringify(rows[0])}`,
      );
      fixture.releaseHolds();
      const response = await pending;
      if (response instanceof Error) throw response;
      await assertEpubBody(response, NOVEL.sections.map((section) => section.marker));
      assert.equal(
        await scalar(`SELECT COUNT(*) AS count FROM novel_reader_leases WHERE prefix=${quote(prefix)}`),
        0,
        'a completed read must release its lease',
      );
    } finally {
      fixture.releaseHolds();
      await sql(`DELETE FROM novel_reader_leases WHERE prefix=${quote(prefix)}`);
    }
  });

  await check('a cancelled read cannot pin a lease forever', async () => {
    const prefix = novelPrefix(NOVEL);
    const controller = new AbortController();
    try {
      fixture.holdNextSourceRead();
      const pending = fetchOn(reader.base, `/api/novels/${NOVEL.id}/download.epub`, {
        headers: { Authorization: `Bearer ${adminToken}` },
        signal: controller.signal,
      }).catch((error) => error);
      const deadline = Date.now() + 30000;
      while (fixture.heldCount() === 0 && Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 50));
      }
      assert.equal(fixture.heldCount(), 1, 'the read must be in flight before cancellation');
      const issued = (
        await sql(`SELECT reader_id,expires_at FROM novel_reader_leases WHERE prefix=${quote(prefix)}`)
      )[0].results;
      assert.equal(issued.length, 1, 'cancellation must begin with a real delegated lease');
      controller.abort();
      fixture.releaseHolds();
      await pending;
      // Observe release or actual expiry, not merely a TTL-shaped timestamp:
      // a detached renewal loop must not keep the abandoned reader alive.
      const expiryDeadline = (issued[0].expires_at + 2) * 1000;
      let active;
      do {
        active = (
          await sql(`SELECT reader_id,expires_at FROM novel_reader_leases WHERE prefix=${quote(prefix)} AND expires_at>unixepoch()`)
        )[0].results;
        for (const row of active) {
          assert.equal(row.reader_id, issued[0].reader_id, 'cancellation cannot create a new reader identity');
          assert(row.expires_at <= issued[0].expires_at + 1,
            `an abandoned reader must not continue renewing: ${JSON.stringify(row)}`);
        }
        if (active.length === 0 || Date.now() >= expiryDeadline) break;
        await new Promise((resolve) => setTimeout(resolve, 50));
      } while (true);
      assert.equal(active.length, 0, 'the cancelled reader must release or naturally expire');
      const next = await admin(reader.base, `/api/novels/${NOVEL.id}/download.epub`);
      await assertEpubBody(next, NOVEL.sections.map((section) => section.marker));
    } finally {
      fixture.releaseHolds();
      await sql(`DELETE FROM novel_reader_leases WHERE prefix=${quote(prefix)}`);
    }
  });

  await check('browser EPUB conversion plan is served on v1, v2 and read/v1 with direct S3 inputs and a real wasm conversion', async () => {
    const artifactDir = join(root, 'public', 'assets', 'epub-wasm');
    const artifactManifest = JSON.parse(readFileSync(join(artifactDir, 'manifest.json'), 'utf8'));
    const plainPrefix = novelPrefix(PLAIN);
    const textKey = `${plainPrefix}/novel.txt`;
    const blobKey = 'content/browser-plan-text.bin';
    // Brotli content-object payload plus a dedup-pool illustration referenced
    // only by the converted text (not discoverable by listing `<prefix>/挿絵`).
    const textBytes = Buffer.from(
      'Reader Plain Novel\nSmoke Author\n\nブラウザ変換の検証本文です。\n' +
      `<img src="挿絵/${budgetImageHash}.png">\n`,
    );
    const storedText = brotliCompressSync(textBytes, { params: { [constants.BROTLI_PARAM_QUALITY]: 3 } });
    const textSha = createHash('sha256').update(textBytes).digest('hex');
    const fixturePath = `/${bucket}/${prefix}/${blobKey}`;
    const previousKeep = await sql("SELECT value_json FROM app_state WHERE scope='local' AND key='convert.keep-txt'");
    await sql([
      `INSERT OR REPLACE INTO content_objects(object_key,blob_key,size,stored_size,encoding,crc32,sha256,updated_at,content_type,verified) ` +
        `VALUES (${quote(textKey)},${quote(blobKey)},${textBytes.length},${storedText.length},'brotli',${crc32(textBytes)},${quote(textSha)},'2026-10-15T00:00:00+00:00','text/plain',1)`,
      `INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('local','convert.keep-txt','true','true') ` +
        `ON CONFLICT(scope,key) DO UPDATE SET value_json='true',value_yaml='true'`,
    ]);
    fixture.objects.set(fixturePath, storedText);

    function parseZip(bytes) {
      let eocd = -1;
      for (let i = bytes.length - 22; i >= 0; i -= 1) if (bytes.readUInt32LE(i) === 0x06054b50) { eocd = i; break; }
      assert(eocd >= 0, 'ZIP end of central directory missing');
      const count = bytes.readUInt16LE(eocd + 10);
      let cursor = bytes.readUInt32LE(eocd + 16);
      const entries = new Map();
      for (let n = 0; n < count; n += 1) {
        assert.equal(bytes.readUInt32LE(cursor), 0x02014b50);
        const method = bytes.readUInt16LE(cursor + 10);
        const compressedSize = bytes.readUInt32LE(cursor + 20);
        const nameLength = bytes.readUInt16LE(cursor + 28);
        const extraLength = bytes.readUInt16LE(cursor + 30);
        const commentLength = bytes.readUInt16LE(cursor + 32);
        const localOffset = bytes.readUInt32LE(cursor + 42);
        const name = bytes.subarray(cursor + 46, cursor + 46 + nameLength).toString('utf8');
        const localNameLength = bytes.readUInt16LE(localOffset + 26);
        const localExtraLength = bytes.readUInt16LE(localOffset + 28);
        const dataStart = localOffset + 30 + localNameLength + localExtraLength;
        const compressed = bytes.subarray(dataStart, dataStart + compressedSize);
        entries.set(name, method === 0 ? Buffer.from(compressed) : inflateRawSync(compressed));
        cursor += 46 + nameLength + extraLength + commentLength;
      }
      return entries;
    }

    try {
      let plan;
      for (const apiPrefix of ['/api/v1', '/api/v2']) {
        const response = await fetchOn(reader.base, `${apiPrefix}/novels/${PLAIN.id}/browser-epub/plan`, {
          headers: { Authorization: `Bearer ${apiToken}` },
        });
        await expectStatus(response, 200, `${apiPrefix} browser plan`);
        const body = await response.json();
        assert.equal(body.supported, true, `${apiPrefix} plan must be supported: ${JSON.stringify(body)}`);
        assert.equal(body.schema_version, artifactManifest.schema_version);
        assert.equal(body.plan.engine.build_id, artifactManifest.build_id);
        plan = body.plan;
      }
      const readPlan = await fetchOn(reader.base, `/api/read/v1/novels/${PLAIN.id}/browser-epub/plan`, {
        headers: { Authorization: `Bearer ${adminToken}`, Origin: allowedOrigin },
      });
      await expectStatus(readPlan, 200, 'read/v1 browser plan');
      assert.equal(readPlan.headers.get('access-control-allow-origin'), allowedOrigin);
      assert.equal(readPlan.headers.get('access-control-allow-credentials'), 'true');
      assert.equal(readPlan.headers.get('cache-control'), 'no-store');
      const readBody = await readPlan.json();
      assert.equal(readBody.supported, true, JSON.stringify(readBody));
      const denied = await fetchOn(reader.base, `/api/read/v1/novels/${PLAIN.id}/browser-epub/plan`, {
        headers: { Authorization: `Bearer ${adminToken}`, Origin: 'https://denied.example' },
      });
      await expectStatus(denied, 403, 'browser plan rejects an untrusted origin');
      assert.equal(denied.headers.get('access-control-allow-origin'), null);

      const text = plan.inputs.find((input) => input.role === 'text');
      const illustration = plan.inputs.find((input) => input.role === 'illustration');
      assert(text && illustration, 'plan must include converted text and the pool-only illustration');
      assert.equal(text.key, textKey);
      assert.equal(text.encoding, 'brotli');
      assert.equal(text.size, textBytes.length);
      assert.equal(text.stored_size, storedText.length);
      assert(text.url.includes(`/${bucket}/${prefix}/${blobKey}?`), 'signed physical key must include deployment prefix');
      assert(illustration.url.includes('X-Amz-Signature='), 'illustration must be presigned');
      assert(plan.stored_illustrations.includes('挿絵/' + budgetImageHash + '.png'), 'pool-only illustration must be discovered');
      const signedText = Buffer.from(await (await fetch(text.url)).arrayBuffer());
      assert.deepEqual(signedText, storedText, 'presigned text URL must serve the stored brotli object');

      // Real wasm ABI against the live plan: fetch inputs directly through the
      // signed URLs, stage in JS slots, and emit EPUB chunks.
      const wasmBytes = Buffer.from(await (await fetch(plan.engine.wasm_url)).arrayBuffer());
      assert.equal(createHash('sha256').update(wasmBytes).digest('hex'), plan.engine.wasm_sha256);
      const glueResponse = await fetch(plan.engine.loader_url);
      assert.equal(glueResponse.status, 200);
      assert.equal(glueResponse.headers.get('access-control-allow-origin'), '*');
      const glue = await import(pathToFileURL(join(artifactDir, 'epub_wasm.js')).href);
      await glue.default({ module_or_path: wasmBytes });
      const info = JSON.parse(await glue.codec_info());
      assert.equal(info.build_id, plan.engine.build_id);
      const inputBlobs = new Map();
      async function readInput(key, offset, length) {
        assert(length >= 0 && length <= 65536);
        const input = plan.inputs.find((entry) => entry.key === key);
        assert(input, `unknown input: ${key}`);
        if (!inputBlobs.has(key)) {
          const response = await fetch(input.url);
          assert.equal(response.status, 200, `input fetch ${key}`);
          inputBlobs.set(key, Buffer.from(await response.arrayBuffer()));
        }
        const raw = inputBlobs.get(key);
        return new Uint8Array(raw.subarray(offset, offset + length));
      }
      const staged = new Map();
      async function stagedRead(key, offset, length) {
        assert(length >= 0 && length <= 65536);
        const all = Buffer.concat(staged.get(key) ?? []);
        return new Uint8Array(all.subarray(offset, offset + length));
      }
      async function stagedWrite(key, chunk) {
        assert(chunk.length <= 65536);
        if (!staged.has(key)) staged.set(key, []);
        staged.get(key).push(Buffer.from(chunk));
      }
      async function stagedDelete(key) { staged.delete(key); }
      const outputChunks = [];
      async function writeOutput(chunk) {
        assert(chunk.length <= 65536);
        outputChunks.push(Buffer.from(chunk));
      }
      const progress = () => {};
      const summary = JSON.parse(await glue.convert_epub(
        JSON.stringify(plan), readInput, stagedRead, stagedWrite, stagedDelete, writeOutput, progress,
      ));
      const browserEpub = Buffer.concat(outputChunks);
      assert.equal(summary.bytes_written, browserEpub.length);
      assert.equal(staged.size, 0, 'browser conversion must clean staged slots');
      const browserEntries = parseZip(browserEpub);
      assert.equal(browserEntries.get('mimetype').toString('utf8'), 'application/epub+zip');
      assert(Array.from(browserEntries.values()).some((bytes) => bytes.includes(Buffer.from('ブラウザ変換の検証本文です。'))),
        'browser EPUB must contain the converted text marker');
      assert(Array.from(browserEntries.keys()).some((name) => name.startsWith('item/image/')), 'browser EPUB must contain the illustration');

      // The same cached lane served by the Worker must produce identical EPUB
      // entry bytes (ZIP timestamps/ordering are not compared here).
      const workerEpubResponse = await admin(reader.base, `/api/read/v1/novels/${PLAIN.id}/epub`);
      await expectStatus(workerEpubResponse, 200, 'Worker cached-lane EPUB');
      const workerEntries = parseZip(Buffer.from(await workerEpubResponse.arrayBuffer()));
      assert.deepEqual(Array.from(browserEntries.keys()).sort(), Array.from(workerEntries.keys()).sort(),
        'browser and Worker EPUB entry names must match');
      // OPF embeds the conversion wall-clock timestamp (`dcterms:modified`),
      // so normalize only that field; every other entry is byte-exact and
      // OPF is otherwise identical.
      const normalizeEntry = (name, bytes) => name.endsWith('.opf')
        ? Buffer.from(bytes.toString('utf8').replace(/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z/g, '<timestamp>'))
        : bytes;
      for (const [name, bytes] of browserEntries) {
        assert.deepEqual(normalizeEntry(name, bytes), normalizeEntry(name, workerEntries.get(name)), `EPUB entry differs: ${name}`);
      }

      // Web UI global setting exposes the browser EPUB switch (default true)
      // and turning it off through /api/global_setting stops plan issuance.
      const viewResponse = await admin(reader.base, '/api/global_setting');
      await expectStatus(viewResponse, 200, 'global setting view');
      const view = await viewResponse.json();
      const toggle = view.settings.find((item) => item.name === 'convert.browser-epub');
      assert(toggle, 'convert.browser-epub must be present in the Web UI settings view');
      assert.equal(toggle.scope, 'global');
      assert.equal(toggle.tab, 'global');
      assert.equal(toggle.var_type, 'boolean');
      assert.equal(toggle.default_value, true, 'browser EPUB toggle defaults to true');
      const postSetting = async (value) => {
        const response = await admin(writer.base, '/api/global_setting', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ settings: { 'convert.browser-epub': value } }),
        });
        await expectStatus(response, 200, 'POST /api/global_setting browser toggle');
        const body = await response.json();
        assert.equal(body.success, true, JSON.stringify(body));
        assert.equal(body.settings['convert.browser-epub'], value);
      };
      const planPath = '/api/read/v1/novels/' + PLAIN.id + '/browser-epub/plan';
      await postSetting(false);
      const switchedOff = await admin(reader.base, planPath);
      await expectStatus(switchedOff, 200, 'browser EPUB disabled by Web UI setting');
      const switchedOffBody = await switchedOff.json();
      assert.equal(switchedOffBody.supported, false);
      assert.equal(switchedOffBody.fallback_reason, 'browser_epub_disabled');
      assert.equal(switchedOffBody.plan, undefined);
      await postSetting(true);
      const switchedOn = await admin(reader.base, planPath);
      await expectStatus(switchedOn, 200, 'browser EPUB re-enabled by Web UI setting');
      assert.equal((await switchedOn.json()).supported, true);

      // Turning keep-txt off must not restrict browser conversion: the plan
      // switches to the raw source render lane instead of requiring novel.txt.
      await sql("UPDATE app_state SET value_json='false',value_yaml='false' WHERE scope='local' AND key='convert.keep-txt'");
      const uncached = await admin(reader.base, `/api/read/v1/novels/${PLAIN.id}/browser-epub/plan`);
      await expectStatus(uncached, 200, 'uncached source browser plan');
      const uncachedBody = await uncached.json();
      assert.equal(uncachedBody.supported, true, JSON.stringify(uncachedBody));
      assert(uncachedBody.plan.source, 'keep-txt off must use raw source rendering');
      assert(!uncachedBody.plan.inputs.some((input) => input.role === 'text'), 'source plan has no converted-text input');
      assert.equal(uncachedBody.plan.source.sections.length, PLAIN.sections.length);
      assert.equal(uncachedBody.plan.inputs.filter((input) => input.role === 'section').length, PLAIN.sections.length);
      assert.equal(uncachedBody.plan.source.toc.subtitles.length, PLAIN.sections.length);
    } finally {
      fixture.objects.delete(fixturePath);
      await sql([
        "DELETE FROM content_objects WHERE object_key=" + quote(textKey),
        "DELETE FROM app_state WHERE scope='local' AND key='convert.keep-txt'",
        "DELETE FROM app_state WHERE scope='global' AND key='convert.browser-epub'",
      ]);
      if (previousKeep?.[0]?.results?.[0]) {
        const row = previousKeep[0].results[0];
        await sql(`INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('local','convert.keep-txt',${quote(row.value_json)},${quote(JSON.parse(row.value_json) === true ? 'true' : 'false')})`);
      }
    }
  });

  await check('browser EPUB source plans batch leased section reads under S3 latency', async () => {
    const saved = await sql("SELECT value_json,value_yaml FROM app_state WHERE scope='local' AND key='convert.keep-txt'");
    await sql("INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('local','convert.keep-txt','false','false') ON CONFLICT(scope,key) DO UPDATE SET value_json='false',value_yaml='false'");
    fixture.simulateLatency(true);
    try {
      const startIndex = fixture.requests.length;
      const start = performance.now();
      const response = await admin(reader.base, `/api/read/v1/novels/${PLAIN.id}/browser-epub/plan`, {
        headers: { 'x-test-epub-reads': '1' },
        signal: AbortSignal.timeout(60_000),
      });
      const elapsedMs = Math.round(performance.now() - start);
      await expectStatus(response, 200, 'uncached browser plan under latency');
      const body = await response.json();
      const reads = JSON.parse(response.headers.get('x-test-epub-reads'));
      const sectionReads = fixture.requests.slice(startIndex).filter(request =>
        request.method === 'GET' && request.logicalKey.startsWith('content/'));
      console.log('    Browser source plan ' + JSON.stringify({ elapsedMs, sectionReads: sectionReads.length, reads }));
      assert.equal(body.supported, true, JSON.stringify(body));
      assert.equal(body.plan.source.sections.length, PLAIN.sections.length);
      assert.equal(sectionReads.length, PLAIN.sections.length, 'prefetching must fetch each section body once');
      assert(reads.singleTransfer < 40,
        `section reads must batch transfer lookups (saw ${reads.singleTransfer} single-key queries)`);
      assert.equal(reads.singleContent, 0, 'source plan must batch content lookups');
      assert(reads.transferBatches >= 4, 'section batches must use one transfer lookup per window');
      assert(reads.contentBatches >= 4, 'section batches must use one content lookup per window');
      assert(elapsedMs < 20_000, `source plan exceeded the latency budget (${elapsedMs}ms)`);
    } finally {
      fixture.simulateLatency(false);
      const row = saved?.[0]?.results?.[0];
      if (row) {
        await sql(`INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('local','convert.keep-txt',${quote(row.value_json)},${quote(row.value_yaml)}) ON CONFLICT(scope,key) DO UPDATE SET value_json=excluded.value_json,value_yaml=excluded.value_yaml`);
      } else {
        await sql("DELETE FROM app_state WHERE scope='local' AND key='convert.keep-txt'");
      }
    }
  });

  await check('browser EPUB cached plans batch illustration lookups and probe each layout once', async () => {
    const plainPrefix = novelPrefix(PLAIN);
    const textKey = `${plainPrefix}/novel.txt`;
    const blobKey = 'content/browser-plan-image-batch.bin';
    const textBytes = Buffer.from(`${PLAIN.title}\n${PLAIN.author}\n\n挿絵バッチ検証本文です。\n`);
    const textSha = createHash('sha256').update(textBytes).digest('hex');
    const addedObjects = [];
    const savedKeep = await sql("SELECT value_json,value_yaml FROM app_state WHERE scope='local' AND key='convert.keep-txt'");
    try {
      // 16 hash-named illustrations live only at the legacy `挿絵/` layout:
      // each must probe the pool, fall back once, and reuse that decision for
      // presigning. 8 ordinary legacy names need a single metadata GET.
      for (let index = 0; index < 16; index += 1) {
        const bytes = Buffer.concat([BUDGET_IMAGE, Buffer.from(`pool-fallback-${index}`)]);
        const hash = createHash('sha256').update(bytes).digest('hex');
        const path = `/${bucket}/${prefix}/${plainPrefix}/挿絵/${hash}.png`;
        fixture.objects.set(path, bytes);
        addedObjects.push(path);
      }
      for (let index = 0; index < 8; index += 1) {
        const path = `/${bucket}/${prefix}/${plainPrefix}/挿絵/batch-plain-${index}.png`;
        fixture.objects.set(path, BUDGET_IMAGE);
        addedObjects.push(path);
      }
      const textPath = `/${bucket}/${prefix}/${blobKey}`;
      fixture.objects.set(textPath, textBytes);
      addedObjects.push(textPath);
      await sql([
        `INSERT OR REPLACE INTO content_objects(object_key,blob_key,size,stored_size,encoding,crc32,sha256,updated_at,content_type,verified) ` +
          `VALUES (${quote(textKey)},${quote(blobKey)},${textBytes.length},${textBytes.length},'none',${crc32(textBytes)},${quote(textSha)},'2026-10-15T00:00:00+00:00','text/plain',1)`,
        "INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('local','convert.keep-txt','true','true') ON CONFLICT(scope,key) DO UPDATE SET value_json='true',value_yaml='true'",
      ]);
      fixture.simulateLatency(true);
      const startIndex = fixture.requests.length;
      const start = performance.now();
      const response = await admin(reader.base, `/api/read/v1/novels/${PLAIN.id}/browser-epub/plan`, {
        headers: { 'x-test-epub-reads': '1' },
        signal: AbortSignal.timeout(30_000),
      });
      const elapsedMs = Math.round(performance.now() - start);
      await expectStatus(response, 200, 'cached browser plan with many illustrations');
      const body = await response.json();
      const reads = JSON.parse(response.headers.get('x-test-epub-reads'));
      const imageReads = fixture.requests.slice(startIndex).filter(request =>
        request.method === 'GET' && request.logicalKey.endsWith('.png'));
      const illustrations = body.plan?.inputs?.filter(input => input.role === 'illustration') ?? [];
      console.log('    Browser cached illustration plan ' + JSON.stringify({ elapsedMs, imageReads: imageReads.length, reads }));
      assert.equal(body.supported, true, JSON.stringify(body));
      assert(body.plan.inputs.some(input => input.role === 'text'), 'this workload must use the cached converted-text lane');
      assert.equal(illustrations.length, 24);
      assert(illustrations.every(input => input.url.includes('X-Amz-Signature=')), 'every resolved illustration must be presigned');
      assert(illustrations.every(input => !input.url.includes('/illustrations/')), 'legacy-layout objects must sign their legacy URL');
      assert.equal(imageReads.length, 40,
        '16 legacy hash keys use pool+legacy probes and 8 ordinary keys use one GET, with no presign re-probe');
      assert(reads.transferBatches >= 1, 'illustration transfer references must use one batched lookup');
      assert(reads.singleTransfer < 20,
        `illustration lookups must not repeat per-key transfer queries (saw ${reads.singleTransfer})`);
      assert(elapsedMs < 4_000, `illustration plan exceeded the latency budget (${elapsedMs}ms)`);
    } finally {
      fixture.simulateLatency(false);
      await sql("DELETE FROM content_objects WHERE object_key=" + quote(textKey));
      const row = savedKeep?.[0]?.results?.[0];
      if (row) {
        await sql(`INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('local','convert.keep-txt',${quote(row.value_json)},${quote(row.value_yaml)}) ON CONFLICT(scope,key) DO UPDATE SET value_json=excluded.value_json,value_yaml=excluded.value_yaml`);
      } else {
        await sql("DELETE FROM app_state WHERE scope='local' AND key='convert.keep-txt'");
      }
      for (const path of addedObjects) fixture.objects.delete(path);
    }
  });

  await check('browser EPUB source lane renders uncached, custom-order and virtual books and matches Worker EPUBs', async () => {
    const artifactDir = join(root, 'public', 'assets', 'epub-wasm');
    const artifactManifest = JSON.parse(readFileSync(join(artifactDir, 'manifest.json'), 'utf8'));
    // Load the engine bytes from the installed artifact directory.
    const rawWasm = readFileSync(join(artifactDir, 'epub_wasm_bg.wasm'));
    const glue = await import(pathToFileURL(join(artifactDir, 'epub_wasm.js')).href + '?source-lanes=' + Date.now());
    await glue.default({ module_or_path: rawWasm });
    const info = JSON.parse(await glue.codec_info());
    assert.equal(info.build_id, artifactManifest.build_id);
    assert.equal(artifactManifest.schema_version, 3);

    function parseZip(bytes) {
      let eocd = -1;
      for (let i = bytes.length - 22; i >= 0; i -= 1) if (bytes.readUInt32LE(i) === 0x06054b50) { eocd = i; break; }
      assert(eocd >= 0, 'ZIP end of central directory missing');
      const count = bytes.readUInt16LE(eocd + 10);
      let cursor = bytes.readUInt32LE(eocd + 16);
      const entries = new Map();
      for (let n = 0; n < count; n += 1) {
        assert.equal(bytes.readUInt32LE(cursor), 0x02014b50);
        const method = bytes.readUInt16LE(cursor + 10);
        const compressedSize = bytes.readUInt32LE(cursor + 20);
        const nameLength = bytes.readUInt16LE(cursor + 28);
        const extraLength = bytes.readUInt16LE(cursor + 30);
        const commentLength = bytes.readUInt16LE(cursor + 32);
        const localOffset = bytes.readUInt32LE(cursor + 42);
        const name = bytes.subarray(cursor + 46, cursor + 46 + nameLength).toString('utf8');
        const localNameLength = bytes.readUInt16LE(localOffset + 26);
        const localExtraLength = bytes.readUInt16LE(localOffset + 28);
        const dataStart = localOffset + 30 + localNameLength + localExtraLength;
        const compressed = bytes.subarray(dataStart, dataStart + compressedSize);
        entries.set(name, method === 0 ? Buffer.from(compressed) : inflateRawSync(compressed));
        cursor += 46 + nameLength + extraLength + commentLength;
      }
      return entries;
    }
    const normalizeEntry = (name, bytes) => name.endsWith('.opf')
      ? Buffer.from(bytes.toString('utf8').replace(/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z/g, '<timestamp>'))
      : bytes;
    async function convertPlan(plan) {
      const inputBlobs = new Map();
      async function readInput(key, offset, length) {
        assert(length >= 0 && length <= 65536);
        const input = plan.inputs.find((entry) => entry.key === key);
        assert(input, 'unknown input: ' + key);
        if (!inputBlobs.has(key)) {
          const response = await fetch(input.url);
          assert.equal(response.status, 200, 'input fetch ' + key);
          inputBlobs.set(key, Buffer.from(await response.arrayBuffer()));
        }
        const raw = inputBlobs.get(key);
        return new Uint8Array(raw.subarray(offset, offset + length));
      }
      const staged = new Map();
      async function stagedRead(key, offset, length) {
        assert(length >= 0 && length <= 65536);
        const all = Buffer.concat(staged.get(key) ?? []);
        return new Uint8Array(all.subarray(offset, offset + length));
      }
      async function stagedWrite(key, chunk) {
        assert(chunk.length <= 65536);
        if (!staged.has(key)) staged.set(key, []);
        staged.get(key).push(Buffer.from(chunk));
      }
      async function stagedDelete(key) { staged.delete(key); }
      const outputChunks = [];
      async function writeOutput(chunk) {
        assert(chunk.length <= 65536);
        outputChunks.push(Buffer.from(chunk));
      }
      const summary = JSON.parse(await glue.convert_epub(
        JSON.stringify(plan), readInput, stagedRead, stagedWrite, stagedDelete, writeOutput, () => {},
      ));
      const epub = Buffer.concat(outputChunks);
      assert.equal(summary.bytes_written, epub.length);
      assert.equal(staged.size, 0, 'source conversion must clean staged slots');
      return { epub, entries: parseZip(epub) };
    }
    async function assertMatchesWorker(id, browser) {
      const response = await admin(reader.base, '/api/read/v1/novels/' + id + '/epub');
      await expectStatus(response, 200, 'Worker EPUB for comparison');
      const worker = parseZip(Buffer.from(await response.arrayBuffer()));
      assert.deepEqual(Array.from(browser.entries.keys()).sort(), Array.from(worker.keys()).sort(),
        'browser and Worker EPUB entry names must match for novel ' + id);
      for (const [name, bytes] of browser.entries) {
        assert.deepEqual(normalizeEntry(name, bytes), normalizeEntry(name, worker.get(name)),
          'EPUB entry differs for novel ' + id + ': ' + name);
      }
      assert(Array.from(browser.entries.keys()).some((name) => name.startsWith('item/image/')),
        'EPUB must embed the member/normal illustration');
      return browser.entries;
    }

    // Seed real member illustrations so virtual aliases and normal refs are exercised.
    const imageKeys = [NOVEL, MEMBER].map((novel) => novelPrefix(novel) + '/挿絵/illust.png');
    for (const key of imageKeys) fixture.objects.set('/' + bucket + '/' + prefix + '/' + key, BUDGET_IMAGE);
    try {
      // Raw source normal novel: keep-txt remains off/default, no novel.txt exists.
      await sql("DELETE FROM app_state WHERE scope='local' AND key='convert.keep-txt'");
      const normalResponse = await admin(reader.base, '/api/read/v1/novels/' + NOVEL.id + '/browser-epub/plan');
      await expectStatus(normalResponse, 200, 'normal source plan');
      const normalPlan = (await normalResponse.json()).plan;
      assert(normalPlan.source, 'normal uncached plan must render from raw sources');
      assert(!normalPlan.inputs.some((input) => input.role === 'text'));
      assert.equal(normalPlan.source.sections.length, NOVEL.sections.length);
      assert.equal(normalPlan.inputs.filter((input) => input.role === 'section').length, NOVEL.sections.length);
      assert(normalPlan.source.toc.subtitles.map((s) => s.subtitle).join('|') === '第一話|第二話');
      assert(normalPlan.inputs.some((input) => input.role === 'illustration'), 'normal raw reference image input missing');
      const normalBrowser = await convertPlan(normalPlan);
      assert(Array.from(normalBrowser.entries.values()).some((bytes) => bytes.includes(Buffer.from('読み取り配信用の第一話の本文'))));
      await assertMatchesWorker(NOVEL.id, normalBrowser);

      // Custom EPUB order through the real Web UI API (reversed episodes).
      const orderBeforeResponse = await admin(reader.base, '/api/novels/' + NOVEL.id + '/epub_order');
      await expectStatus(orderBeforeResponse, 200, 'GET epub_order before custom source plan');
      const orderBefore = await orderBeforeResponse.json();
      const orderPost = await admin(reader.base, '/api/novels/' + NOVEL.id + '/epub_order', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ revision: orderBefore.revision, order: [2, 1] }),
      });
      await expectStatus(orderPost, 200, 'POST reversed epub_order');
      assert.deepEqual((await orderPost.json()).episodes.map((episode) => episode.position), [2, 1]);
      const orderedResponse = await admin(reader.base, '/api/read/v1/novels/' + NOVEL.id + '/browser-epub/plan');
      await expectStatus(orderedResponse, 200, 'custom order source plan');
      const orderedBody = await orderedResponse.json();
      assert.equal(orderedBody.supported, true, JSON.stringify(orderedBody));
      const orderedPlan = orderedBody.plan;
      assert(orderedPlan.source, 'custom order must render from raw sources');
      assert.equal(orderedPlan.source.toc.subtitles.map((s) => s.subtitle).join('|'), '第二話|第一話');
      assert(orderedPlan.source.sections.every((section) => section.override_headings === true));
      const orderedBrowser = await convertPlan(orderedPlan);
      const orderedText = Array.from(orderedBrowser.entries.entries())
        .filter(([name]) => name.endsWith('.xhtml') || name.endsWith('.html'))
        .map(([, bytes]) => bytes.toString('utf8')).join('');
      assert(orderedText.indexOf('第二話') >= 0 && orderedText.indexOf('第二話') < orderedText.indexOf('第一話'),
        'custom order content/chapter headings must follow the saved order');
      await assertMatchesWorker(NOVEL.id, orderedBrowser);

      // Virtual novel (members 1 then 3), including aliased member illustrations.
      const virtualResponse = await admin(reader.base, '/api/read/v1/novels/' + VIRTUAL.id + '/browser-epub/plan');
      await expectStatus(virtualResponse, 200, 'virtual source plan');
      const virtualBody = await virtualResponse.json();
      assert.equal(virtualBody.supported, true, JSON.stringify(virtualBody));
      const virtualPlan = virtualBody.plan;
      assert(virtualPlan.source, 'virtual novel must render from raw sources');
      assert.equal(virtualPlan.source.sections.length, 3);
      assert.equal(virtualPlan.source.virtual_members.length, 2);
      assert.deepEqual(virtualPlan.source.sections.map((s) => s.virtual_transform.member_index), [0, 0, 1]);
      assert(virtualPlan.inputs.filter((input) => input.role === 'illustration').length >= 2,
        'virtual member illustrations must be presigned aliases');
      assert(virtualPlan.source.virtual_members.some((member) => member.dynamic_aliases),
        'member-order virtual plans use the metadata-only dynamic alias lane');
      const virtualBrowser = await convertPlan(virtualPlan);
      for (const marker of ['読み取り配信用の第一話の本文', '読み取り配信用の第二話の本文', '読み取り配信用のメンバー第三話の本文']) {
        assert(Array.from(virtualBrowser.entries.values()).some((bytes) => bytes.includes(Buffer.from(marker))),
          'virtual EPUB missing marker: ' + marker);
      }
      await assertMatchesWorker(VIRTUAL.id, virtualBrowser);

      // Schema-3 manifest cache: the first plan populated S3, a second plan
      // reads the cached manifest, and writer-side stores retain only the
      // newest K manifests for this virtual novel.
      const cacheRoot = `/${bucket}/${prefix}/virtual-cache/${VIRTUAL.id}/`;
      const manifestKeys = () => [...fixture.objects.keys()]
        .filter((key) => key.startsWith(cacheRoot) && key.endsWith('/manifest.json'));
      const populated = manifestKeys();
      assert(populated.length >= 1, 'virtual plan must populate the S3 manifest cache');
      const originalManifestKey = populated[0];
      const originalManifestLogical = originalManifestKey.slice(`/${bucket}/${prefix}/`.length);
      const cachedStart = fixture.requests.length;
      const cachedResponse = await admin(reader.base, `/api/read/v1/novels/${VIRTUAL.id}/browser-epub/plan`);
      await expectStatus(cachedResponse, 200, 'cached virtual plan');
      const cachedBody = await cachedResponse.json();
      assert.equal(cachedBody.supported, true, JSON.stringify(cachedBody));
      assert.equal(cachedBody.plan.source.sections.length, 3);
      assert(fixture.requests.slice(cachedStart).some((request) =>
        request.method === 'GET' && request.logicalKey === originalManifestLogical),
        'second virtual plan must read the cached manifest from S3');

      const originalManifest = JSON.parse(fixture.objects.get(originalManifestKey).toString('utf8'));
      let newestFingerprint = '';
      for (let index = 0; index < 8; index += 1) {
        newestFingerprint = createHash('sha256').update(`virtual-manifest-gc-${index}`).digest('hex');
        const manifest = { ...originalManifest, fingerprint: newestFingerprint, created_at_ms: 0 };
        const key = `virtual-cache/${VIRTUAL.id}/${newestFingerprint}/manifest.json`;
        const stored = await fetchOn(writer.base, '/api/control/virtual-manifest', {
          method: 'POST',
          headers: { 'content-type': 'application/json', Authorization: `Bearer ${adminToken}` },
          body: JSON.stringify({ key, manifest }),
        });
        await expectStatus(stored, 200, 'virtual manifest writer store');
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
      const retained = manifestKeys();
      assert.equal(retained.length, 8, 'latest-K GC must retain exactly 8 manifests');
      assert(!retained.includes(originalManifestKey), 'oldest manifest must be pruned');
      assert(retained.includes(`/${bucket}/${prefix}/virtual-cache/${VIRTUAL.id}/${newestFingerprint}/manifest.json`),
        'newest manifest must be retained');

      // Virtual novel with custom EPUB order (third member episode first).
      const virtualOrderBeforeResponse = await admin(reader.base, '/api/novels/' + VIRTUAL.id + '/epub_order');
      await expectStatus(virtualOrderBeforeResponse, 200, 'GET virtual epub_order');
      const virtualOrderBefore = await virtualOrderBeforeResponse.json();
      const virtualOrderPost = await admin(reader.base, '/api/novels/' + VIRTUAL.id + '/epub_order', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ revision: virtualOrderBefore.revision, order: [3, 1, 2] }),
      });
      await expectStatus(virtualOrderPost, 200, 'POST virtual custom epub_order');
      assert.equal((await virtualOrderPost.json()).custom, true);
      const virtualOrderedPlanResponse = await admin(reader.base, '/api/read/v1/novels/' + VIRTUAL.id + '/browser-epub/plan');
      await expectStatus(virtualOrderedPlanResponse, 200, 'virtual custom-order plan');
      const virtualOrderedBody = await virtualOrderedPlanResponse.json();
      assert.equal(virtualOrderedBody.supported, true, JSON.stringify(virtualOrderedBody));
      const virtualOrderedPlan = virtualOrderedBody.plan;
      assert(virtualOrderedPlan.source, 'virtual custom order must render from raw sources');
      assert.equal(virtualOrderedPlan.source.toc.subtitles.map((s) => s.subtitle).join('|'), '第三話|第一話|第二話');
      const virtualOrderedBrowser = await convertPlan(virtualOrderedPlan);
      const virtualOrderedText = Array.from(virtualOrderedBrowser.entries.entries())
        .filter(([name]) => name.endsWith('.xhtml') || name.endsWith('.html'))
        .map(([, bytes]) => bytes.toString('utf8')).join('');
      assert(virtualOrderedText.indexOf('読み取り配信用のメンバー第三話の本文') < virtualOrderedText.indexOf('読み取り配信用の第一話の本文'),
        'virtual custom order must put the third member episode first');
      await assertMatchesWorker(VIRTUAL.id, virtualOrderedBrowser);
      const virtualOrderAfter = await (await admin(reader.base, '/api/novels/' + VIRTUAL.id + '/epub_order')).json();
      const virtualReset = await admin(reader.base, '/api/novels/' + VIRTUAL.id + '/epub_order', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ revision: virtualOrderAfter.revision, reset: true }),
      });
      await expectStatus(virtualReset, 200, 'reset virtual epub_order');
    } finally {
      const currentOrderResponse = await admin(reader.base, '/api/novels/' + NOVEL.id + '/epub_order');
      if (currentOrderResponse.ok) {
        const currentOrder = await currentOrderResponse.json();
        if (currentOrder.custom) {
          const resetOrder = await admin(reader.base, '/api/novels/' + NOVEL.id + '/epub_order', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ revision: currentOrder.revision, reset: true }),
          });
          await resetOrder.text();
        }
      }
      for (const key of imageKeys) fixture.objects.delete('/' + bucket + '/' + prefix + '/' + key);
    }
  });

  const failed = steps.filter((step) => !step.ok);
  exitCode = failed.length === 0 ? 0 : 1;
  console.log(
    `${failed.length === 0 ? 'PASS' : 'FAIL'} read worker smoke: ` +
      `${steps.length - failed.length}/${steps.length} checks, ` +
      `${fixture.requests.length} S3 requests, ${fixture.reports.length} D1 write attempts`,
  );
  for (const step of failed) console.error(`failed check: ${step.name}`);
} catch (error) {
  console.error(error?.stack ?? error);
  exitCode = 1;
} finally {
    if (reader) await reader.stop();
    if (fixture) await fixture.close();
  if (workspace && !keep) workspace.cleanup();
  else if (workspace) console.log(`kept ${workspace.work}`);
}

process.exit(exitCode);
