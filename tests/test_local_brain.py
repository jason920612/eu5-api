"""Offline inference and training checks using only synthetic campaign data."""
import importlib.util
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest
from unittest.mock import patch

from scripts import eu5_local_brain as brain


class LocalDecisionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.log = Path(temp.name) / "decisions.jsonl"
        env = patch.dict("os.environ", EU5_LOCAL_DECISION_LOG=str(self.log),
                         EU5_LOCAL_MODEL=str(brain.DEFAULT_WEIGHTS))
        env.start()
        self.addCleanup(env.stop)
        self.ov = {"tag": "AAA", "date": "1400.1.1", "locs": 4, "gold": 20, "pop": 4500,
                   "cabinet": [{"action": ""}]}

    def test_bundled_model_predicts_without_numpy(self):
        with patch.dict(sys.modules, {"numpy": None}):
            result = brain.decide_local({"overview": self.ov, "trigger_event": "monthly_pulse"})
        self.assertEqual(result["remote_tokens"], 0)
        self.assertEqual(result["actions"], [])
        self.assertIn(result["primary_choice"], brain.FAMILIES)
        self.assertEqual(result, json.loads(self.log.read_text(encoding="utf-8")))

    def decide(self, experimental=False, confidence=.5, risk=None, saving=False, **flags):
        predictions = ({"cabinet": confidence, "hold": .3, "society": .2},
                       {"stabilize_country": .8}, {}, {"enable_expansion_automation": .8})
        context = {"overview": self.ov, "state_building": {"cash_saver_on": saving},
                   "directive": {"experimental_actions": experimental, **flags}}
        with patch.object(brain, "load_model", return_value={"threshold": .5}), \
                patch.object(brain, "predict", return_value=predictions), \
                patch.object(brain, "reserve_risk", return_value=risk):
            return brain.decide_local(context)

    def test_proposals_require_explicit_opt_in_and_confidence(self):
        proposal = [{"type": "assign_cabinet", "action_id": "stabilize_country"}]
        for flag in (False, 1, "true"):
            record = self.decide(flag)
            self.assertEqual(record["suggested_actions"], proposal)
            self.assertEqual((record["actions"], record["toggles"]), ([], {}))
        self.assertEqual(self.decide(True)["actions"], proposal)
        self.assertEqual(self.decide(True, .499)["actions"], [])
        self.assertNotIn("enable_expansion_automation", self.decide(True, auto_war=False)["toggles"])
        self.ov["cabinet"][0]["action"] = "busy"
        self.assertEqual(self.decide(True)["actions"], [])

    def test_reserve_alert_hysteresis_and_player_override(self):
        for risk, saving, expected in (
            (.65, False, True), (.649, False, None), (.251, True, None),
            (.25, True, False), (.25, False, None), (None, True, None),
        ):
            with self.subTest(risk=risk, saving=saving):
                toggles = self.decide(risk=risk, saving=saving)["toggles"]
                self.assertEqual(toggles, {} if expected is None else {"save_treasury": expected})
        self.assertEqual(self.decide(True, risk=.99, stop=True)["toggles"], {})
        self.ov["is_showing_dialog"] = "1"
        self.assertEqual(self.decide(True, risk=.99)["toggles"], {})


@unittest.skipUnless(importlib.util.find_spec("numpy"), "Only training requires NumPy")
class TrainingDataTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with patch.object(sys, "path", [str(brain.ROOT / "scripts"), *sys.path]):
            from scripts import train_eu5_policy
        cls.train = train_eu5_policy

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.data = Path(temp.name)

    def test_latest_completed_observation_precedes_decision(self):
        def stamp(second):
            return f"2025-01-01T00:00:{second:02d}Z"

        con = sqlite3.connect(self.data / "eu5_state.db")
        self.addCleanup(con.close)
        con.execute("CREATE TABLE action_log (updated_at, kind, status, result_json)")
        for second in (1, 5, 11):
            state = {"query": "overview", "date": "1400.1.1", "tag": "AAA",
                     "owned_locations": 2, "gold": second}
            con.execute("INSERT INTO action_log VALUES (?, 'live_query', 'executed_acked', ?)",
                        (stamp(second), json.dumps(state)))
        con.commit()
        ref = {"event": "monthly_pulse", "date": "1400.1.1", "actions": [], "ts": stamp(10)}
        decisions = [{**ref, "ts": stamp(0)}, {**ref, "model": brain.VERSION}, ref, ref]
        (self.data / "ono_brain_decisions.jsonl").write_text(
            "\n".join(map(json.dumps, decisions)), encoding="utf-8")
        rows, skipped = self.train.examples(self.data)
        self.assertEqual([ov["gold"] for _, ov, _, _ in rows], [5])
        self.assertEqual(skipped, {"ineligible": 1, "no_recent_same_date": 1, "duplicate_state": 1})

    def test_reserve_labels_use_next_six_uninterrupted_months_only(self):
        reports = [{"event": "monthly_pulse", "date": f"1400.{i}.1", "month_idx": i,
                    "gold": 0 if i in (1, 8) else 10, "inc": i, "stab": 3,
                    "pop": 300, "locs": 2, "levy": .2} for i in (1, 2, 3, 4, 5, 6, 7, 8, 10)]
        path = self.data / "events.jsonl"
        path.write_text("\n".join(map(json.dumps, reports)), encoding="utf-8")
        examples = self.train.reserve_examples(path)
        self.assertEqual([(label, current) for _, label, current in examples], [(0, 1), (1, 0)])
        self.assertEqual(examples[0][0], brain.financial_features(reports[0]))

    def test_reserve_fit_is_independent_of_holdout_and_six_month_gap(self):
        rows = [([float(i)] * 6, i % 2, 0) for i in range(100)]
        changed = rows[:74] + [([999.] * 6, 1, 1)] * 26
        with patch.object(self.train, "reserve_examples", side_effect=[rows, changed]):
            first = self.train.train_reserve(None)
            second = self.train.train_reserve(None)
        self.assertEqual((first["train"], first["gap"], first["test"]), (74, 6, 20))
        for field in ("mean", "scale", "weights", "bias"):
            self.assertEqual(first[field], second[field])
