"""Independent game log evidence and bridge delivery, without a running server."""
import json
from pathlib import Path
import sqlite3
import tempfile
from types import SimpleNamespace
import unittest

from scripts import eu5_campaign_sources as sources
from scripts.eu5_campaign_report import changes


class SourceTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)

    def test_read_native_only_when_complete(self):
        path = self.folder / "game.log"
        data = "[01:02:03][situation.cpp:7]: SITUATION: 百年战争 starts on 1337年7月1日\r\n".encode()
        path.write_bytes(data[:-5])
        self.assertEqual(sources.read_source(path, 0), (0, []))
        path.write_bytes(data + b"unrelated\n")
        offset, rows = sources.read_source(path, 0)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["event"], "situation")
        self.assertEqual(rows[0]["raw"], data.decode().strip())
        self.assertEqual(sources.read_source(path, offset), (offset, []))

    def test_compare_current_session_only_and_keep_multiplicity(self):
        path = self.folder / "eu5_api_sdk.log"
        row = {"event": "dialog_opened", "date": "1340.6.9", "window": "standard"}
        line = "@@EU5API_EVT:" + json.dumps(row) + "@@EU5_TITLE:@@EU5API_EVT:ignored\n"
        path.write_text(line * 2 + "@@EU5API_EVT:{broken\n", encoding="utf-8")
        offset, records = sources.read_source(path, 0, sdk=True)
        self.assertEqual(len(records), 3)
        self.assertEqual(offset, path.stat().st_size)
        with (self.folder / "sdk.jsonl").open("w") as out:
            for session in (1, 2):
                for record in records:
                    print(json.dumps(dict(session=session, **record)), file=out)
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        db.execute("CREATE TABLE live_events(id INTEGER PRIMARY KEY, source, event_type, payload_json)")
        for _ in range(2):
            db.execute("INSERT INTO live_events(source, event_type, payload_json) VALUES('bridge',?,?)",
                       (row["event"], json.dumps(row)))
        c = SimpleNamespace(folder=self.folder, db=db, state={"session_start": 1, "session": 2})
        counts = sources.audit_sources(c)
        self.assertEqual(counts["seen"], {"bridge/dialog_opened": 2})
        self.assertEqual(counts["unmatched"], {"bridge/dialog_opened": 1})
        self.assertEqual(counts["matched"], {"bridge/dialog_opened": 1})
        self.assertEqual(counts["invalid"], 1)

    def test_rollover_drains_old_file_before_larger_replacement(self):
        logs = self.folder / "profile" / "logs"
        logs.mkdir(parents=True)
        path = logs / "eu5_api_sdk.log"
        line = lambda tag: '@@EU5API_EVT:{"event":"bench_country","requested":"' + tag + '"}\n'
        path.write_text(line("TEY"), encoding="utf-8")
        out = []
        c = SimpleNamespace(root=self.folder, state={"session": 5},
                            row=lambda name, **row: out.append(row["requested"]))
        sources.harvest(c)
        with path.open("a", encoding="utf-8") as stream:
            stream.write(line("FRA"))
        path.rename(logs / "eu5_api_sdk.1.log")
        path.write_text(line("KOR") + line("ONO") + line("ENG"), encoding="utf-8")
        sources.harvest(c)
        sources.harvest(c)
        self.assertEqual(out, ["TEY", "FRA", "KOR", "ONO", "ENG"])

    def test_research_changes_and_cabinet_order(self):
        cabinet = [{"character": "A"}, {"character": "B"}]
        old = dict(research_active="0", research_name="", cabinet=cabinet, known_institutions=[])
        new = dict(research_active="1", research_name="文字", cabinet=cabinet[::-1],
                   known_institutions=[{"name": "制度甲"}])
        self.assertEqual([name for name, detail in changes(old, new)], ["研究項目改變", "已知制度改變"])
        self.assertEqual(list(changes({}, new)), [])
