import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const source = fs.readFileSync(
  process.env.NAROU_RENDER_SOURCE || new URL('../src/web/assets/js/ui/render.js', import.meta.url),
  'utf8',
);
function functionSource(name) {
  const match = source.match(new RegExp(`function ${name}\\([^]*?\\n\\}`));
  assert.ok(match, `missing ${name} helper`);
  return match[0];
}
// Model browser text-node serialization, deliberately preserving quotation
// marks. Quotes are legal text and textContent/innerHTML does not escape them.
const document = {
  createElement() {
    return {
      textContent: '',
      get innerHTML() {
        return String(this.textContent).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
      },
    };
  },
};
const context = vm.createContext({ document, materialIcon: () => '' });
vm.runInContext(functionSource('esc') + '\n' + functionSource('escAttr'), context);
// The fallback makes this regression demonstrably fail against the old source.
if (source.includes('function renderNovelSourceLink(')) {
  vm.runInContext(functionSource('renderNovelSourceLink'), context);
} else {
  const fragment = source.match(/  const tocUrl = novel\.display_url[^]*?\n    : '';/);
  assert.ok(fragment, 'missing source-link renderer');
  vm.runInContext(`function renderNovelSourceLink(novel) {\n${fragment[0]}\nreturn tocLink;\n}`, context);
}
const render = novel => context.renderNovelSourceLink(novel);
const attrEscape = value => String(value).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

for (const field of ['display_url', 'toc_url']) {
  test(`${field}: quotes remain inside href/title attributes`, () => {
    const url = 'https://ncode.syosetu.com/n1234ab/" onmouseover="this.dataset.probe=1';
    const html = render({ [field]: url });
    assert.ok(html.includes(`href="${attrEscape(url)}"`), html);
    assert.ok(html.includes(`title="${attrEscape(url)}"`), html);
    assert.ok(!html.includes('" onmouseover="'), 'must not create a separate event-handler attribute');
  });
}
test('preserves normal source URLs, Unicode, query strings and fragments', () => {
  const url = 'https://example.com/作品?a=1&b=2#話';
  const html = render({ display_url: url, toc_url: 'https://example.com/api' });
  assert.ok(html.includes(`href="${attrEscape(url)}"`));
  assert.ok(html.includes(`title="${attrEscape(url)}"`));
  assert.ok(!html.includes('example.com/api'));
});
test('falls back to TOC URL and omits an absent source link', () => {
  assert.ok(render({ display_url: '', toc_url: 'https://example.com/toc' }).includes('href="https://example.com/toc"'));
  assert.equal(render({}), '');
});

for (const name of [
  'parseFilterToken', 'stripFilterQuotes', 'splitOrValues', 'getStatusText',
  'matchFilterToken', 'splitFilterTerms', 'splitFilterGroups', 'getFilteredNovels',
  'pruneSelectedIdsToCurrentList',
]) {
  vm.runInContext(functionSource(name), context);
}

test('pasted Pixiv display URL filters the same novel as its source link', () => {
  const displayUrl = 'https://www.pixiv.net/novel/show.php?id=42';
  const novel = { id: 9, display_url: displayUrl, toc_url: 'https://www.pixiv.net/ajax/novel/42' };
  context.State = { novels: [novel], viewFrozen: true, viewNonfrozen: true, filterText: displayUrl };
  assert.deepEqual(Array.from(context.getFilteredNovels(), item => item.id), [9]);
  context.State.filterText = 'url:' + displayUrl;
  assert.deepEqual(Array.from(context.getFilteredNovels(), item => item.id), [9]);
  context.State.novels = [{ id: 10, toc_url: displayUrl }];
  assert.deepEqual(Array.from(context.getFilteredNovels(), item => item.id), [10]);
});

test('virtual novel rows match free-text search by their members ncodes', () => {
  const parent = {
    id: 20,
    title: '合本',
    author: '作者',
    sitename: 'サイト',
    toc_url: 'https://narou.rs/virtual/20',
    ncode: 'vs_20',
    tags: ['vs_20'],
    virtual_member_ncodes: ['n9669bk', 'n1980en'],
  };
  const ordinary = {
    id: 21,
    title: '別の作品',
    author: '別の作者',
    sitename: 'サイト',
    toc_url: 'https://ncode.syosetu.com/n1111aa/',
    ncode: 'n1111aa',
  };
  context.State = {
    novels: [parent, ordinary],
    selectedIds: new Set(),
    viewFrozen: true,
    viewNonfrozen: true,
    filterText: 'n9669bk',
  };
  const ids = () => Array.from(context.getFilteredNovels(), item => item.id);
  assert.deepEqual(ids(), [20]);
  for (const query of ['N9669BK', '9669', 'n1980en', 'missing|n9669bk', 'vs_20']) {
    context.State.filterText = query;
    assert.deepEqual(ids(), [20], `query ${query}`);
  }
  context.State.filterText = '-n9669bk';
  assert.deepEqual(ids(), [21]);
  for (const query of ['title:n9669bk', 'author:n9669bk', 'tag:n9669bk', 'n000000']) {
    context.State.filterText = query;
    assert.deepEqual(ids(), [], `query ${query}`);
  }
});

test('selection survives filtering and is pruned only by authoritative removal', () => {
  context.State = {
    novels: [{ id: 1, tags: ['shown'] }, { id: 2, tags: ['hidden'] }],
    selectedIds: new Set(['1', '2', '3']),
    viewFrozen: true, viewNonfrozen: true, filterText: 'tag:shown',
  };
  assert.deepEqual(Array.from(context.getFilteredNovels(), item => item.id), [1]);
  context.pruneSelectedIdsToCurrentList();
  assert.deepEqual(Array.from(context.State.selectedIds), ['1', '2']);
  context.State.filterText = 'tag:no-match';
  assert.equal(context.getFilteredNovels().length, 0);
  context.pruneSelectedIdsToCurrentList();
  assert.deepEqual(Array.from(context.State.selectedIds), ['1', '2']);
  context.State.novels = [{ id: 2, tags: ['hidden'] }];
  context.pruneSelectedIdsToCurrentList();
  assert.deepEqual(Array.from(context.State.selectedIds), ['2']);
});
