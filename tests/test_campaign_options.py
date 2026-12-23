"""Static EU5 option and journal comparisons using only synthetic files."""
import json
from pathlib import Path
import tempfile
import unittest

from scripts.eu5_campaign_options import audit_options, option_lines


class OptionAuditTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.events = self.folder / "scripts"
        (self.events / "situations").mkdir(parents=True)
        (self.events / "situations" / "sample.txt").write_text('''
            namespace = sample
            sample.21 = {
                desc = "# } option = { name = sample.21.x }"
                trigger = { eligible = yes }
                # option = { name = sample.21.z }
                immediate = { option = { name = sample.21.y } }
                option = { name = sample.21.a
                    if = { limit = { test = yes } hidden_effect = { name = fake } }
                }
                option = { name = "sample.21.b" historical_option = yes }
                option = { name = sample.21.c trigger = { flag = yes } }
                option = { hidden = yes name = sample.21.d }
                option = { name = sample.21.e is_valid = { test = yes } }
                option = { name = { trigger = { test = yes } text = sample.21.f } }
            }
            sample.210 = { option = { name = sample.210.a } }
            sample.99 = { option = { name = sample.99.a trigger = { test = yes } } }
            sample.42 = { hidden = yes option = { name = sample.42.a } }
            sample.43 = { option = { name = sample.43.a }
        ''', encoding="utf-8-sig")
        (self.events / "age.txt").write_text('''
            ages.1 = {
                option = { name = ages.adm ai_chance = { if = { limit = { flag = yes } } } }
                option = { name = ages.dip }
                option = { name = ages.mil }
            }
        ''', encoding="utf-8")
        self.path = self.folder / "events.jsonl"

    def record(self, key="sample.21", *, attempt=False, segment=2, date="1337年9月1日",
               target="event", eid=None, **payload):
        row = {"segment": segment, "id": eid, "date": date,
               "event": "auto_event_selected" if attempt else "dialog_opened",
               "payload": dict(target=target, event_key=key, **payload)}
        with self.path.open("a", encoding="utf-8") as stream:
            stream.write(json.dumps(row) + "\n")

    def test_default_does_not_expose_unconditional_branches(self):
        self.record(options="default", eid=1)
        self.record(options="default", eid=1)
        self.record("sample.210", options="default,a")
        self.record("sample.99", options="default")
        self.record(target="message", options="accept")
        result = audit_options(self.folder, self.events)
        self.assertEqual(result["event_dialogs"], 3)
        self.assertEqual(result["audited_dialogs"], 2)
        self.assertEqual(result["dialogs_missing_options"], 1)
        self.assertEqual(result["missing_options"], 2)
        example, = result["missing_examples"]
        self.assertEqual(example["missing"], ["a", "b"])
        self.assertEqual(example["source"], "situations/sample.txt:3")
        self.assertIn("sample.21，視窗未報 a、b", "\n".join(option_lines(result)))

    def test_choices_and_explicit_commands(self):
        self.record(options=["first", "sample.21.a"])
        self.record(choices=[{"key": "a"}, {"key": "b"}])
        self.record(options="default,a,b")
        result = audit_options(self.folder, self.events)
        self.assertEqual(result["audited_dialogs"], 3)
        self.assertEqual(result["missing_options"], 1)
        self.assertEqual(result["missing_examples"][0]["missing"], ["b"])

    def test_attempt_compares_key_date_and_segment_in_either_order(self):
        self.record("ages.1", attempt=True)
        self.record("ages.1", attempt=True)
        self.record("ages.1", date="1337年9月2日", options="adm,dip,mil")
        self.record("ages.1", segment=1, options="adm,dip,mil")
        self.record("ages.1", target="message")
        self.record(attempt=True)
        self.record(options="default,a,b")
        result = audit_options(self.folder, self.events)
        self.assertEqual(result["attempts_without_dialog"], 1)
        gap, = result["attempt_examples"]
        self.assertEqual(gap["expected"], ["adm", "dip", "mil"])
        self.assertIn("ages.1", "\n".join(option_lines(result)))
        self.record("ages.1", options="adm,dip,mil")
        self.assertEqual(audit_options(self.folder, self.events)["attempts_without_dialog"], 0)

    def test_partial_records_unreadable_file_and_missing_root(self):
        self.record("sample.42", options="default")
        self.record("sample.43", options="default")
        self.record("", attempt=True)
        self.record("unknown.10", attempt=True)
        with self.path.open("ab") as file:
            file.write(b'{"segment":2,"date":"\xe4')
        (self.events / "bad.txt").write_bytes(b"\xff\xff")
        result = audit_options(self.folder, self.events)
        self.assertEqual(result["invalid_rows"], 1)
        self.assertEqual(result["unkeyed"], 1)
        self.assertEqual(result["script_errors"], 1)
        self.assertEqual(result["missing_options"], 0)
        self.assertEqual(result["unresolved_keys"], 3)
        missing = audit_options(self.folder, self.folder / "absent")
        self.assertEqual(missing["attempts_without_dialog"], 1)
        self.assertEqual(missing["audited_dialogs"], 0)
        self.assertTrue(option_lines(missing))
        absent = audit_options(self.folder / "absent", self.events)
        self.assertEqual(absent["event_dialogs"], 0)
        self.assertTrue(option_lines(absent))

    def test_examples_are_bounded_and_game_files_unchanged(self):
        original = (self.events / "age.txt").read_bytes()
        for n in range(1, 12):
            self.record(options="default", segment=n)
            self.record("ages.1", segment=n, attempt=True)
        result = audit_options(self.folder, self.events)
        self.assertEqual(result["dialogs_missing_options"], 11)
        self.assertEqual(result["attempts_without_dialog"], 11)
        self.assertLessEqual(len(result["missing_examples"]), 5)
        self.assertLessEqual(len(result["attempt_examples"]), 5)
        self.assertEqual((self.events / "age.txt").read_bytes(), original)
