"""Synthetic SQLite and JSONL checks, independent of a running campaign."""
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest

from scripts.eu5_campaign_integrity import audit_segment


class CampaignIntegrityTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.execute("CREATE TABLE live_events(id INTEGER PRIMARY KEY, source, event_type, payload_json)")

    def source(self, eid, event="monthly_pulse", date="1337年5月1日", source="bridge"):
        self.db.execute("INSERT INTO live_events VALUES (?,?,?,?)",
                        (eid, source, event, json.dumps({"date": date, "event": event})))

    def append(self, eid, event="monthly_pulse", date="1337年5月1日", segment=1, world=False, **extra):
        row = dict(id=eid, event=event, date=date, segment=segment, **extra)
        with (self.folder / ("world.jsonl" if world else "events.jsonl")).open("a", encoding="utf-8") as f:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")

    def test_range_segment_and_source_filter_both_journals(self):
        self.source(1)
        self.source(3, "bench_country")
        self.source(5, source="game")
        self.source(8, "gui_boot", None)
        self.source(10)
        self.append(1, "other")
        self.append(3, "bench_country", world=True)
        self.append(3, "wrong", segment=2)
        self.append(5)
        self.append(8, "gui_boot", None)
        self.append(10, "other")
        result = audit_segment(self.folder, self.db, 1, 1, 8)
        self.assertEqual((result["expected"], result["matched"]), (2, 2))
        self.assertEqual((result["missing"], result["mismatched"], result["duplicates"]), (0, 0, 0))
        self.assertEqual(result["unexpected"], 1)
        self.assertEqual(result["examples"]["unexpected"], [5])
        self.assertEqual(audit_segment(self.folder, self.db, 1, 3, 3)["expected"], 0)

    def test_missing_and_disagreements_do_not_double_count_duplicates(self):
        for eid in range(1, 6):
            self.source(eid)
        self.source(6, "bench_country")
        self.append(1, segment=2)
        self.append(2, "war_declared")
        self.append(3, date="1337年6月1日")
        self.append(4)
        self.append(4)
        self.append(4)
        self.append(5)
        self.append(5, payload={"date": "1337年6月1日"})
        self.append(6, "bench_country")  # wrong journal
        result = audit_segment(self.folder, self.db, 1, 0, 6)
        self.assertEqual((result["matched"], result["missing"], result["mismatched"]), (1, 1, 4))
        self.assertEqual(result["examples"]["missing"], [1])
        self.assertEqual(result["examples"]["mismatched"], [2, 3, 5, 6])
        self.assertEqual(result["duplicates"], 3)
        self.assertEqual(result["examples"]["duplicates"], [4, 5])

    def test_retry_partial_utf8_record_without_modifying_journal_or_transaction(self):
        self.source(7)
        path = self.folder / "events.jsonl"
        content = json.dumps(dict(segment=1, id=7, event="monthly_pulse", date="1337年5月1日"),
                             ensure_ascii=False).encode()
        path.write_bytes(content[:-4])
        self.db.execute("PRAGMA query_only=ON")
        result = audit_segment(self.folder, self.db, 1, 0, 7)
        self.assertEqual(result["missing"], 1)
        self.assertEqual(path.read_bytes(), content[:-4])
        with path.open("ab") as f:
            f.write(content[-4:] + b"\n")
        updated = audit_segment(self.folder, self.db, 1, 0, 7)
        self.assertEqual(updated["matched"], 1)
        self.assertEqual(updated, audit_segment(self.folder, self.db, 1, 0, 7))
        self.assertTrue(self.db.in_transaction)
        self.assertFalse((self.folder / "world.jsonl").exists())

    def test_missing_journals_and_invalid_bridge_payload(self):
        for eid in range(1, 9):
            self.source(eid)
        self.db.execute("UPDATE live_events SET payload_json='broken' WHERE id=8")
        empty = audit_segment(self.folder, self.db, 1, 0, 8)
        self.assertEqual(empty["missing"], 8)
        self.assertEqual(empty["examples"]["missing"], [1, 2, 3, 4, 5])
        self.append(8, date=None)
        report = audit_segment(self.folder, self.db, 1, 0, 8)
        self.assertEqual((report["invalid_payloads"], report["mismatched"]), (1, 1))
        self.assertEqual(report["examples"]["invalid_payloads"], [8])
