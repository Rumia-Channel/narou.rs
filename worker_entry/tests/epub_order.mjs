// EPUB 話順 API (`/api/novels/{id}/epub_order`) の end-to-end 検査。
//
//   run.mjs から wrangler dev の writer に対して実行される。
//   fixture (小説レコード + 本文オブジェクト + バーチャル所属) はこの
//   ファイル内で完結する: 外部サイト・実 S3 は使わず、legacy D1 backend の
//   `objects` テーブルに直接投入する (run.mjs が content_backend='d1' を
//   事前に書き込むが、既存値は退避して最後に戻す)。
//
// 検査内容:
//   - GET が現在の表示順 (原著位置 position / member_* / index / subtitle)
//     と revision を返す
//   - POST {revision, order:[…]} が完全な並べ替えを受理して更新後のビューを
//     返し、GET / EPUB 本文の並びがそれに従う (read-after-write)
//   - 並べ替え後に新しい話が増えたら末尾に自動追加される
//   - 順列でない order・stale revision・壊れた JSON・未知 id・未知 method の
//     検証応答 (400 / 409 / 404 / 405)
//   - POST {revision, reset:true} で原著順へ戻る
//   - バーチャル小説でメンバー横断のインターリーブ並べ替えが EPUB 本文にまで
//     効く
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { epubText } from './read_worker_fixture.mjs';

const base = process.env.BASE_URL || 'http://127.0.0.1:8787';
assert(/^http:\/\/(127\.0\.0\.1|localhost):/.test(base), 'Local Worker required');
const config = process.env.NAROU_TEST_CONFIG;
const persist = process.env.NAROU_TEST_PERSIST;
assert(config && persist, 'An isolated D1 fixture is required');
const authorization = `Bearer ${process.env.NAROU_ADMIN_TOKEN || 'local-contract-token'}`;

function sql(command) {
  const dir = mkdtempSync(join(dirname(config), 'epub-order-'));
  try {
    const file = join(dir, 'fixture.sql');
    writeFileSync(file, command);
    const result = spawnSync(process.platform === 'win32' ? 'npx.cmd' : 'npx', [
      '--yes', `wrangler@${process.env.NAROU_WRANGLER_VERSION || '4.151.3'}`,
      'd1', 'execute', 'DB', '--local', '-c', config, '--persist-to', persist, '--file', file, '--json',
    ], { shell: process.platform === 'win32', encoding: 'utf8' });
    assert.equal(result.status, 0, result.stdout + result.stderr);
    return JSON.parse(result.stdout).flatMap((result) => result.results || []);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
const quote = (value) => `'${String(value).replaceAll("'", "''")}'`;
function crc32(bytes) {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit += 1) crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
  }
  return (crc ^ 0xffffffff) >>> 0;
}
function objectInsert(key, value) {
  const bytes = Buffer.from(typeof value === 'string' ? value : JSON.stringify(value));
  return `INSERT OR REPLACE INTO objects(object_key,size,updated_at,encoding,crc32,data) VALUES (` +
    `${quote(key)},${bytes.length},'2026-10-15T00:00:00+00:00','none',${crc32(bytes)},X'${bytes.toString('hex')}');`;
}

async function api(path, body, method) {
  const response = await fetch(base + path, {
    method: method || (body === undefined ? 'GET' : 'POST'),
    headers: { 'content-type': 'application/json', Authorization: authorization },
    ...(body === undefined ? {} : { body: typeof body === 'string' ? body : JSON.stringify(body) }),
  });
  const text = await response.text();
  let data;
  try {
    data = JSON.parse(text);
  } catch {
    data = text;
  }
  return { status: response.status, data, response };
}

const order = async (id) => {
  const { status, data } = await api(`/api/novels/${id}/epub_order`);
  assert.equal(status, 200, `GET epub_order ${id}: ${JSON.stringify(data).slice(0, 300)}`);
  return data;
};
const postOrder = (id, body) => api(`/api/novels/${id}/epub_order`, body);

/** 各話の marker が EPUB 本文にこの順で現れることを確かめる。 */
async function assertEpubMarkerOrder(path, markers) {
  const response = await fetch(base + path, { headers: { Authorization: authorization } });
  if (!response.ok) assert.fail(`${path}: ${response.status} ${(await response.text()).slice(0, 300)}`);
  assert.equal(response.headers.get('content-type'), 'application/epub+zip');
  const text = epubText(Buffer.from(await response.arrayBuffer()));
  let cursor = -1;
  for (const marker of markers) {
    const at = text.indexOf(marker);
    assert(at > cursor, `EPUB body must contain ${marker} in display order (at ${at}, after ${cursor})`);
    cursor = at;
  }
}

// --- fixture ---------------------------------------------------------------

const SITENAME = 'Epub Order';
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
  subtitles: novel.sections.map((section) => subtitleOf(novel, section)),
  novel_type: 1,
});
const sectionOf = (novel, section) => ({
  ...subtitleOf(novel, section),
  element: { data_type: 'html', introduction: '', body: `<p>${section.marker}</p>`, postscript: '' },
});
function novelObjects(novel) {
  const prefix = novelPrefix(novel);
  const objects = new Map();
  objects.set(`${prefix}/toc.yaml`, tocOf(novel));
  objects.set(`${prefix}/setting.ini`, '');
  objects.set(`${prefix}/replace.txt`, '');
  objects.set(`${prefix}/converter.yaml`, {});
  objects.set(`${prefix}/.illustration_cache.yaml`, {});
  for (const section of novel.sections) {
    objects.set(`${prefix}/本文/${section.index} ${section.subtitle}.yaml`, sectionOf(novel, section));
  }
  return objects;
}
function novelInsert(novel) {
  return (
    'INSERT INTO novels(id,author,author_fold,title,title_fold,file_title,toc_url,toc_url_fold,' +
    'sitename,sitename_fold,last_update,ncode,ncode_fold,general_all_no,length,use_subdirectory) ' +
    `VALUES (${novel.id},${quote(novel.author)},${quote(novel.author.toLowerCase())},` +
    `${quote(novel.title)},${quote(novel.title.toLowerCase())},${quote(novel.fileTitle)},` +
    `${quote(novel.tocUrl)},${quote(novel.tocUrl)},${quote(novel.sitename)},` +
    `${quote(novel.sitename.toLowerCase())},'2026-10-15T00:00:00Z',${quote(novel.ncode)},` +
    `${quote(novel.ncode)},${novel.sections.length},1200,0);`
  );
}

const SERIES = {
  id: 990400001,
  sitename: SITENAME,
  fileTitle: 'OrderSeries',
  title: '話順シリーズ',
  author: 'Order Author',
  ncode: 'n9904oa',
  tocUrl: 'https://example.test/n9904oa/',
  sections: [
    { index: '1', subtitle: '第一話', marker: '本文本春' },
    { index: '2', subtitle: '第二話', marker: '本文本夏' },
    { index: '3', subtitle: '第三話', marker: '本文本秋' },
  ],
};
const MEMBER_ONE = {
  id: 990400002,
  sitename: SITENAME,
  fileTitle: 'OrderMemberOne',
  title: '話順メンバー一',
  author: 'Order Author',
  ncode: 'n9904ob',
  tocUrl: 'https://example.test/n9904ob/',
  sections: [
    { index: '1', subtitle: '甲第一話', marker: '本文甲春' },
    { index: '2', subtitle: '甲第二話', marker: '本文甲夏' },
  ],
};
const MEMBER_TWO = {
  id: 990400003,
  sitename: SITENAME,
  fileTitle: 'OrderMemberTwo',
  title: '話順メンバー二',
  author: 'Order Author',
  ncode: 'n9904oc',
  tocUrl: 'https://example.test/n9904oc/',
  sections: [
    { index: '1', subtitle: '乙第一話', marker: '本文乙春' },
    { index: '2', subtitle: '乙第二話', marker: '本文乙夏' },
  ],
};
const VIRTUAL = {
  id: 990400004,
  sitename: SITENAME,
  fileTitle: 'OrderVirtual',
  title: '話順バーチャル',
  author: 'Order Author',
  ncode: 'vs_990400004',
  tocUrl: `https://narou.rs/virtual/vs_990400004`,
  sections: [],
  members: [MEMBER_ONE.id, MEMBER_TWO.id],
};
const NOVELS = [SERIES, MEMBER_ONE, MEMBER_TWO, VIRTUAL];
const ORDERED_MARKERS = (novel) => novel.sections.map((section) => section.marker);

// 退避しておく値 (存在しないこともある)
const priorBackendRow = sql("SELECT value_json FROM app_state WHERE scope='inv' AND key='content_backend'")[0];
const priorBackend = priorBackendRow?.value_json;

try {
  // --- 1. fixture 投入 (legacy D1 本文 + バーチャル所属) --------------------
  {
    const statements = [
      `INSERT OR REPLACE INTO app_state(scope,key,value_json,value_yaml) VALUES ('inv','content_backend','"d1"','d1');`,
      `INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('inv','virtual_novel_members','{}','{}') ON CONFLICT(scope,key) DO NOTHING;`,
      `UPDATE app_state SET value_json=json_set(value_json,'$."${VIRTUAL.id}"',json(${quote(JSON.stringify(VIRTUAL.members))})),` +
        ` value_yaml=json_set(value_json,'$."${VIRTUAL.id}"',json(${quote(JSON.stringify(VIRTUAL.members))}))` +
        ` WHERE scope='inv' AND key='virtual_novel_members';`,
      ...NOVELS.map(novelInsert),
    ];
    for (const novel of NOVELS) {
      for (const [key, value] of novelObjects(novel)) statements.push(objectInsert(key, value));
    }
    sql(statements.join('\n'));
  }

  // --- 2. 通常作品: ビュー → 並べ替え → EPUB → 検証 → 自動追加 → リセット --
  {
    const view = await order(SERIES.id);
    assert.equal(view.id, SERIES.id);
    assert.equal(view.title, SERIES.title);
    assert.equal(view.custom, false, 'a fresh novel must report the source order');
    assert.equal(typeof view.revision, 'string');
    assert.deepEqual(
      view.episodes.map((episode) => episode.position),
      [1, 2, 3],
      'source positions must be 1-based in TOC order',
    );
    assert.deepEqual(
      view.episodes.map((episode) => episode.subtitle),
      ['第一話', '第二話', '第三話'],
    );
    assert.deepEqual(
      view.episodes.map((episode) => episode.index),
      ['1', '2', '3'],
    );
    assert(
      view.episodes.every((episode) => episode.member_id === SERIES.id),
      'a regular novel reports itself as the member of every episode',
    );
    // member_title はバーチャルのメンバー題名だけが入る (通常作品では空)。
    assert(view.episodes.every((episode) => episode.member_title === ''));

    const stale = view.revision;
    const reordered = await postOrder(SERIES.id, { revision: stale, order: [3, 1, 2] });
    assert.equal(reordered.status, 200, `reorder: ${JSON.stringify(reordered.data).slice(0, 300)}`);
    assert.equal(reordered.data.custom, true);
    assert.deepEqual(reordered.data.episodes.map((episode) => episode.position), [3, 1, 2]);
    assert.notEqual(reordered.data.revision, stale, 'a successful write must advance the revision');

    // read-after-write: 直後の GET は同じ並びを返す。
    const after = await order(SERIES.id);
    assert.deepEqual(after.episodes.map((episode) => episode.position), [3, 1, 2]);
    assert.equal(after.revision, reordered.data.revision);

    // EPUB 本文も同じ表示順で来る。
    await assertEpubMarkerOrder(
      `/api/novels/${SERIES.id}/download.epub`,
      ['本文本秋', '本文本春', '本文本夏'],
    );

    // stale revision は 409 conflict。
    const conflict = await postOrder(SERIES.id, { revision: stale, order: [1, 2, 3] });
    assert.equal(conflict.status, 409, `stale revision must conflict: ${JSON.stringify(conflict.data)}`);
    assert.equal(conflict.data?.error?.code, 'conflict');

    // 順列でない order は 400 bad_request。
    const current = (await order(SERIES.id)).revision;
    for (const orderValue of [[1, 2], [3, 1, 1], [0, 1, 2], [1, 2, 4], [1, 2, 3, 4], []]) {
      const bad = await postOrder(SERIES.id, { revision: current, order: orderValue });
      assert.equal(bad.status, 400, `order ${JSON.stringify(orderValue)} must be rejected: ${JSON.stringify(bad.data)}`);
      assert.equal(bad.data?.error?.code, 'bad_request');
    }
    // revision なし / 壊れた JSON も 400。
    for (const [label, attempt] of [
      ['missing revision', () => postOrder(SERIES.id, { order: [1, 2, 3] })],
      ['empty body', () => api(`/api/novels/${SERIES.id}/epub_order`, 'not json')],
    ]) {
      const bad = await attempt();
      assert.equal(bad.status, 400, `${label}: ${JSON.stringify(bad.data)}`);
      assert.equal(bad.data?.error?.code, 'bad_request');
    }

    // 新しい話が増えると並べ替え後の末尾へ自動追加される。
    const extra = { index: '4', subtitle: '第四話', marker: '本文本冬' };
    SERIES.sections.push(extra);
    sql([
      objectInsert(`${novelPrefix(SERIES)}/本文/${extra.index} ${extra.subtitle}.yaml`, sectionOf(SERIES, extra)),
      objectInsert(`${novelPrefix(SERIES)}/toc.yaml`, tocOf(SERIES)),
      `UPDATE novels SET general_all_no=${SERIES.sections.length} WHERE id=${SERIES.id};`,
    ].join('\n'));
    const appended = await order(SERIES.id);
    assert.equal(appended.custom, true, 'the saved order must survive a new episode');
    assert.deepEqual(appended.episodes.map((episode) => episode.position), [3, 1, 2, 4],
      'a new source episode must be appended after the custom order');
    assert.equal(appended.episodes.at(-1).subtitle, '第四話');

    // リセットで原著順 (新しい話込み) に戻る。
    const reset = await postOrder(SERIES.id, { revision: appended.revision, reset: true });
    assert.equal(reset.status, 200, `reset: ${JSON.stringify(reset.data).slice(0, 300)}`);
    assert.equal(reset.data.custom, false);
    assert.deepEqual(reset.data.episodes.map((episode) => episode.position), [1, 2, 3, 4]);
    await assertEpubMarkerOrder(`/api/novels/${SERIES.id}/download.epub`, ORDERED_MARKERS(SERIES));
  }

  // --- 3. バーチャル小説: メンバー横断のインターリーブ -----------------------
  {
    const view = await order(VIRTUAL.id);
    assert.equal(view.custom, false);
    assert.deepEqual(
      view.episodes.map((episode) => episode.member_id),
      [MEMBER_ONE.id, MEMBER_ONE.id, MEMBER_TWO.id, MEMBER_TWO.id],
      'episodes must list member sections in member order',
    );
    assert.deepEqual(
      view.episodes.map((episode) => episode.position),
      [1, 2, 3, 4],
    );
    assert.equal(view.episodes[0].member_title, MEMBER_ONE.title);
    assert.equal(view.episodes[2].member_title, MEMBER_TWO.title);

    // メンバーを越えて完全に混ぜる: [B1,B2,C1,C2] → [C1,B1,C2,B2]。
    const interleaved = await postOrder(VIRTUAL.id, { revision: view.revision, order: [3, 1, 4, 2] });
    assert.equal(interleaved.status, 200, `interleave: ${JSON.stringify(interleaved.data).slice(0, 300)}`);
    assert.equal(interleaved.data.custom, true);
    const dates = sql(`SELECT id,last_update,general_lastup FROM novels WHERE id IN (${VIRTUAL.id},${MEMBER_ONE.id},${MEMBER_TWO.id})`);
    const parent = dates.find(row => row.id === VIRTUAL.id);
    assert.equal(parent.general_lastup, null);
    assert(Date.parse(parent.last_update) > Date.parse('2026-10-15T00:00:00Z'));
    for (const member of dates.filter(row => row.id !== VIRTUAL.id)) {
      assert.equal(member.general_lastup, null);
      assert.equal(member.last_update, '2026-10-15T00:00:00Z');
    }
    assert.deepEqual(interleaved.data.episodes.map((episode) => episode.position), [3, 1, 4, 2]);
    assert.deepEqual(
      interleaved.data.episodes.map((episode) => episode.member_id),
      [MEMBER_TWO.id, MEMBER_ONE.id, MEMBER_TWO.id, MEMBER_ONE.id],
      'episodes must interleave freely across members',
    );
    await assertEpubMarkerOrder(`/api/virtual_novels/${VIRTUAL.id}/download.epub`, [
      '本文乙春',
      '本文甲春',
      '本文乙夏',
      '本文甲夏',
    ]);

    // stale revision / 非順列はバーチャルでも同じ検証。
    const conflict = await postOrder(VIRTUAL.id, { revision: view.revision, order: [1, 2, 3, 4] });
    assert.equal(conflict.status, 409);
    const bad = await postOrder(VIRTUAL.id, {
      revision: interleaved.data.revision,
      order: [1, 2, 3],
    });
    assert.equal(bad.status, 400);

    const reset = await postOrder(VIRTUAL.id, { revision: interleaved.data.revision, reset: true });
    assert.equal(reset.status, 200);
    assert.equal(reset.data.custom, false);
    assert.deepEqual(reset.data.episodes.map((episode) => episode.position), [1, 2, 3, 4]);
    await assertEpubMarkerOrder(`/api/virtual_novels/${VIRTUAL.id}/download.epub`, [
      '本文甲春',
      '本文甲夏',
      '本文乙春',
      '本文乙夏',
    ]);
  }

  // --- 4. 経路の縁 ---------------------------------------------------------
  {
    const missing = await api('/api/novels/999999998/epub_order');
    assert.equal(missing.status, 404, `unknown id must be 404: ${JSON.stringify(missing.data)}`);
    const invalidId = await api('/api/novels/not-a-number/epub_order');
    assert.equal(invalidId.status, 400, `non-numeric id must be 400: ${JSON.stringify(invalidId.data)}`);
    const put = await api(`/api/novels/${SERIES.id}/epub_order`, {}, 'PUT');
    assert.equal(put.status, 405, `PUT must be 405: ${JSON.stringify(put.data)}`);
    const unauthenticated = await fetch(`${base}/api/novels/${SERIES.id}/epub_order`);
    assert.equal(unauthenticated.status, 401, 'the route must require authentication');
    const unauthenticatedPost = await fetch(`${base}/api/novels/${SERIES.id}/epub_order`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ revision: 'x', reset: true }),
    });
    assert.equal(unauthenticatedPost.status, 401, 'mutations must require authentication');
  }
} finally {
  // 投入した fixture と並び状態を消す (並び状態は作品のガード付き
  // オブジェクト領域 = 同じ prefix 配下)。ゲート/リース行も prefix で掃く。
  sql([
    `DELETE FROM novel_gate_bindings WHERE novel_id IN (${NOVELS.map((novel) => novel.id).join(',')});`,
    `DELETE FROM novel_access_gates WHERE prefix LIKE ${quote(`novels/${SITENAME}/%`)};`,
    `DELETE FROM novel_reader_leases WHERE prefix LIKE ${quote(`novels/${SITENAME}/%`)};`,
    `DELETE FROM transfer_object_refs WHERE object_key LIKE ${quote(`novels/${SITENAME}/%`)};`,
    `DELETE FROM novels WHERE id IN (${NOVELS.map((novel) => novel.id).join(',')});`,
    `DELETE FROM objects WHERE object_key LIKE ${quote(`novels/${SITENAME}/%`)};`,
    `DELETE FROM content_objects WHERE object_key LIKE ${quote(`novels/${SITENAME}/%`)};`,
    `UPDATE app_state SET value_json=json_remove(value_json,'$."${VIRTUAL.id}"'),` +
      ` value_yaml=json_remove(value_json,'$."${VIRTUAL.id}"')` +
      ` WHERE scope='inv' AND key='virtual_novel_members';`,
    `DELETE FROM app_state WHERE ${NOVELS.flatMap((novel) => [String(novel.id), novel.fileTitle])
      .map((token) => `key LIKE '%${token}%'`).join(' OR ')};`,
  ].join('\n'));
  if (priorBackend === undefined) {
    sql("DELETE FROM app_state WHERE scope='inv' AND key='content_backend';");
  } else {
    sql(`UPDATE app_state SET value_json=${quote(priorBackend)},value_yaml=${quote(JSON.parse(priorBackend))} WHERE scope='inv' AND key='content_backend';`);
  }
  console.log('epub_order: fixture cleaned up');
}
console.log('epub_order: all checks passed');
