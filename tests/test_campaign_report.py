"""Offline checks of reports produced from synthetic campaign journals."""
import json
from pathlib import Path
import tempfile
import unittest

from scripts.eu5_campaign_report import write_report


class CampaignReportTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.run = self.root / "runs" / "TEY"
        self.run.mkdir(parents=True)
        plan = {"years": 300, "countries": [
            {"tag": "TEY", "name": "泰帕納", "group": "部落"},
            {"tag": "FRA", "name": "法國", "group": "歐洲"},
        ]}
        (self.root / "plan.json").write_text(json.dumps(plan), encoding="utf-8")

    def append(self, path, **fields):
        with (self.run / f"{path}.jsonl").open("a", encoding="utf-8") as stream:
            stream.write(json.dumps({"segment": 1, **fields}, ensure_ascii=False) + "\n")

    def test_only_compare_valid_overviews_and_corresponding_segment(self):
        self.append("observations", overview={"date": "1337年4月1日", "ruler": "A", "owned_locations": "1,000",
                                              "active_wars": [], "gov_type": "部落"})
        self.append("events", event="war_declared", id=8, date="1337年9月1日")
        self.append("events", event="ruler_death", id=9, date="1337年9月1日", segment=2)
        self.append("events", event="ruler_death", id=10, date="1337年4月1日")
        self.append("observations", overview={"date": "1338年4月1日", "ruler": "B", "owned_locations": 1000,
                                              "active_wars": [{"name": "W"}], "gov_type": "君主制"},
                    decision={"model": "local"})
        self.append("observations", overview={"date": "1339年4月1日", "ruler": "B"})
        self.append("observations", overview={"date": "1339年5月1日", "ruler": "C"}, segment=2)
        report = write_report(self.root)
        run, pending = report["countries"]
        self.assertEqual(report["totals"]["decisions"], 1)
        self.assertEqual(run["matching_hook"], {"新增戰爭": 1})
        self.assertEqual(run["without_matching_hook"], {"統治者改變": 1})
        self.assertEqual(run["no_hook"], {"政體改變": 1})
        self.assertEqual(run["changes"], {"新增戰爭": 1, "統治者改變": 1, "政體改變": 1})
        self.assertEqual(pending["status"], "pending")
        self.assertEqual(pending["observations"], 0)

    def test_monthly_gaps_exclude_rewinds_segments_and_retransmissions(self):
        for segment, key, date in [(1, 1, "1400.11.1"), (1, 2, "1401.1.1"), (1, 2, "1401.1.1"),
                                   (1, 3, "1380.1.1"), (1, 4, "1380.2.1"), (2, 1, "1580.1.1")]:
            self.append("events", event="monthly_pulse", segment=segment, date=date, id=key)
        run = write_report(self.root)["countries"][0]
        self.assertEqual(run["events"], 5)
        self.assertEqual(run["data_issues"], {"duplicate_id": 1})
        self.assertEqual(run["missing_months"], 1)
        self.assertEqual(run["month_gap_examples"][0]["to"], "1401.1.1")

    def test_dialog_commands_and_auto_attempts_are_independent(self):
        self.append("events", event="dialog_opened", date="1340-01-01", payload={
            "title": "議會", "target": "event", "event_key": "parl.10", "window": "standard",
            "options": "default,a", "choices": [{"key": "a", "text": "甲"}, {"key": None, "text": "乙"}]})
        self.append("events", event="auto_event_selected", date="1340-01-01")
        self.append("events", event="dialog_opened", date="1340-01-02", payload={"window": "unknown"})
        self.append("events", event="dialog_opened", date="1340-01-02", payload={
            "title": "探險", "target": "event", "window": "expedition", "options": "default"})
        run = write_report(self.root)["countries"][0]
        self.assertEqual(run["event_counts"]["dialog_opened"], 3)
        self.assertEqual(run["event_counts"]["auto_event_selected"], 1)
        self.assertEqual(run["dialog_issues"], {"選項無可指定代號": 1, "無可用指令": 1,
                                                "缺少標題": 1, "僅有預設指令": 1})
        rendered = (self.root / "report.md").read_text(encoding="utf-8")
        self.assertIn("parl.10", rendered)
        self.assertIn("未能指定「乙」", rendered)

    def test_incomplete_tail_does_not_abort_publication(self):
        self.append("incidents", date="1340.2.1", kind="pause", detail="停滯 | <raw>")
        with (self.run / "incidents.jsonl").open("ab") as f:
            f.write(b'{"kind":"\xe4')
        write_report(self.root)
        (self.run / "status.json").write_text('{"status":"complete","target_year":1637}', encoding="utf-8")
        report = write_report(self.root)
        self.assertEqual(report["totals"]["complete"], 1)
        self.assertEqual(report["totals"]["incidents"], 1)
        self.assertEqual(report["countries"][0]["data_issues"], {"incidents.jsonl": 1})
        self.assertEqual(report, json.loads((self.root / "report.json").read_text(encoding="utf-8")))
        self.assertIn("停滯 &#124; &lt;raw>", (self.root / "report.md").read_text(encoding="utf-8"))

    def test_world_compares_one_batch_without_stale_data_or_extra_player_runs(self):
        path = self.root / "plan.json"
        plan = json.loads(path.read_bytes())
        plan["countries"] += [{"tag": "CHI", "name": "元", "aliases": ["YUA"]},
                              {"tag": "JAP", "name": "日本", "aliases": ["ASK"]}]
        path.write_text(json.dumps(plan), encoding="utf-8")
        self.append("world", event="bench_country", player="TEY", date="1400年4月1日",
                    requested="FRA", tag="FRA", gold="987.654K")
        # The newer segment was loaded from a save predating the previous sample.
        batch = dict(event="bench_country", player="TEY", date="1399年4月1日", segment=2)
        for i, (code, tag) in enumerate((("TEY", "TEY"), ("CHI", "YUA"), ("ASK", "ASK"), ("CHI", "YUA"))):
            self.append("world", **batch, requested=code, tag=tag, id=i,
                        gold="19.65K", pop="82.496M", owned_locations="1668", war_exhaustion=0)
        report = write_report(self.root)
        world = report["countries"][0]["world"]
        self.assertEqual((world["date"], world["player"], world["segment"]), ("1399年4月1日", "TEY", 2))
        self.assertEqual(world["missing_latest"], ["FRA"])
        self.assertEqual(world["batches"], 2)
        self.assertEqual(report["totals"]["world_samples"], 4)
        self.assertEqual(report["totals"]["events"], 0)
        self.assertEqual(report["totals"]["complete"], 0)
        self.assertEqual(report["countries"][1]["world"], {})
        countries = world["countries"]
        self.assertEqual(countries["FRA"], {"name": "法國", "samples": 1, "missing_samples": 1, "latest": None})
        self.assertEqual(countries["CHI"]["latest"]["tag"], "YUA")
        self.assertEqual(countries["JAP"]["latest"]["tag"], "ASK")
        self.assertEqual(countries["JAP"]["latest"]["war_exhaustion"], "0")
        md = (self.root / "report.md").read_text(encoding="utf-8")
        self.assertNotIn("987.654K", md)
        self.assertIn("82.496M | 19.65K", md)
        self.assertIn("只有焦點國能收到玩家專屬通知", md)

    def test_world_samples_do_not_mix_countries_from_separate_runs(self):
        self.append("world", event="bench_country", date="1400.4.1", requested="TEY", tag="TEY",
                    player="TEY", gold="10")
        self.run = self.root / "runs" / "FRA"
        self.run.mkdir()
        self.append("world", event="bench_country", date="1400.4.1", requested="TEY", tag="TEY",
                    player="FRA", gold="20")
        tey, fra = write_report(self.root)["countries"]
        self.assertEqual(tey["world"]["countries"]["TEY"]["latest"]["gold"], "10")
        self.assertEqual(fra["world"]["countries"]["TEY"]["latest"]["gold"], "20")
