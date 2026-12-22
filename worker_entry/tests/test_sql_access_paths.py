"""Exercise production D1 SQL semantics and deterministic SQLite work bounds."""
import json
from pathlib import Path
import re
import sqlite3
import unittest

ROOT = Path(__file__).resolve().parents[2]
OBJECT_SQL = re.search(r'LIST_PAGE_SQL: &str = r#"(.*?)"#;',
    (ROOT / 'src/db/object_query.rs').read_text(encoding='utf-8'), re.S).group(1)
TRANSFER_REF_SQL = re.search(r'TRANSFER_REF_PAGE_SQL: &str = r#"(.*?)"#;',
    (ROOT / 'src/db/object_query.rs').read_text(encoding='utf-8'), re.S).group(1)
VIRTUAL_SOURCE = (ROOT / 'worker_entry/src/virtual_novels.rs').read_text(encoding='utf-8')
CLASSIFIED = re.search(r'const CLASSIFIED: &str = r#"(.*?)"#;', VIRTUAL_SOURCE, re.S).group(1)
CLASSIFY_SQL = CLASSIFIED + re.search(r'let update = format!\("\{CLASSIFIED\}(.*?)"\);',
    VIRTUAL_SOURCE, re.S).group(1)
CANDIDATES_SQL = CLASSIFIED + re.search(r'let enumerate = format!\("\{CLASSIFIED\}(.*?)"\);',
    VIRTUAL_SOURCE, re.S).group(1)
OBJECT_STORE_SOURCE = (ROOT / 'worker_entry/src/d1_object_store.rs').read_text(encoding='utf-8')
REPOSITORY_SOURCE = (ROOT / 'worker_entry/src/d1_repository.rs').read_text(encoding='utf-8')
WRITER_SQL = re.search(r'writer_for_key.*?\.prepare\("(.*?)",vec!\[ancestors',
                      OBJECT_STORE_SOURCE, re.S).group(1)
TOTAL_COUNT_SQL = re.search(r'const TOTAL_COUNT_SQL: &str = "(.*?)";',
                            REPOSITORY_SOURCE).group(1)
TOTAL_COUNT_MIGRATION = (ROOT / 'worker_entry/migrations/0026_novel_sort_indexes_and_total_count.sql').read_text(encoding='utf-8')


def ancestors_json(key):
    # Mirrors crate::d1_repository::ancestors: every '/'-delimited leading
    # path of the key, plus the key itself.
    parts = key.split('/')
    return json.dumps(['/'.join(parts[:index + 1]) for index in range(len(parts))])


class SqlAccessPathTests(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(':memory:')
        self.addCleanup(self.db.close)
        for migration in sorted((ROOT / 'worker_entry/migrations').glob('*.sql')):
            self.db.executescript(migration.read_text(encoding='utf-8'))
        self.db.execute('PRAGMA foreign_keys=ON')

    def bounded(self, sql, params, max_steps):
        ticks = 0
        def progress():
            nonlocal ticks
            ticks += 100
            return int(ticks > max_steps)
        self.db.set_progress_handler(progress, 100)
        try:
            return self.db.execute(sql, params).fetchall()
        finally:
            self.db.set_progress_handler(None, 0)

    def novel(self, novel_id, attribute):
        self.db.execute("""INSERT INTO novels(id,author,author_fold,title,title_fold,file_title,
            toc_url,toc_url_fold,sitename,sitename_fold,last_update,attribute_tag)
            VALUES (?,'a','a','t','t','t',?,?,'s','s','now',?)""",
            (novel_id, f'url/{novel_id}', f'url/{novel_id}', attribute))

    def test_tag_rows_cannot_outlive_their_novel_in_the_migrated_schema(self):
        self.novel(1, '小説')
        self.db.execute("INSERT INTO novel_tags(novel_id,position,tag,tag_fold) VALUES(1,0,'tag','tag')")
        with self.assertRaises(sqlite3.IntegrityError):
            self.db.execute("INSERT INTO novel_tags(novel_id,position,tag,tag_fold) VALUES(99,0,'orphan','orphan')")
        self.db.execute('DELETE FROM novels WHERE id=1')
        self.assertEqual(self.db.execute('SELECT tag FROM novel_tags').fetchall(), [])

    def test_object_pages_seek_and_keep_exact_unicode_and_sibling_boundaries(self):
        self.db.executemany("INSERT INTO objects(object_key,size,updated_at) VALUES (?,1,'now')",
            ((f'novels/book/{i:06d}',) for i in range(10000)))
        self.db.executemany("INSERT INTO objects(object_key,size,updated_at) VALUES (?,1,'now')",
            [(key,) for key in ('novels/book', 'novels/bookish/1', 'novels/book/本文', '\U0010fffftail')])
        def page(prefix, cursor, cap):
            lower = prefix + '/' if prefix else ''
            return [row[0] for row in self.bounded(OBJECT_SQL,
                dict(zip(("1", "2", "3", "4", "5"), (prefix, lower, lower + '\U0010ffff', cursor, cap))), 2000)]
        self.assertEqual(page('novels/book', '', 2), ['novels/book', 'novels/book/000000'])
        self.assertEqual(page('novels/book', 'novels/book/009998', 3),
            ['novels/book/009999', 'novels/book/本文'])
        self.db.execute("DELETE FROM objects WHERE object_key='novels/book/009998'")
        self.assertEqual(page('', 'novels/book/009998', 3),
            ['novels/book/009999', 'novels/book/本文', 'novels/bookish/1'])
        self.assertEqual(page('', 'z', 1), ['\U0010fffftail'])

    def test_virtual_classification_does_not_recompute_large_member_sets(self):
        for i in range(1, 2001):
            self.novel(i, '漫画' if i % 2 else '小説')
        groups = {str(3000+i): list(range(1, 2001)) for i in range(20)}
        for key in groups:
            self.novel(int(key), '漫画')
        self.novel(4000, '小説')
        self.novel(4001, '漫画')
        self.novel(4002, '漫画')
        groups.update({'4000': [1, 3], '4001': [2, 4], '4002': [999999]})
        self.db.execute("INSERT INTO app_state(scope,key,value_json) VALUES ('inv','virtual_novel_members',?)",
            (json.dumps(groups),))
        self.bounded(CLASSIFY_SQL, {"1": None, "2": None}, 450000)
        actual = dict(self.db.execute('SELECT id,attribute_tag FROM novels WHERE id>=3000'))
        self.assertEqual(actual, {**{3000+i: '漫画' for i in range(20)},
            4000: '漫画', 4001: '小説', 4002: '漫画'})

    def test_virtual_classification_ignores_unrelated_manga_and_reflects_member_changes(self):
        self.novel(1, None)
        self.novel(2, '小説')
        self.novel(3, '漫画')
        for i in range(10, 10010):
            self.novel(i, '漫画')
        groups = {'20001': [1, 2], '20002': [3], '20003': [1, 3],
                  '20004': [99999], '20005': []}
        for key in groups:
            self.novel(int(key), '小説' if key in ('20002', '20003') else '漫画')
        self.db.execute("INSERT INTO app_state(scope,key,value_json) VALUES ('inv','virtual_novel_members',?)",
                        (json.dumps(groups),))
        self.bounded(CLASSIFY_SQL, {"1": None, "2": None}, 10000)
        self.assertEqual(dict(self.db.execute('SELECT id,attribute_tag FROM novels WHERE id>=20001')),
                         {20001: '小説', 20002: '漫画', 20003: '小説', 20004: '漫画', 20005: '漫画'})
        # No cached classification may hide changes made by another invocation.
        self.db.execute("UPDATE novels SET attribute_tag='漫画' WHERE id=1")
        self.novel(99999, '小説')
        self.bounded(CLASSIFY_SQL, {"1": None, "2": None}, 10000)
        self.assertEqual(dict(self.db.execute('SELECT id,attribute_tag FROM novels WHERE id BETWEEN 20001 AND 20005')),
                         {20001: '小説', 20002: '漫画', 20003: '漫画', 20004: '小説', 20005: '漫画'})

    def test_virtual_reconcile_probe_is_bounded_and_continues_by_parent_id(self):
        self.novel(1, '漫画')
        groups = {}
        for parent in range(100, 140):
            self.novel(parent, '小説')
            groups[str(parent)] = [1]
        self.db.execute("INSERT INTO app_state(scope,key,value_json) VALUES ('inv','virtual_novel_members',?)",
                        (json.dumps(groups),))
        first = self.bounded(CANDIDATES_SQL, {"1": None, "2": None}, 30000)
        self.assertEqual(first, [(parent,) for parent in range(100, 132)])
        second = self.bounded(CANDIDATES_SQL, {"1": None, "2": first[-1][0]}, 10000)
        self.assertEqual(second, [(parent,) for parent in range(132, 140)])
        self.assertEqual(self.bounded(CANDIDATES_SQL, {"1": None, "2": second[-1][0]}, 1000), [])

    def test_admission_aliases_follow_identity_changes_and_rollback(self):
        self.novel(1, '小説')
        self.novel(2, '漫画')
        self.db.execute("UPDATE novels SET ncode_fold='shared',toc_url_fold='https://example.test/a/shared///' WHERE id=1")
        self.db.execute("UPDATE novels SET ncode_fold='shared',toc_url_fold='https://example.test/b/shared/' WHERE id=2")
        def lookup(target):
            return self.db.execute("SELECT MIN(novel_id) FROM novel_target_aliases WHERE target=?", (target,)).fetchone()[0]
        self.assertEqual(lookup('shared'), 1)
        self.assertEqual(lookup('a/shared'), 1)
        self.assertEqual(lookup('https://example.test/a/shared///'), 1)
        self.assertIsNone(lookup('https://example.test/a/shared'))
        self.db.execute("UPDATE novels SET ncode_fold='new',toc_url_fold='https://example.test/new/' WHERE id=1")
        self.assertEqual(lookup('shared'), 2)
        self.assertIsNone(lookup('a/shared'))
        self.assertEqual(lookup('new'), 1)
        self.db.execute("SAVEPOINT removed")
        self.db.execute("DELETE FROM novels WHERE id=2")
        self.assertIsNone(lookup('shared'))
        self.db.execute("ROLLBACK TO removed")
        self.db.execute("RELEASE removed")
        self.assertEqual(lookup('shared'), 2)
        self.db.execute("UPDATE novels SET id=4 WHERE id=1")
        self.assertEqual(lookup('new'), 4)
        # Count alias writes specifically: an ordinary metadata edit also
        # updates its revision and must not be mistaken for rewriting aliases.
        self.db.executescript("""
            CREATE TEMP TABLE alias_mutations (operation TEXT NOT NULL);
            CREATE TEMP TRIGGER watch_alias_insert AFTER INSERT ON main.novel_target_aliases
            BEGIN INSERT INTO alias_mutations VALUES ('insert'); END;
            CREATE TEMP TRIGGER watch_alias_update AFTER UPDATE ON main.novel_target_aliases
            BEGIN INSERT INTO alias_mutations VALUES ('update'); END;
            CREATE TEMP TRIGGER watch_alias_delete AFTER DELETE ON main.novel_target_aliases
            BEGIN INSERT INTO alias_mutations VALUES ('delete'); END;
        """)
        self.db.execute("UPDATE novels SET title='renamed',toc_url_fold=toc_url_fold WHERE id=4")
        self.assertEqual(self.db.execute("SELECT operation FROM alias_mutations").fetchall(), [])
        self.db.execute("DELETE FROM novels WHERE id=4")
        self.assertIsNone(lookup('new'))

    def test_transfer_ref_pages_seek_past_unrelated_keys(self):
        self.db.executemany("INSERT INTO transfer_object_refs VALUES (?,?,?,?,'d1','now','')",
            ((f'aaa/{i:06d}', 'b', 1, 'h') for i in range(30000)))
        self.db.executemany("INSERT INTO transfer_object_refs VALUES (?,?,?,?,'d1','now','')",
            [(key, 'b', 1, 'h') for key in ('other/book', 'other/book/0001', 'other/book/0002',
                'other/book/本文', 'other/bookish/1', '\U0010fffftail')])
        plan = [row[3] for row in self.db.execute('EXPLAIN QUERY PLAN ' + TRANSFER_REF_SQL,
            ('other/book', 'other/book/', 'other/book/\U0010ffff', '', 3))]
        self.assertTrue(all('SCAN transfer_object_refs' not in row for row in plan), plan)
        self.assertTrue(any('SEARCH transfer_object_refs' in row for row in plan), plan)

        def page(prefix, cursor, cap):
            descendants = prefix + '/'
            return [row[0] for row in self.bounded(TRANSFER_REF_SQL,
                dict(zip(("1", "2", "3", "4", "5"),
                         (prefix, descendants, descendants + '\U0010ffff', cursor, cap))), 1500)]

        # 30000 unrelated keys sort before 'other/': a scan could not stay in budget.
        self.assertEqual(page('other/book', '', 3),
            ['other/book', 'other/book/0001', 'other/book/0002'])
        self.assertEqual(page('other/book', 'other/book/0002', 3), ['other/book/本文'])
        # 'other/bookish/1' is a sibling, never a descendant of 'other/book'.
        self.assertEqual(page('other/book', 'other/book/本文', 3), [])
        self.assertEqual(page('other', 'other/book/本文', 3), ['other/bookish/1'])
        self.assertEqual(page('', 'other/bookish/1', 1), ['\U0010fffftail'])

    def test_transfer_ref_writes_seek_gate_ancestors_and_keep_fences(self):
        self.db.executemany("INSERT INTO novel_access_gates(prefix,epoch,closed,updated_at) VALUES(?,0,0,0)",
            [(f'g{i:05d}',) for i in range(15000)])
        self.db.executemany("INSERT INTO novel_gate_bindings(novel_id,prefix) VALUES(?,?)",
            [(i, f'g{i:05d}') for i in range(15000)])
        self.db.execute("INSERT INTO novel_gate_bindings VALUES(99999,'novels/Site/book')")
        self.db.execute("INSERT INTO novel_access_gates(prefix,epoch,closed,owner,updated_at)"
                        " VALUES('novels/Site/book',7,1,'sess_o',0)")
        insert = ("INSERT INTO transfer_object_refs(object_key,blob_key,size,sha256,backend,updated_at,blob_generation)"
                  " VALUES(?,?,?,?,'d1','now','')")
        # A closed gate without a matching storage guard still fences writes.
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'novel_recovering'):
            self.db.execute(insert, ('novels/Site/book/本文/0001.yaml', 'blob', 1, 'h'))
        self.db.execute("INSERT INTO transfer_storage_guards VALUES('tok','novels/Site/book','sess_o',7,1)")
        # With the guard the write succeeds; gate and novel revisions still move.
        self.bounded(insert, ('novels/Site/book/本文/0001.yaml', 'blob', 1, 'h'), 3000)
        self.assertEqual(self.db.execute(
            "SELECT content_revision FROM novel_access_gates WHERE prefix='novels/Site/book'").fetchone()[0], 1)
        self.assertEqual(self.db.execute(
            "SELECT content_revision FROM novel_revisions WHERE novel_id=99999").fetchone()[0], 1)
        # Ungated updates and deletes are still fenced, and stay bounded when allowed.
        self.db.execute("DELETE FROM transfer_storage_guards")
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'novel_recovering'):
            self.db.execute("UPDATE transfer_object_refs SET size=2 WHERE object_key='novels/Site/book/本文/0001.yaml'")
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'novel_recovering'):
            self.db.execute("DELETE FROM transfer_object_refs WHERE object_key='novels/Site/book/本文/0001.yaml'")
        self.db.execute("INSERT INTO transfer_storage_guards VALUES('tok','novels/Site/book','sess_o',7,1)")
        self.bounded("UPDATE transfer_object_refs SET size=2 WHERE object_key='novels/Site/book/本文/0001.yaml'",
            (), 3000)
        self.bounded("DELETE FROM transfer_object_refs WHERE object_key='novels/Site/book/本文/0001.yaml'",
            (), 3000)
        # Ref deletes do not bump the gate revision (same as the old triggers);
        # insert and update did.
        self.assertEqual(self.db.execute(
            "SELECT content_revision FROM novel_access_gates WHERE prefix='novels/Site/book'").fetchone()[0], 2)
        self.assertEqual(self.db.execute(
            "SELECT content_revision FROM novel_revisions WHERE novel_id=99999").fetchone()[0], 3)
        # S3 garbage bookkeeping survives; unrelated writes stay cheap.
        self.db.execute("INSERT INTO transfer_object_refs(object_key,blob_key,size,sha256,backend,updated_at,blob_generation)"
                        " VALUES('novels/Site/book/s3obj','s3blob',9,'h','s3','now','')")
        self.db.execute("DELETE FROM transfer_object_refs WHERE object_key='novels/Site/book/s3obj'")
        self.assertIsNotNone(self.db.execute("SELECT 1 FROM content_garbage WHERE blob_key='s3blob'").fetchone())
        self.bounded(insert, ('zzz/unrelated/deep/x.yaml', 'blob', 1, 'h'), 3000)
        # The same ancestor lookup fences direct object writes.
        self.db.execute("DELETE FROM transfer_storage_guards")
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'novel_recovering'):
            self.db.execute("INSERT INTO objects(object_key,size,updated_at) VALUES('novels/Site/book/obj',1,'now')")

    def test_writer_for_key_seeks_ancestors_and_keeps_longest_prefix_fence(self):
        self.db.executemany("INSERT INTO novel_access_gates(prefix,updated_at) VALUES(?,0)",
            [(f'g{i:05d}',) for i in range(15000)])
        self.db.executemany("INSERT INTO novel_gate_bindings(novel_id,prefix) VALUES(?,?)",
            [(i, f'b{i:05d}') for i in range(15000)])
        self.db.execute("INSERT INTO novel_access_gates(prefix,epoch,closed,owner,updated_at)"
                        " VALUES('novels',1,1,'root',0)")
        # The longest matching gate is open while a shorter ancestor is
        # closed: the fence follows the longest prefix either way.
        self.db.execute("INSERT INTO novel_access_gates(prefix,epoch,closed,owner,updated_at)"
                        " VALUES('novels/Site/book',7,0,'sess_o',0)")
        self.db.executemany("INSERT INTO novel_gate_bindings(novel_id,prefix) VALUES(?,?)",
                            [(99998, 'novels/Site'), (99997, 'novels/Site/bookish')])
        key = 'novels/Site/book/本文/0001.yaml'
        plan = [row[3] for row in self.db.execute(
            'EXPLAIN QUERY PLAN ' + WRITER_SQL, (ancestors_json(key),))]
        self.assertTrue(any('SEARCH novel_access_gates USING' in row for row in plan), plan)
        self.assertTrue(any('SEARCH novel_gate_bindings USING' in row for row in plan), plan)
        self.assertFalse(any(row.startswith('SCAN novel_access_gates')
                             or row.startswith('SCAN novel_gate_bindings') for row in plan), plan)
        self.assertIn('json_each(?1)', WRITER_SQL)
        self.assertIn('ORDER BY length(prefix) DESC', WRITER_SQL)

        def fence(candidate):
            rows = self.bounded(WRITER_SQL, (ancestors_json(candidate),), 3000)
            return rows[0][0] if rows else None

        self.assertEqual(fence(key), 'novels/Site/book')
        self.assertEqual(fence('novels/Site/book'), 'novels/Site/book')
        self.assertEqual(fence('novels/Site/book/'), 'novels/Site/book')
        self.assertEqual(fence('novels/Site/bookish/1'), 'novels/Site/bookish')
        # A binding-only prefix (no gate row yet) still fences the key.
        self.assertEqual(fence('novels/Site/other/1'), 'novels/Site')
        self.assertEqual(fence('novels/Elsewhere/1'), 'novels')
        self.assertIsNone(fence('novels2/Site/book/1'))
        self.assertIsNone(fence('other/1'))
        # Reserved keys return None in Rust before this query is built, and
        # the old scan predicate is gone from the production function.
        writer = OBJECT_STORE_SOURCE.split('pub(crate) async fn writer_for_key', 1)[1]
        writer = writer.split('pub async fn transfer_reference', 1)[0]
        self.assertLess(writer.index('is_reserved_key(key)'), writer.index('ancestors(key.as_ref())'))
        self.assertNotIn('substr(?1,1,length(prefix)', writer)

    def test_novel_total_count_backfills_and_tracks_every_novel_write_shape(self):
        def assert_total(expected):
            self.assertEqual(self.db.execute(TOTAL_COUNT_SQL).fetchone()[0], expected)
            self.assertEqual(
                self.db.execute('SELECT COUNT(*) FROM novels').fetchone()[0], expected)

        assert_total(0)
        for novel_id, attribute in ((1, '小説'), (2, '漫画'), (3, '小説')):
            self.novel(novel_id, attribute)
        assert_total(3)
        self.assertEqual(self.bounded(TOTAL_COUNT_SQL, (), 1000), [(3,)])
        # The production upsert shape: a conflict update must not recount.
        self.db.execute("INSERT INTO novels(id,author,author_fold,title,title_fold,file_title,"
                        "toc_url,toc_url_fold,sitename,sitename_fold,last_update,attribute_tag)"
                        " VALUES(1,'a','a','renamed','t','t','url/1','url/1','s','s','now','漫画')"
                        " ON CONFLICT(id) DO UPDATE SET title=excluded.title")
        assert_total(3)
        self.db.execute("UPDATE novels SET title_fold='changed' WHERE id=1")
        self.db.execute("UPDATE novels SET id=30 WHERE id=3")
        assert_total(3)
        self.db.execute('DELETE FROM novels WHERE id=2')
        assert_total(2)
        self.db.execute('SAVEPOINT probe')
        self.novel(99, '小説')
        assert_total(3)
        self.db.execute('ROLLBACK TO probe')
        self.db.execute('RELEASE probe')
        assert_total(2)
        # Re-applying the migration (existing library) backfills from the
        # live table before reinstalling the triggers.
        self.db.executescript('''
            DROP TRIGGER novel_total_count_insert;
            DROP TRIGGER novel_total_count_delete;
            DROP TABLE novel_total_count;
        ''')
        self.db.executescript(TOTAL_COUNT_MIGRATION)
        assert_total(2)
        self.novel(4, '漫画')
        assert_total(3)

    def test_novel_sort_indexes_cover_the_ordered_keys(self):
        for index, columns in (
                ('novels_length_id_idx', ['length', 'id']),
                ('novels_general_all_no_id_idx', ['general_all_no', 'id']),
                ('novels_novel_type_id_idx', ['novel_type', 'id'])):
            info = self.db.execute(f'PRAGMA index_info({index})').fetchall()
            self.assertEqual([row[2] for row in info], columns, index)

    def test_admission_alias_backfill_keeps_collisions_and_literal_url_suffixes(self):
        self.novel(1, '小説')
        self.novel(2, '小説')
        self.db.execute("UPDATE novels SET ncode_fold='https://example.test/a/b/',toc_url_fold='plain' WHERE id=1")
        self.db.execute("UPDATE novels SET ncode_fold='',toc_url_fold='https://example.test/a/b/' WHERE id=2")
        self.db.executescript("""
            DROP TRIGGER novel_target_aliases_insert;
            DROP TRIGGER novel_target_aliases_update;
            DROP TRIGGER novel_target_aliases_delete;
            DROP TABLE novel_target_aliases;
        """)
        self.db.executescript((ROOT / 'worker_entry/migrations/0018_novel_target_aliases.sql').read_text(encoding='utf-8'))
        self.assertEqual(self.db.execute("SELECT target,novel_id FROM novel_target_aliases ORDER BY target,novel_id").fetchall(),
                         [('', 2), ('/example.test/a/b', 2), ('a/b', 2), ('b', 2), ('example.test/a/b', 2),
                          ('https://example.test/a/b/', 1), ('https://example.test/a/b/', 2), ('plain', 1)])


if __name__ == '__main__':
    unittest.main()
