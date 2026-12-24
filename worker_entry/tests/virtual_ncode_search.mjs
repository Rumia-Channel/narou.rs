// Real workerd/D1 regression: Any search and the typed ncode filter also find
// virtual novels whose members carry that ncode (and the UI payload exposes
// the member ncodes).
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { dirname, join } from 'node:path';

const base = process.env.BASE_URL || 'http://127.0.0.1:8787';
assert(/^http:\/\/(127\.0\.0\.1|localhost):/.test(base), 'Local Worker required');
const config = process.env.NAROU_TEST_CONFIG;
const persist = process.env.NAROU_TEST_PERSIST;
assert(config && persist, 'An isolated D1 fixture is required');
const admin = process.env.NAROU_ADMIN_TOKEN || 'local-contract-token';

function sql(command) {
  const dir = mkdtempSync(join(dirname(config), 'virtual-ncode-search-'));
  try {
    const file = join(dir, 'fixture.sql');
    writeFileSync(file, command);
    const result = spawnSync(process.platform === 'win32' ? 'npx.cmd' : 'npx', [
      '--yes', `wrangler@${process.env.NAROU_WRANGLER_VERSION || '4.151.3'}`, 'd1', 'execute', 'DB', '--local',
      '-c', config, '--persist-to', persist, '--file', file, '--json',
    ], { shell: process.platform === 'win32', encoding: 'utf8' });
    assert.equal(result.status, 0, result.stdout + result.stderr);
    return JSON.parse(result.stdout).flatMap(result => result.results || []);
  } finally { rmSync(dir, { recursive: true, force: true }); }
}
async function api(path, init = {}) {
  const response = await fetch(base + path, {
    ...init,
    headers: { Authorization: `Bearer ${admin}`, ...(init.body ? { 'content-type': 'application/json' } : {}), ...(init.headers || {}) },
  });
  const text = await response.text();
  let data;
  try { data = JSON.parse(text); } catch { data = text; }
  return { status: response.status, data };
}
const members = [993100001, 993100002];
let parentId = null;
let token = null;
try {
  sql(`INSERT INTO novels(id,title,title_fold,author,author_fold,file_title,toc_url,toc_url_fold,sitename,sitename_fold,ncode,ncode_fold,last_update,attribute_tag,general_all_no,tags_json) VALUES
    (${members[0]},'Member Ncode One','member ncode one','fixture','fixture','member-ncode-one','https://example.test/ncode-search-one','https://example.test/ncode-search-one','fixture','fixture','N9669BK','n9669bk','2026-11-06T00:00:00Z','小説',1,json_array('membership-ncode-one')),
    (${members[1]},'Member Ncode Two','member ncode two','fixture','fixture','member-ncode-two','https://example.test/ncode-search-two','https://example.test/ncode-search-two','fixture','fixture','N1980EN','n1980en','2026-11-06T00:00:00Z','小説',1,json_array('membership-ncode-two'));`);
  const created = await api('/api/virtual_novels', {
    method: 'POST',
    body: JSON.stringify({ title: 'Ncode search fixture', author: 'Unrelated author', sitename: 'fixture', tags: [], members }),
  });
  assert.equal(created.status, 200, JSON.stringify(created));
  parentId = created.data.id;
  assert.equal(typeof parentId, 'number');

  const all = await api('/api/list?all=true');
  assert.equal(all.status, 200, JSON.stringify(all).slice(0, 300));
  assert(!all.data.data.some(row => members.includes(row.id)), 'virtual members stay hidden from the list');
  const parentRow = all.data.data.find(row => row.id === parentId);
  assert(parentRow, 'virtual parent must be listed');
  assert.deepEqual(parentRow.virtual_member_ncodes, ['n9669bk', 'n1980en'],
    'list response exposes folded member ncodes for client-side search');

  async function search(query, { legacy = false } = {}) {
    const path = legacy
      ? `/api/novels?q=${encodeURIComponent(query)}&limit=100`
      : `/api/list?length=100&search%5Bvalue%5D=${encodeURIComponent(query)}`;
    const result = await api(path);
    assert.equal(result.status, 200, `${path}: ${JSON.stringify(result).slice(0, 300)}`);
    const rows = result.data.data;
    assert(Array.isArray(rows), path);
    return rows;
  }
  for (const query of ['n9669bk', 'N9669BK', '9669', 'n1980en', 'missing|n9669bk', 'n9669bk n1980en']) {
    const rows = await search(query);
    assert(rows.some(row => row.id === parentId), `/api/list search ${query} must include the virtual parent`);
    assert(!rows.some(row => members.includes(row.id)), `/api/list search ${query} keeps members hidden`);
  }
  for (const query of ['n000000', '-n9669bk', 'title:n9669bk', 'author:n9669bk', 'tag:n9669bk']) {
    const rows = await search(query);
    assert(!rows.some(row => row.id === parentId), `/api/list search ${query} must not include the parent`);
  }
  const legacyRows = await search('n9669bk', { legacy: true });
  assert(legacyRows.some(row => row.id === parentId), 'legacy /api/novels search must include the virtual parent');
  assert.deepEqual(legacyRows.find(row => row.id === parentId).virtual_member_ncodes, ['n9669bk', 'n1980en']);

  const tokenResponse = await api('/api/external_api/token', { method: 'POST', body: JSON.stringify({ name: 'virtual-ncode-search' }) });
  assert.equal(tokenResponse.status, 200, JSON.stringify(tokenResponse));
  token = tokenResponse.data.token;
  assert.equal(typeof token.token, 'string');
  const externalHeaders = { Authorization: `Bearer ${token.token}` };
  if (process.env.CF_ACCESS_CLIENT_ID && process.env.CF_ACCESS_CLIENT_SECRET) {
    externalHeaders['CF-Access-Client-Id'] = process.env.CF_ACCESS_CLIENT_ID;
    externalHeaders['CF-Access-Client-Secret'] = process.env.CF_ACCESS_CLIENT_SECRET;
  }
  async function externalList(params) {
    const result = await fetch(`${base}/api/v1/novels?${params}`, {
      headers: { ...externalHeaders, Authorization: `Bearer ${token.token}` },
    });
    assert.equal(result.status, 200, `external list ${params}: ${result.status}`);
    const payload = await result.json();
    assert(Array.isArray(payload.data), params);
    return payload;
  }
  async function externalSearch(query) {
    return (await externalList(`limit=100&q=${encodeURIComponent(query)}`)).data;
  }
  assert((await externalSearch('n9669bk')).some(row => row.id === parentId),
    'external API q search must include the virtual parent through member ncodes');
  assert((await externalSearch('n1980en')).some(row => row.id === parentId));
  assert(!(await externalSearch('-n9669bk')).some(row => row.id === parentId));
  for (const ncode of ['N9669BK', 'n9669bk', 'n1980en']) {
    const grouped = await externalList(`limit=100&ncode=${encodeURIComponent(ncode)}`);
    assert.equal(grouped.records_filtered, 1, `external ncode ${ncode}: ${JSON.stringify(grouped).slice(0, 500)}`);
    assert.equal(grouped.data.length, 1);
    assert.equal(grouped.data[0].id, parentId);
    assert.equal(grouped.data[0].title, 'Ncode search fixture');
    assert.equal(grouped.data[0].ncode, `vs_${parentId}`);
    assert.equal(grouped.data[0].virtual_novel.members.length, 2);
  }
  const ownNcode = await externalList(`limit=100&ncode=vs_${parentId}`);
  assert.equal(ownNcode.records_filtered, 1);
  assert.equal(ownNcode.data[0].id, parentId);
  const missingNcode = await externalList('limit=100&ncode=n000000');
  assert.equal(missingNcode.records_filtered, 0);
  assert.equal(missingNcode.data.length, 0);
  const expandedNcode = await externalList('limit=100&virtual=expand&ncode=N9669BK');
  assert.equal(expandedNcode.records_filtered, 1);
  assert.equal(expandedNcode.data[0].id, members[0]);
  assert.equal(expandedNcode.data[0].ncode, 'N9669BK');
  const excludedNcode = await externalList('limit=100&virtual=exclude&ncode=N9669BK');
  assert.equal(excludedNcode.records_filtered, 0);
  assert.equal(excludedNcode.data.length, 0);
  console.log('Virtual ncode search workerd contracts passed');
} finally {
  if (token?.id) await api(`/api/external_api/token/${encodeURIComponent(token.id)}`, { method: 'DELETE' });
  if (parentId !== null) await api(`/api/virtual_novels/${parentId}`, { method: 'DELETE' });
  sql(`DELETE FROM novel_tags WHERE novel_id IN (${members.join(',')},${parentId ?? -1}); DELETE FROM novels WHERE id IN (${members.join(',')},${parentId ?? -1});`);
}
