"""No Steam, real game profile, or network access is used in these checks."""
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

from scripts import eu5_campaign_batch as batch


class BatchTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.saves = self.root / "profile" / "save games"
        self.saves.mkdir(parents=True)
        (self.root / "data").mkdir()
        self.db = sqlite3.connect(self.root / "data" / "eu5_state.db")
        self.addCleanup(self.db.close)
        self.db.execute("CREATE TABLE live_events(id INTEGER PRIMARY KEY, timestamp, source, event_type, payload_json)")
        self.plan = batch.read(Path("scripts/eu5_campaign_plan.json"))
        self.country = self.plan["countries"][0]
        self.c = batch.Campaign(self.root, self.plan, self.country)
        self.addCleanup(self.c.db.close)
        self.c.state["segment"] = 1

    def test_staging_keeps_history_and_exposes_only_the_requested_checkpoint(self):
        src = self.saves / "bench_tey_1397_1.eu5"
        data = b"SAV0303" + b"0123" * 9
        src.write_bytes(data)
        other = self.saves / "autosave.eu5"
        other.write_bytes(b"other")
        self.c.state["checkpoint"] = src.name
        batch.stage_save(self.root, batch.find_source(self.c), "TEY")
        self.assertEqual(list(self.saves.glob("*.eu5")), [self.saves / "batch_TEY.eu5"])
        self.assertEqual((self.saves / "batch_TEY.eu5").read_bytes(), data)
        self.assertEqual(batch.find_source(self.c).read_bytes(), data)
        self.assertEqual(next((self.root / "archive").glob("*/autosave.eu5")).read_bytes(), b"other")
        with self.assertRaises(RuntimeError):
            batch.stage_save(self.root, batch.find_source(self.c), "../other")

    def test_date_and_country_validation_includes_display_aliases(self):
        jp = next(c for c in self.plan["countries"] if c["tag"] == "JAP")
        loaded = dict(tag="ASK", date="1337年4月1日", capital_tag="kyoto")
        batch.check_player(loaded, jp, batch.DATE_ZERO)
        for wrong in (dict(tag="KOR"), dict(date="1337年4月2日"), dict(capital_tag="dadu")):
            with self.assertRaises(RuntimeError):
                batch.check_player({**loaded, **wrong}, jp, batch.DATE_ZERO)
        self.assertEqual(self.c.target, batch.day("1637年4月1日")[0])

    def test_events_record_gaps_and_keep_world_rows_separate(self):
        for name, date in [("monthly_pulse", "1337年5月1日"), ("bench_country", "1337年5月2日"),
                           ("monthly_pulse", "1337年7月1日"), ("war_declared", "1337年7月7日")]:
            payload = json.dumps(dict(date=date, event=name, tag="TEY", requested="TEY"))
            self.db.execute("INSERT INTO live_events(timestamp,source,event_type,payload_json) "
                            "VALUES('now','bridge',?,?)", (name, payload))
        self.db.commit()
        self.c.events()
        self.c.events()
        lines = lambda file: (self.c.folder / file).read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(lines("world.jsonl")), 1)
        self.assertEqual(len(lines("events.jsonl")), 3)
        self.assertEqual(json.loads(lines("incidents.jsonl")[0])["kind"], "pulse_gap")
        self.assertIn("war_declared", self.c.interesting)

    def test_no_global_policy_escalation_or_blind_ack(self):
        with patch.object(batch, "request", side_effect=[
            {"status": "pending_approval", "id": "123"},
            {"status": "execution_failed", "ack_payload": {"ok": False}},
        ]) as http:
            with self.assertRaises(RuntimeError):
                batch.command({"type": "bridge_ping"})
        self.assertEqual(http.call_args_list[1].args, ("POST", "actions/123/approve", {}))

    def test_cross_section_only_retries_missing_country_with_verified_alias(self):
        date = "1406年7月29日"
        self.c.plan["countries"] = [c for c in self.plan["countries"] if c["tag"] in ("JAP", "CHI")]
        def reply(rec):
            alias = "c:ASK ?=" in rec["script"]
            obj = dict(event="bench_country", date=date, requested="JAP" if alias else "CHI",
                       scope="ASK" if alias else "CHI", tag="ASK" if alias else "YUA")
            self.db.execute("INSERT INTO live_events(timestamp,source,event_type,payload_json) "
                            "VALUES('now','bridge','bench_country',?)", (json.dumps(obj),))
            self.db.commit()
        with patch.object(batch, "command", side_effect=reply) as cmd, patch.object(batch.time, "sleep"):
            self.c.cross_section(date)
        self.assertEqual(self.c._world, {"JAP", "CHI"})
        self.assertEqual(cmd.call_count, 2)
        retry = cmd.call_args_list[1].args[0]["script"]
        self.assertTrue(retry.startswith("c:ASK ?="))
        self.assertNotIn("c:YUA", retry)
        self.assertIn(r'\"requested\":\"JAP\"', retry)
        self.assertIn(r'\"scope\":\"ASK\"', retry)
        with self.assertRaises(ValueError):
            batch.world_script([dict(tag="JAP")], scopes={"JAP": "ASK }"})

    def test_exit_rechecks_disappearing_process_but_never_ignores_foreign_game(self):
        for errors in ([RuntimeError(), None], [RuntimeError(), RuntimeError()]):
            with patch.object(self.c, "guard"), patch.object(batch, "request") as req, \
                    patch.object(batch.host, "game_pid", side_effect=errors), patch.object(batch.time, "sleep"):
                if errors[-1] is None:
                    batch.exit_world(self.c)
                else:
                    with self.assertRaises(RuntimeError):
                        batch.exit_world(self.c)
                req.assert_called_once_with("POST", "gui/exec", {"expression": "Application.Quit"})

    def test_formable_requires_exact_country_and_history_without_changing_seed_rules(self):
        eng = next(c for c in self.plan["countries"] if c["tag"] == "ENG")
        self.assertNotIn("has_or_had_tag", batch.world_script([eng]))
        script = batch.world_script([eng], scopes={"ENG": "GBR"})
        self.assertIn("c:GBR ?= { if = { limit = { has_or_had_tag = ENG } test_log", script)
        self.assertIn(r'\"requested\":\"ENG\"', script)
        self.assertIn(r'\"scope\":\"GBR\"', script)
        with self.assertRaises(RuntimeError):
            batch.check_player(dict(tag="GBR", date="1337.4.1", capital_tag="london"), eng, batch.DATE_ZERO)

    def test_transient_windows_reader_retries_only_status_publish(self):
        path = self.c.path
        batch.write(path, {"cursor": 1})
        publish = Path.replace
        calls = []
        def busy(temp, dest):
            calls.append(dest)
            if len(calls) == 1:
                self.assertEqual(batch.read(path)["cursor"], 1)
                raise PermissionError("shared file")
            return publish(temp, dest)
        with patch.object(Path, "replace", busy), patch.object(batch.time, "sleep"):
            batch.write(path, {"cursor": 2})
        self.assertEqual(calls, [path, path])
        self.assertEqual(batch.read(path)["cursor"], 2)
