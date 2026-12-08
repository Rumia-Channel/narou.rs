"""Exercise the production API v2 outcome SQL against the ordered D1 schema."""
import json
from pathlib import Path
import re
import sqlite3
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
MIGRATIONS = sorted((ROOT / "worker_entry/migrations").glob("*.sql"))
LEDGER = (ROOT / "worker_entry/src/ledger.rs").read_text(encoding="utf-8")


def production_sql(name):
    return re.search(r"const " + re.escape(name) + r': &str = r#"(.*?)"#;', LEDGER, re.S)[1]


HEADER = production_sql("UPSERT_DOWNLOAD_OUTCOME_SQL")
SECTION = production_sql("UPSERT_SECTION_OUTCOME_SQL")
PROGRESS = production_sql("SAVE_DOWNLOAD_PROGRESS_SQL")
TOUCH = production_sql("TOUCH_DOWNLOAD_OUTCOME_SQL")
NO_ACQUISITION = production_sql("RECORD_NO_ACQUISITION_SQL")
STATUS = production_sql("EXTERNAL_JOB_STATUS_SQL")
OUTCOMES = production_sql("EXTERNAL_OUTCOMES_SQL")
SECTIONS = production_sql("EXTERNAL_SECTIONS_SQL")
TERMINAL_BODY = LEDGER.split("fn mark_terminal<'a>(", 1)[1]
TERMINAL_SUCCESS = re.search(
    r'"(UPDATE worker_jobs\s+SET status = \?, last_error = NULL,[^"]+)"', TERMINAL_BODY,
)[1]
TERMINAL_FAILURE = re.search(
    r'"(UPDATE worker_jobs\s+SET status = \?, last_error = \?, updated_at = \?,\s+'
    r'lease_until = NULL, execution_token = NULL,\s+checkpoint_json = CASE[^\"]+)"', TERMINAL_BODY,
)[1]
RECORD_ATTEMPT = re.search(
    r'"(UPDATE worker_jobs\s+SET attempts = attempts \+ 1,[^"]+)"', LEDGER.split("fn record_attempt<'a>(", 1)[1],
)[1]


class JobOutcomeSqlTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "jobs.sqlite3"
        self.db = self.connect()
        self.addCleanup(lambda: self.db.close())
        for migration in MIGRATIONS:
            self.db.executescript(migration.read_text(encoding="utf-8"))
        self.add_job()

    def connect(self):
        db = sqlite3.connect(self.path)
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA foreign_keys=ON")
        return db

    def reopen(self):
        self.db.commit()
        self.db.close()
        self.db = self.connect()

    def add_job(self, job="job", token="e1"):
        self.db.execute(
            "INSERT INTO worker_jobs(job_id,kind,target,status,dedupe_key,created_at,updated_at,execution_token,attempt_started) "
            "VALUES (?,'download','https://example.test/work/book','running',?,'created','updated',?,1)",
            (job, job, token),
        )
        self.db.commit()

    def record(self, token="e1", *, job="job", novel_id=71, title="実際の小説", status="ok",
               total=2, updated=0, sections=(), done=None):
        with self.db:
            self.db.execute(HEADER, (novel_id, title, status, total, updated, job, token))
            for index, subtitle, position, new_arrival in sections:
                self.db.execute(SECTION, (
                    novel_id, index, subtitle, position, int(new_arrival), token, job,
                ))
            if done is not None:
                self.db.execute(PROGRESS, (done, total, job, token))
            return self.db.execute(TOUCH, ("observed", job, token)).rowcount

    def outcome(self, job="job"):
        return dict(self.db.execute(OUTCOMES, (job,)).fetchone())

    def new_sections(self, job="job"):
        return [(row["section_index"], row["subtitle"])
                for row in self.db.execute(SECTIONS, (job,))]

    def test_budget_continuation_and_terminal_restart_keep_actual_identity_and_sections(self):
        self.record(sections=[("1", "第1話", 0, True)], done=1)
        checkpoint = json.dumps({"job_id": "job", "next_section_index": 1})
        self.db.execute(
            "UPDATE worker_jobs SET status='pending',execution_token=NULL,checkpoint_json=? WHERE job_id='job'",
            (checkpoint,),
        )
        self.reopen()
        self.assertEqual(self.new_sections(), [("1", "第1話")])
        self.db.execute("UPDATE worker_jobs SET status='running',execution_token='e2' WHERE job_id='job'")
        self.record("e2", sections=[("2", "第2話", 1, True)], done=2)
        # The final DownloadResult's reconstructed prefix is a scalar snapshot,
        # not another save of either already observed completed section.
        self.record("e2", updated=2, done=2)
        self.assertEqual(self.db.execute(TERMINAL_SUCCESS, ("succeeded", "finished", "job", "e2")).rowcount, 1)
        self.reopen()
        row = self.db.execute(STATUS, ("job",)).fetchone()
        self.assertEqual((row["status"], row["progress_done"], row["progress_total"], row["checkpoint_done"]),
                         ("succeeded", 2, 2, None))
        self.assertEqual(self.outcome(), {
            "novel_id": 71, "title": "実際の小説", "status": "ok", "total_sections": 2, "updated_count": 2,
        })
        self.assertEqual(self.new_sections(), [("1", "第1話"), ("2", "第2話")])

    def test_attempt_count_includes_running_work_but_not_backoff_or_continuations_twice(self):
        self.assertEqual(self.db.execute(STATUS, ("job",)).fetchone()["attempts"], 1)
        self.db.execute("UPDATE worker_jobs SET status='pending' WHERE job_id='job'")
        self.assertEqual(self.db.execute(STATUS, ("job",)).fetchone()["attempts"], 1)
        self.db.execute("UPDATE worker_jobs SET status='running' WHERE job_id='job'")
        self.db.execute(RECORD_ATTEMPT, ("retryable failure", "retry", None, "job", "e1"))
        self.assertEqual(self.db.execute(STATUS, ("job",)).fetchone()["attempts"], 1)
        self.assertEqual(self.db.execute("SELECT attempts FROM worker_jobs WHERE job_id='job'").fetchone()[0], 1)
        self.db.execute("UPDATE worker_jobs SET status='running',execution_token='e2',attempt_started=1 WHERE job_id='job'")
        self.assertEqual(self.db.execute(STATUS, ("job",)).fetchone()["attempts"], 2)
        self.db.execute(RECORD_ATTEMPT, ("last failure", "retry", None, "job", "e2"))
        self.db.execute(TERMINAL_FAILURE, ("permanent", "retries exhausted", "failed", "job", "e2"))
        self.reopen()
        self.assertEqual(self.db.execute(STATUS, ("job",)).fetchone()["attempts"], 2)

    def test_direct_permanent_failure_after_retries_counts_the_final_attempt(self):
        for token, next_token in [("e1", "e2"), ("e2", "e3")]:
            self.db.execute(RECORD_ATTEMPT, ("temporary network error", "retry", None, "job", token))
            self.db.execute(
                "UPDATE worker_jobs SET status='running',execution_token=?,attempt_started=1 WHERE job_id='job'",
                (next_token,),
            )
        self.db.execute(TERMINAL_FAILURE, ("permanent", "not found", "failed", "job", "e3"))
        self.reopen()
        self.assertEqual(self.db.execute(STATUS, ("job",)).fetchone()["attempts"], 3)
        self.assertEqual(self.db.execute("SELECT attempts FROM worker_jobs WHERE job_id='job'").fetchone()[0], 2)

    def test_no_change_retry_does_not_replace_successful_download(self):
        self.record(updated=1, sections=[("1", "新着", 0, True)], done=2)
        self.assertEqual(self.db.execute(RECORD_ATTEMPT, (
            "follow-up conversion unavailable", "retry", None, "job", "e1",
        )).rowcount, 1)
        self.reopen()
        self.db.execute("UPDATE worker_jobs SET status='running',execution_token='e2',attempt_started=1 WHERE job_id='job'")
        self.record("e2", status="none", updated=0, done=2)
        self.db.execute(TERMINAL_SUCCESS, ("succeeded", "finished", "job", "e2"))
        self.reopen()
        self.assertEqual(self.new_sections(), [("1", "新着")])
        self.assertEqual(self.outcome()["updated_count"], 1)
        row = self.db.execute(STATUS, ("job",)).fetchone()
        self.assertEqual((row["status"], row["last_error"], row["attempts"]), ("succeeded", None, 2))
        self.assertEqual(self.db.execute("SELECT attempts FROM worker_jobs WHERE job_id='job'").fetchone()[0], 1)

    def test_duplicate_batches_are_idempotent_but_actual_forced_retry_counts_a_save(self):
        section = [("1", "新着", 0, True)]
        self.record(sections=section, done=1)
        self.record(sections=section, done=1)
        self.record(updated=1, done=2)
        self.assertEqual(self.outcome()["updated_count"], 1)
        self.db.execute("UPDATE worker_jobs SET execution_token='e2' WHERE job_id='job'")
        self.record("e2", sections=[("1", "新しい話題名", 0, False)], done=2)
        self.record("e2", sections=[("1", "新しい話題名", 0, False)], done=2)
        self.assertEqual(self.outcome()["updated_count"], 2)
        self.assertEqual(self.new_sections(), [("1", "新しい話題名")])

    def test_stale_and_terminal_executions_cannot_change_any_outcome(self):
        self.record(updated=1, sections=[("1", "正しい話", 0, True)], done=1)
        for status, token in [("running", "e2"), ("pending", None),
                              ("retryable", "e1"), ("permanent", "e1")]:
            with self.subTest(status=status, token=token):
                self.db.execute("UPDATE worker_jobs SET status=?,execution_token=? WHERE job_id='job'", (status, token))
                self.db.commit()
                before = self.db.total_changes
                self.assertEqual(self.record("e1", title="stale", total=900, updated=900,
                                             sections=[("1", "stale", 0, True),
                                                       ("2", "invented", 1, True)], done=900), 0)
                self.assertEqual(self.record("e1", novel_id=99, title="wrong novel"), 0)
                self.assertEqual(self.db.total_changes, before)
                self.assertEqual(self.outcome()["title"], "実際の小説")
                self.assertEqual(self.outcome()["updated_count"], 1)
                self.assertEqual(self.new_sections(), [("1", "正しい話")])
                row = self.db.execute(STATUS, ("job",)).fetchone()
                self.assertEqual((row["progress_done"], row["progress_total"]), (1, 2))

    def test_failure_keeps_progress_outcomes_and_consumer_error_after_restart(self):
        self.record(sections=[("1", "取得済み", 0, True)], done=1)
        self.record(status="failed", title="", total=2)
        error = "upstream refused the update"
        self.assertEqual(self.db.execute(TERMINAL_FAILURE, (
            "permanent", error, "failed", "job", "e1",
        )).rowcount, 1)
        self.reopen()
        row = self.db.execute(STATUS, ("job",)).fetchone()
        self.assertEqual((row["status"], row["last_error"], row["progress_done"], row["progress_total"], row["attempts"]),
                         ("permanent", error, 1, 2, 1))
        self.assertEqual(self.outcome()["status"], "failed")
        self.assertEqual(self.outcome()["title"], "実際の小説")
        self.assertEqual(self.new_sections(), [("1", "取得済み")])

    def test_virtual_no_acquisition_marker_is_fenced_and_keeps_legacy_success(self):
        self.db.execute("UPDATE worker_jobs SET kind='update' WHERE job_id='job'")
        reason = "virtual novels are excluded from acquisition"
        self.assertEqual(self.db.execute(NO_ACQUISITION, (reason, "observed", "job", "stale")).rowcount, 0)
        self.assertEqual(self.db.execute(NO_ACQUISITION, (reason, "observed", "job", "e1")).rowcount, 1)
        self.db.execute(TERMINAL_SUCCESS, ("succeeded", "finished", "job", "e1"))
        self.assertEqual(self.db.execute(NO_ACQUISITION, ("stale", "late", "job", "e1")).rowcount, 0)
        self.reopen()
        row = self.db.execute(STATUS, ("job",)).fetchone()
        self.assertEqual((row["kind"], row["status"], row["last_error"]), ("update", "succeeded", None))
        self.assertEqual(row["no_acquisition_reason"], reason)
        self.assertEqual(list(self.db.execute(OUTCOMES, ("job",))), [])
        self.assertIsNone(row["progress_total"])

    def test_checkpoint_progress_without_a_known_total_stays_unknown(self):
        for checkpoint, expected in [
            (json.dumps({"next_section_index": 17}), 17),
            (json.dumps({"next_section_index": -1}), None),
            (json.dumps({"next_section_index": "17"}), None),
            ("broken checkpoint", None),
        ]:
            with self.subTest(checkpoint=checkpoint):
                self.db.execute("UPDATE worker_jobs SET checkpoint_json=? WHERE job_id='job'", (checkpoint,))
                row = self.db.execute(STATUS, ("job",)).fetchone()
                self.assertEqual(row["checkpoint_done"], expected)
                self.assertIsNone(row["progress_done"])
                self.assertIsNone(row["progress_total"])
        self.assertEqual(list(self.db.execute(OUTCOMES, ("job",))), [])
        self.assertIsNone(self.db.execute(STATUS, ("missing",)).fetchone())

    def test_receipts_are_isolated_per_job_and_cascade_only_with_their_job(self):
        self.record(sections=[("1", "first job", 0, True)])
        self.add_job("other")
        self.record(job="other", sections=[("1", "second job", 0, True)])
        self.assertEqual(self.new_sections(), [("1", "first job")])
        self.assertEqual(self.new_sections("other"), [("1", "second job")])
        self.db.execute("DELETE FROM worker_jobs WHERE job_id='job'")
        self.assertEqual(list(self.db.execute(OUTCOMES, ("job",))), [])
        self.assertEqual(self.new_sections(), [])
        self.assertEqual(self.new_sections("other"), [("1", "second job")])


if __name__ == "__main__":
    unittest.main()
