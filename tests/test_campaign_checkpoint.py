"""Campaign checkpoint regressions with simulated acknowledgements and no live API."""
from contextlib import ExitStack
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

from scripts import eu5_campaign_batch as batch


class CheckpointTests(unittest.TestCase):
    def setUp(self):
        scope = ExitStack()
        self.addCleanup(scope.close)
        self.root = Path(scope.enter_context(tempfile.TemporaryDirectory()))
        self.saves = self.root / "profile" / "save games"
        self.saves.mkdir(parents=True)
        self.country = {"tag": "TEY", "name": "泰帕納", "capital": "teypana"}
        self.plan = {"years": 300, "countries": [self.country]}
        batch.write(self.root / "plan.json", self.plan)
        self.db = sqlite3.connect(":memory:")
        scope.callback(self.db.close)
        self.db.execute("CREATE TABLE live_events(id INTEGER PRIMARY KEY, timestamp, source, event_type, payload_json)")
        scope.enter_context(patch.object(batch, "source_db", return_value=self.db))
        scope.enter_context(patch.dict(batch.os.environ))
        host = scope.enter_context(patch.object(batch, "host"))
        host.game_pid.return_value = 123
        scope.enter_context(patch.object(batch.Campaign, "check"))
        scope.enter_context(patch.object(batch, "log"))
        scope.enter_context(patch.object(batch, "request", return_value={"level": "l1_approve"}))
        scope.enter_context(patch.object(batch.brain, "decide_local", return_value={"reserve_risk": None}))
        self.pause = scope.enter_context(patch.object(batch, "pause"))
        self.resume = scope.enter_context(patch.object(batch, "resume"))
        self.command = scope.enter_context(patch.object(batch, "command"))
        self.ov = {"tag": "TEY", "date": "1627年4月1日", "owned_locations": "2", "is_paused": "1"}
        scope.enter_context(patch.object(batch, "overview", side_effect=lambda: dict(self.ov)))
        self.c = batch.Campaign(self.root, self.plan, self.country)
        self.c.pid = 123
        self.c.save(status="running", pid=123, segment=1, checkpoint="bench_tey_1627_1.eu5",
                    checkpoint_tag="TEY", checkpoint_date=self.ov["date"])
        self.original = self.saves / self.c.state["checkpoint"]
        self.original.write_bytes(b"previous snapshot")

    def pulse(self, date):
        self.db.execute("INSERT INTO live_events VALUES (1, 'now', 'bridge', 'monthly_pulse', ?)",
                        (json.dumps({"date": date}),))

    def test_collision_logs_actual_filename_instead_of_reusing_requested_name(self):
        new = self.saves / "bench_tey_1627_1_ab123.eu5"
        new.write_bytes(b"new snapshot")
        self.command.return_value = {"ok": True, "name": new.name}
        self.c.checkpoint(self.ov)
        self.assertEqual(self.original.read_bytes(), b"previous snapshot")
        self.assertEqual(batch.find_source(self.c), new)
        self.assertEqual(batch.read(self.c.path)["checkpoint"], new.name)
        record = json.loads((self.c.folder / "checkpoints.jsonl").read_text(encoding="utf-8"))
        self.assertEqual((record["name"], record["bytes"]), (new.name, new.stat().st_size))

    def test_same_pid_resume_preserves_disk_checkpoint_and_drains_old_cursor(self):
        self.ov["date"] = "1630年4月2日"
        self.pulse("1630年4月1日")
        self.c.save(last_world=batch.day(self.ov["date"])[0])
        with patch.object(batch.Campaign, "monitor"), patch.object(batch, "exit_world"), \
                patch.object(batch, "start_world", side_effect=AssertionError("unexpected restart")):
            batch.run_batch(self.root)
        state = batch.read(self.c.path)
        self.assertEqual(state["date"], "1630年4月2日")
        self.assertEqual(state["checkpoint_date"], "1627年4月1日")
        self.assertEqual(state["checkpoint"], self.original.name)
        event = json.loads((self.c.folder / "events.jsonl").read_text(encoding="utf-8"))
        self.assertEqual((event["id"], event["segment"]), (1, 1))
        self.command.assert_not_called()

    def test_target_month_writes_checkpoint_before_completing_without_resuming(self):
        self.ov["date"] = "1637年4月2日"
        self.c.last_sample = self.c.target - 12
        self.c.save(last_world=self.c.target)
        self.pulse("1637年4月1日")

        def save(kind):
            self.assertEqual(kind["type"], "save_snapshot")
            self.assertEqual(batch.read(self.c.path)["status"], "running")
            path = self.saves / (kind["name"] + ".eu5")
            path.write_bytes(b"final snapshot")
            return {"ok": True, "name": path.name}

        self.command.side_effect = save
        with patch.object(batch.time, "sleep", side_effect=[None, AssertionError("extra monitor tick")]):
            self.c.monitor()
        state = batch.read(self.c.path)
        self.assertEqual(state["status"], "complete")
        self.assertEqual(state["checkpoint_date"], self.ov["date"])
        self.assertEqual(batch.find_source(self.c).read_bytes(), b"final snapshot")
        self.pause.assert_called_once()
        self.resume.assert_not_called()

    def test_stopped_clock_after_notification_requires_confirmed_empty_dialog(self):
        with patch.object(batch, "clock", return_value=True) as control:
            for fields in [dict(is_showing_dialog="1"), dict(is_paused="0", is_showing_dialog="0"),
                           dict(tag="KOR", is_showing_dialog="0"), dict(owned_locations="0", is_showing_dialog="0")]:
                with patch.object(batch, "overview", return_value={**self.ov, **fields}):
                    self.c.resume_after_message()
            control.assert_not_called()
            self.ov.update(is_showing_dialog="0")
            self.c.resume_after_message()
            control.assert_called_once_with(False)
