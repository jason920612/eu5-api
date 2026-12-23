"""UTC correlations from synthetic event streams, without starting EU5."""
import json
from pathlib import Path
import tempfile
import unittest

from scripts.eu5_campaign_dialogs import dialog_lines, summarize_dialogs


class CampaignDialogsTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.path = self.folder / "events.jsonl"

    def add(self, ident, ts, *, auto=False, segment=1, day="1337年4月1日", **fields):
        payload = {} if auto else dict(target="event", window="standard", title="議會", event_key="test.1")
        row = dict(event="auto_event_selected" if auto else "dialog_opened", segment=segment,
                   ts=ts, id=ident, date=day, payload={**payload, **fields})
        with self.path.open("a", encoding="utf-8") as f:
            f.write(json.dumps(row) + "\n")

    def test_reversed_arrival_timezones_and_exact_boundaries(self):
        self.add(1, "2026-12-23T09:01:02.000000001+08:00")
        self.add(2, "2026-12-23T01:01:00.000000001Z", auto=True, day="1337年4月2日")
        self.add(3, "2026-12-23T01:02:02+00:00", auto=True)
        self.add(4, "2026-12-23T01:02:00Z")
        self.add(5, "2026-12-23T01:03:02.000000001+00:00")
        self.add(6, "2026-12-23T01:03:00Z", auto=True)
        stats = summarize_dialogs(self.folder)
        self.assertEqual(stats["paired"], 2)
        self.assertEqual(stats["unmatched_dialog_examples"][0]["id"], 5)
        self.assertEqual(stats["unmatched_attempt_examples"][0]["id"], 6)

    def test_one_to_one_no_cross_segment_no_messages(self):
        ts = "2026-12-23T01:00:00Z"
        self.add(1, ts)
        self.add(2, ts)
        self.add(2, ts)  # same SQLite id, retransmitted
        self.add(3, ts, auto=True)
        self.add(4, ts, auto=True, segment=2)
        self.add(5, ts, segment=2, window="battle")
        self.add(6, ts, segment=2, window="message", target="message")
        self.add(7, ts, segment=2, window="expedition_message_popup", target="message")
        stats = summarize_dialogs(self.folder)
        self.assertEqual((stats["event_dialogs"], stats["auto_attempts"]), (2, 2))
        self.assertEqual((stats["paired"], stats["unmatched_dialogs"], stats["unmatched_attempts"]), (1, 1, 1))
        self.assertEqual(stats["unmatched_attempt_examples"][0]["segment"], 2)

    def test_repeat_estimate_uses_all_signature_fields(self):
        ts = "2026-12-23T01:00:00Z"
        for ident, fields in enumerate(({}, {}, {}, {"day": "1337年4月2日"}, {"segment": 2},
                                        {"window": "omen"}, {"title": "出征"}, {"event_key": "test.2"},
                                        {"target": "message", "window": "message"},
                                        {"target": "message", "window": "message"})):
            self.add(ident, ts, **fields)
        stats = summarize_dialogs(self.folder)
        self.assertEqual(stats["estimated_repeats_by_window"], {"standard": 2, "message": 1})
        self.assertEqual(stats["unmatched_dialogs"], 8)
        self.assertEqual(len(stats["unmatched_dialog_examples"]), 3)
        rendered = "\n".join(dialog_lines(stats))
        self.assertIn("無法據此推算獨立視窗數", rendered)
        self.assertIn("無法確認選擇已生效", rendered)

    def test_different_event_keys_never_pair_on_same_timestamp(self):
        ts = "2026-12-23T01:00:00Z"
        self.add(1, ts)
        self.add(2, ts, auto=True, window="standard", event_key="test.2", title="另一事件")
        stats = summarize_dialogs(self.folder)
        self.assertEqual(stats["paired"], 0)
        self.assertEqual(stats["unmatched_attempt_examples"][0]["event_key"], "test.2")
        self.add(3, ts, window="standard", event_key="test.2")
        stats = summarize_dialogs(self.folder)
        self.assertEqual((stats["paired"], stats["title_conflicts"]), (1, 1))
        self.assertEqual(stats["title_examples"][0]["attempt"], "另一事件")

    def test_keyed_delays_remain_unpaired(self):
        self.add(1, "2026-12-23T01:00:00Z")
        self.add(2, "2026-12-23T01:00:04Z", auto=True, window="standard", event_key="test.1")
        stats = summarize_dialogs(self.folder)
        self.assertEqual((stats["paired"], stats["delayed_key_pairs"], stats["unmatched_attempts"]), (0, 1, 1))

    def test_suspected_overwrite_is_independent_of_utc_pairing(self):
        # FRA, 1521-01-20: two notifications for one key, two attempts for another.
        day = "1521年1月20日"
        for ident in (12534, 12535):
            self.add(ident, "2026-12-23T04:15:55.175Z", day=day, segment=5,
                     event_key="catholic_flavor.4", title="買賣聖職？")
        for ident in (12536, 12537):
            self.add(ident, "2026-12-23T04:15:58.482Z", day=day, segment=5, auto=True,
                     window="standard", event_key="laws.0021", title="非法私人收藏")
        stats = summarize_dialogs(self.folder)
        self.assertEqual(stats["suspected_overwrites"], 1)
        self.assertEqual(stats["overwrite_examples"], [{
            "segment": 5, "date": day, "window": "standard",
            "dialogs": [{"event_key": "catholic_flavor.4", "title": "買賣聖職？",
                         "count": 2, "ids": [12534, 12535]}],
            "attempts": [{"event_key": "laws.0021", "title": "非法私人收藏",
                          "count": 2, "ids": [12536, 12537]}],
        }])
        self.assertEqual((stats["paired"], stats["unmatched_dialogs"], stats["unmatched_attempts"]), (0, 2, 2))
        self.assertEqual(stats["estimated_repeats_by_window"], {"standard": 1})
        rendered = "\n".join(dialog_lines(stats))
        for detail in ("疑似覆寫 1 組", day, "通知 catholic_flavor.4 × 2", "無通知的嘗試 laws.0021 × 2"):
            self.assertIn(detail, rendered)

        # Even a late notification with a different title and no timestamp clears B.
        self.add(12538, None, day=day, segment=5, event_key="laws.0021", title="另一標題")
        updated = summarize_dialogs(self.folder)
        self.assertEqual(updated["suspected_overwrites"], 0)
        self.assertEqual(updated["overwrite_examples"], [])

    def test_overwrite_requires_two_distinct_records_per_signature_in_one_window(self):
        ts = "2026-12-23T01:00:00Z"
        self.add(1, ts)
        self.add(2, ts)
        attempt = dict(window="standard", event_key="test.2", title="出征")
        for ident, changes in [(3, {}), (3, {}), (4, {"segment": 2}), (5, {"day": "1337年4月2日"}),
                               (6, {"window": "omen"}), (7, {"title": "條約"}), (8, {"event_key": "test.3"}),
                               (9, {"target": "message"}), (10, {"event_key": ""}), (11, {"event_key": ""}),
                               (12, {"event_key": "test.1"}), (13, {"event_key": "test.1"})]:
            self.add(ident, ts, auto=True, **{**attempt, **changes})
        self.assertEqual(summarize_dialogs(self.folder)["suspected_overwrites"], 0)
        # Repeated attempts in segment 2 still need repeated notifications.
        self.add(14, ts, segment=2, auto=True, **attempt)
        self.add(15, ts, segment=2)
        self.add(15, ts, segment=2)
        self.add(16, ts, segment=2, title="條約")
        self.assertEqual(summarize_dialogs(self.folder)["suspected_overwrites"], 0)

    def test_overwrite_counts_groups_not_combinations_and_caps_examples(self):
        for segment in range(1, 6):
            for ident, key in enumerate(("b", "b", "c", "c", "a", "a", "a", "a", "d", "d")):
                self.add(ident, None, segment=segment, window="standard", auto=ident < 4, event_key=key)
        stats = summarize_dialogs(self.folder)
        self.assertEqual(stats["suspected_overwrites"], 5)
        self.assertEqual(len(stats["overwrite_examples"]), 3)
        sample = stats["overwrite_examples"][0]
        self.assertEqual([item["event_key"] for item in sample["attempts"]], ["b", "c"])
        self.assertEqual([item["count"] for item in sample["dialogs"]], [4, 2])
        self.assertEqual(sample["dialogs"][0]["ids"], [4, 5, 6])

    def test_missing_file_timestamps_and_partial_writer(self):
        self.assertEqual(summarize_dialogs(self.folder)["paired"], 0)
        self.add(1, None)
        self.add(2, "2026-12-23T01:00:00", auto=True)  # no timezone
        self.add(3, "bad", auto=True)
        with self.path.open("ab") as f:
            f.write(b'{"event":"dialog_opened","title":"\xe4')
        stats = summarize_dialogs(self.folder)
        self.assertEqual(stats["missing_timestamp"], {"dialogs": 1, "attempts": 2})
        self.assertEqual(stats["invalid_rows"], 1)
        self.assertEqual(stats["unmatched_dialogs"] + stats["unmatched_attempts"], 0)
        self.assertTrue(json.dumps(stats))
