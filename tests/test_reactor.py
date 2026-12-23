"""Offline reactor integration tests. No EU5, model, network or user files."""
import argparse
from contextlib import ExitStack, redirect_stdout
import io
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from scripts import eu5_event_reactor as reactor
from scripts import eu5_crash_watchdog as watchdog


class ReactorTests(unittest.TestCase):
    def setUp(self):
        scope = ExitStack()
        self.addCleanup(scope.close)
        self.root = Path(scope.enter_context(tempfile.TemporaryDirectory()))
        scope.enter_context(redirect_stdout(io.StringIO()))
        scope.enter_context(patch.multiple(
            reactor, DATA_DIR=self.root, LOGS_DIR=self.root / "logs",
            DIRECTIVE_PATH=self.root / "directive.json", EVENT_LOG=self.root / "events.jsonl",
            DECADE_REPORT_PATH=self.root / "report.json", BRAIN_DECISION_LOG=self.root / "decisions.jsonl",
        ))
        scope.enter_context(patch.multiple(watchdog, DATA_DIR=self.root, REACTOR_LOG=self.root / "reactor.log"))
        self.spawn = scope.enter_context(patch.object(watchdog.subprocess, "Popen"))
        self.http = scope.enter_context(patch.object(watchdog, "http_json"))
        self.stream = scope.enter_context(patch.object(reactor.urllib.request, "urlopen"))
        scope.enter_context(patch.object(reactor.threading.Thread, "start"))
        scope.enter_context(patch.object(reactor.time, "sleep"))
        self.decide = Mock(return_value={"actions": []})
        scope.enter_context(patch.dict(sys.modules, {
            "eu5_local_brain": SimpleNamespace(decide_local=self.decide),
            "eu5_gemini_brain": None,
        }))
        self.tag = "ONO"
        self.dialog = "0"
        self.actions = []
        self.records = []
        self.original = {"level": "l0_read_only", "confirm_high_risk": True}
        self.policies = []
        self.api = scope.enter_context(patch.object(reactor, "api", side_effect=self.fake_api))
        self.save_result = {"status": "executed_acked", "ack_payload": {"name": "actual_2.eu5"}}

    def fake_api(self, method, path, body=None, **kwargs):
        if method == "POST" and path == "/api/v1/dialog/rescan":
            return 200, {"ok": True}
        if path.startswith("/api/v1/events/recent?limit="):
            limit = int(path.split("=")[1])
            return 200, self.records[:limit]
        if path == "/api/v1/policy":
            self.stream.assert_called()
            if method == "GET":
                return 200, dict(self.original)
            self.policies.append(body)
            return 200, body
        if path == "/api/v1/live/overview":
            return 200, {
                "tag": self.tag, "date": "1401" if self.tag == "ONO" else "1402",
                "is_showing_dialog": self.dialog, "owned_locations": "2", "manpower": "30",
            }
        if path == "/api/v1/actions":
            self.stream.assert_called()
            kind = body["kind"]
            self.actions.append(kind)
            if "form_country =" in kind.get("script", ""):
                self.tag = "IRO"
            if kind["type"] == "save_snapshot":
                return 200, self.save_result
            if kind["type"] == "control_time":
                return 200, {"status": "executed_acked", "ack_payload": {"is_paused": int(kind["pause"])}}
            return 200, {"status": "executed_acked"}
        if path in ("/api/v1/live/locations?limit=20", "/api/v1/live/strategic"):
            return 200, {}
        raise AssertionError((method, path))

    def session(self, *events, **config):
        dialog = config.pop("dialog", {})
        payloads = [
            {"type": "bridge_telemetry", "event": name,
             "payload": {"year": year, "date": str(year), "title": "x" * 300, "private": "ignored",
                         **(dialog if name == "dialog_opened" else {})}}
            for name, year in events
        ]
        self.stream.return_value = io.BytesIO(b"".join(
            b"data: " + json.dumps(item).encode() + b"\n\n" for item in payloads
        ))
        defaults = dict(mode="daemon", max_months=0, save_every=0, max_err_delta=60,
                        pause_on_exit=True, heartbeat_sec=20, brain="local",
                        gemini_model="unused", brain_every_months=1)
        return reactor.run_reactor(**{**defaults, **config})

    def check_form(self, size):
        history = [{"event": f"d{i}"} for i in range(1, size + 1)]
        reactor.save_campaign_memory("ONO", {"history": history, "rolling_summary": "before"})
        self.decide.side_effect = [
            {"actions": [{"type": "form_country", "formable": "IRO_f"}], "updated_context_summary": "after"},
            {"actions": []},
        ]
        with patch.object(reactor, "migrate_campaign_memory", wraps=reactor.migrate_campaign_memory) as migrate:
            self.session(("monthly_pulse", 1401), ("country_formed", 1402))
            migrate.assert_called_once_with("ONO", "IRO", "1402")
        self.assertEqual(self.decide.call_count, 2)
        ctx = self.decide.call_args.args[0]
        self.assertEqual(ctx["overview"]["tag"], "IRO")
        previous = ctx["previous_decisions_context"]
        expected = [entry["event"] for entry in history][-5:] + ["periodic_1m"]
        self.assertEqual([entry["event"] for entry in previous], expected)
        self.assertEqual(previous[-1]["chosen_actions"], ["FORM_COUNTRY:ONO->IRO"])
        self.assertEqual(ctx["context_summary"]["rolling_summary"], "after")
        marks = reactor.load_campaign_memory("IRO")["milestones"]
        self.assertEqual([m for m in marks if "TAG_CHANGE" in m], ["1402: TAG_CHANGE:ONO->IRO"])
        return json.loads(reactor.EVENT_LOG.read_text(encoding="utf-8").splitlines()[0])["acts"]

    def test_form_keeps_two_prior_decisions_and_actual_milestone_filename(self):
        self.assertIn("save:actual_2.eu5(+0e)", self.check_form(2))

    def test_form_keeps_latest_six_decisions_without_false_save_success(self):
        self.save_result = {"status": "snapshot_failed", "compiled": {"snapshot_name": "missing.eu5"}}
        acts = self.check_form(6)
        self.assertTrue(any(a.startswith("save_failed:") for a in acts))
        self.assertFalse(any(a.startswith("save:") for a in acts))

    def test_external_tag_change_migrates_summary_and_latest_decision(self):
        def external_change(ctx):
            self.tag = "IRO"
            return {"actions": [], "updated_context_summary": "external"}

        self.decide.side_effect = external_change
        self.session(("parliament_passed", 1401), ("war_ended", 1402))
        ctx = self.decide.call_args.args[0]
        self.assertEqual(ctx["overview"]["tag"], "IRO")
        self.assertEqual(ctx["context_summary"]["rolling_summary"], "external")
        self.assertEqual(ctx["previous_decisions_context"][-1]["event"], "parliament_passed")

    def test_directives_block_model_and_native_automation(self):
        reactor.save_directive({"auto_war": False, "auto_colonize": False})
        self.decide.return_value = {
            "toggles": {"enable_expansion_automation": True},
            "actions": [
                {"type": "declare_war", "target": "GYO"},
                {"type": "create_colonial_charter", "province_definition": "abc"},
                {"type": "set_automated_system", "system": "colonies", "activate": True},
            ],
        }
        self.session(("war_declared", 1401))
        ctx = self.decide.call_args.args[0]
        self.assertFalse(ctx["directive"]["auto_war"])
        self.assertFalse(ctx["directive"]["auto_colonize"])
        self.assertFalse(any(k["type"] in ("declare_war", "raise_all_levies", "create_colonial_charter") for k in self.actions))
        for system in ("colonies", "exploration", "diplomacy"):
            self.assertEqual([k["activate"] for k in self.actions if k.get("system") == system], [False])

    def test_events_are_bounded_and_filtered(self):
        events = [(event, 1401) for event in sorted(reactor.DECISION_EVENTS)]
        self.session(*events, ("monthly_pulse", 1402))
        self.assertEqual(self.decide.call_count, len(events) + 1)
        ctx = self.decide.call_args.args[0]
        self.assertEqual(ctx["overview"]["manpower"], "30")
        self.assertEqual([e["event"] for e in ctx["recent_events"]], [e for e, _ in events[-12:]])
        self.assertEqual(ctx["recent_events"][-1]["payload"], {"title": "x" * 128, "year": 1401})

    def test_decade_report_uses_confirmed_checkpoint_only(self):
        self.save_result = {"status": "executed_acked", "compiled": {"snapshot_name": "actual_3.eu5"}}
        self.session(("monthly_pulse", 1400), ("monthly_pulse", 1410), save_every=10)
        report = json.loads(reactor.DECADE_REPORT_PATH.read_text(encoding="utf-8"))
        self.assertEqual(report["checkpoint_save"], "actual_3.eu5")
        self.save_result = {"status": "snapshot_failed", "compiled": {"snapshot_name": "fail.eu5"}}
        self.session(("monthly_pulse", 1400), ("monthly_pulse", 1410), save_every=10)
        report = json.loads(reactor.DECADE_REPORT_PATH.read_text(encoding="utf-8"))
        self.assertEqual(report["checkpoint_save"], "")

    def test_early_error_restores_original_policy(self):
        with patch.object(reactor, "submit_action", side_effect=RuntimeError("during setup")):
            with self.assertRaisesRegex(RuntimeError, "during setup"):
                self.session()
        self.assertEqual(self.policies, [{"level": "l3_full_auto", "confirm_high_risk": False}, self.original])

    def test_failed_policy_put_aborts_before_any_action(self):
        self.api.side_effect = [(200, []), (200, self.original), (500, {}), (200, self.original)]
        self.assertEqual(self.session(), reactor.EXIT_HALTED)
        self.assertEqual(self.api.call_args.args, ("PUT", "/api/v1/policy", self.original))
        self.assertFalse(self.actions)

    def test_pending_dialog_halts_local_session(self):
        self.dialog = "1"
        self.assertEqual(self.session(), reactor.EXIT_HALTED)
        pending = json.loads((self.root / "pending_dialog.json").read_text(encoding="utf-8"))
        self.assertEqual(pending["tag"], "ONO")
        self.assertIn({"type": "control_time", "pause": True}, self.actions)
        self.assertFalse(any(k.get("pause") is False or k.get("enabled") is True for k in self.actions))
        self.assertEqual(self.policies[-1], self.original)

    def test_rescan_reports_existing_choices_before_native_setup(self):
        def opened(method, path, body=None, **kwargs):
            if path == "/api/v1/dialog/rescan":
                payload = self.record_dialog("Military Menu")
                payload.update(target="event", window="standard", options="default,a",
                               choices=[{"key": "a", "text": "人力"}, {"key": "unknown", "text": "其他"}])
            return self.fake_api(method, path, body, **kwargs)

        self.api.side_effect = opened
        self.assertEqual(self.session(), reactor.EXIT_HALTED)
        pending = json.loads((self.root / "pending_dialog.json").read_text(encoding="utf-8"))
        self.assertEqual(pending["choices"], [{"key": "a", "text": "人力"}, {"key": None, "text": "其他"}])
        self.assertEqual(pending["available_actions"][1]["body"]["option"], "a")
        self.assertFalse(any(k["type"] == "set_automated_system" for k in self.actions))
        self.assertFalse(reactor.dialog_visible({"is_paused_by_game": "1", "is_showing_dialog": "0"}))

    def test_skip_native_setup_keeps_monthly_inference(self):
        self.session(("monthly_pulse", 1401), native_setup=False)
        self.assertFalse(any(k["type"] == "set_automated_system" for k in self.actions))
        self.decide.assert_called_once()

    def test_local_decisions_pause_and_only_resume_before_another_month(self):
        def paused(ctx):
            self.assertTrue(self.actions[-1].get("pause"))
            return {"actions": []}

        self.decide.side_effect = paused
        self.assertEqual(self.session(("monthly_pulse", 1401), ("monthly_pulse", 1401),
                                     mode="watch", max_months=2, native_setup=False), 0)
        self.assertEqual(self.decide.call_count, 2)
        self.assertEqual(sum(k.get("pause") is False for k in self.actions), 2)
        self.assertTrue(self.actions[-1]["pause"])

    def test_partial_toggle_failure_does_not_claim_success(self):
        flags = {"cash_saver_on": False}
        with patch.object(reactor, "submit_action", side_effect=[
                {"status": "executed_acked"}, {"status": "dispatched_no_ack"}]):
            result = reactor.apply_model_toggles({"save_treasury": True}, flags)
        self.assertIsNone(flags["cash_saver_on"])
        self.assertEqual(result, ["toggle_failed:buildings=dispatched_no_ack"])

    def record_dialog(self, title):
        payload = {"event": "dialog_opened", "target": "message", "window": "message",
                   "date": "1401", "title": title, "event_key": "my_event.1", "options": "accept"}
        self.records.insert(0, {"source": "bridge", "event_type": "dialog_opened",
                                "payload_json": payload, "id": len(self.records) + 1})
        return payload

    def test_preexisting_history_ignored_and_startup_batch_captured_before_speed_five(self):
        self.record_dialog("old")

        def during_setup(method, path, body=None, **kwargs):
            kind = (body or {}).get("kind", {})
            if kind.get("system") == "trade":
                self.record_dialog("first")
                self.record_dialog("second")
            elif kind.get("pause") is True and len(self.records) == 3:
                self.record_dialog("second")
            return self.fake_api(method, path, body, **kwargs)

        self.api.side_effect = during_setup
        self.assertEqual(self.session(("monthly_pulse", 1401)), reactor.EXIT_HALTED)
        self.assertFalse(any(k.get("pause") is False for k in self.actions))
        self.assertEqual(sum(k["type"] == "set_automated_system" for k in self.actions), 1)
        record = json.loads((self.root / "pending_dialog.json").read_text(encoding="utf-8"))
        self.assertEqual([d["title"] for d in record["dialogs"]], ["first", "second", "second"])
        self.assertEqual(record["event_key"], "my_event.1")
        self.assertIn("multiple", record["warning"])
        self.assertEqual(record["available_actions"], [])
        self.decide.assert_not_called()

    def test_monthly_refresh_catches_new_dialog_without_flag_or_sse(self):
        def on_refresh(method, path, body=None, **kwargs):
            if path == "/api/v1/live/overview" and any(k.get("pause") is False for k in self.actions):
                self.record_dialog("monthly")
            return self.fake_api(method, path, body, **kwargs)

        self.api.side_effect = on_refresh
        self.assertEqual(self.session(("monthly_pulse", 1401)), reactor.EXIT_HALTED)
        record = json.loads((self.root / "pending_dialog.json").read_text(encoding="utf-8"))
        self.assertEqual(record["title"], "monthly")
        last = json.loads(reactor.EVENT_LOG.read_text(encoding="utf-8").splitlines()[-1])
        self.assertEqual((last["event"], last["interrupted"]), ("monthly_pulse", "PENDING_DIALOG"))
        self.assertEqual(record["is_showing_dialog"], "0")
        self.assertEqual(self.actions[-1], {"type": "control_time", "pause": True})
        self.decide.assert_not_called()

    def test_sse_and_db_notification_are_not_double_counted(self):
        cursor = reactor.DialogCursor()
        payload = self.record_dialog("visible")
        with patch.object(reactor, "submit_action"), self.assertRaises(reactor.ReactorHalt):
            cursor.check({"tag": "ONO"}, opened=dict(payload))
        pending = json.loads((self.root / "pending_dialog.json").read_text(encoding="utf-8"))
        self.assertEqual(pending["count"], 1)

    def test_pause_or_stop_during_setup_never_starts_game_time(self):
        for option in ("pause", "stop"):
            with self.subTest(option=option):
                reactor.save_directive({})
                def interrupted(method, path, body=None, **kwargs):
                    if (body or {}).get("kind", {}).get("system") == "trade":
                        reactor.save_directive({option: True})
                    return self.fake_api(method, path, body, **kwargs)
                self.api.side_effect = interrupted
                self.assertEqual(self.session(), reactor.EXIT_HALTED)
                self.assertFalse(any(k.get("pause") is False for k in self.actions))
                self.assertEqual(self.actions[-1], {"type": "control_time", "pause": True})
                self.assertEqual(self.policies[-1], self.original)

    def test_dialog_event_uses_reported_choices_even_before_overview_flag(self):
        for window, target, options in (
            ("age", "event", "default,adm,dip,mil"),
            ("standard", "event", ["default"]),
            ("expedition_message_popup", "message", "accept"),
            ("battle", "message", "accept"),
        ):
            with self.subTest(window=window):
                dialog = {"window": window, "target": target, "options": options}
                self.assertEqual(self.session(("dialog_opened", 1405), dialog=dialog, pause_on_exit=False), reactor.EXIT_HALTED)
                record = json.loads((self.root / "pending_dialog.json").read_text(encoding="utf-8"))
                self.assertEqual((record["window"], record["date"], record["tag"]), (window, "1405", "ONO"))
                self.assertEqual(record["is_showing_dialog"], "0")
                self.assertEqual(record["options"], options.split(",") if isinstance(options, str) else options)
                self.assertEqual(record["available_actions"], [
                    {"method": "POST", "path": "/api/v1/dialog/select", "body": {"target": target, "option": name}}
                    for name in record["options"]
                ])
                self.assertEqual(self.actions[-1], {"type": "control_time", "pause": True})
                self.decide.assert_not_called()

    def test_gemini_context_retains_recent_dialog_without_contacting_service(self):
        dialog = {"window": "age", "target": "event", "options": "default,adm,dip,mil"}
        with patch.dict(sys.modules, {"eu5_gemini_brain": SimpleNamespace(decide_with_gemini=self.decide)}):
            self.session(("dialog_opened", 1404), ("parliament_passed", 1405), brain="gemini", dialog=dialog)
        recent = self.decide.call_args.args[0]["recent_events"]
        self.assertEqual(recent[0]["payload"]["options"], ["default", "adm", "dip", "mil"])
        self.assertEqual(recent[0]["payload"]["window"], "age")
        self.assertEqual(recent[1]["event"], "parliament_passed")

    def test_mid_decision_stop_cancels_selected_action_and_restores_policy(self):
        def stop_during_model(ctx):
            reactor.save_directive({"stop": True})
            return {"actions": [{"type": "declare_war", "target": "GYO"}]}

        self.decide.side_effect = stop_during_model
        self.assertEqual(self.session(("monthly_pulse", 1401)), reactor.EXIT_HALTED)
        self.assertFalse(any(k["type"] == "declare_war" for k in self.actions))
        self.assertEqual(self.actions[-1], {"type": "control_time", "pause": True})
        self.assertEqual(self.policies[-1], self.original)

    def test_local_model_failure_halts_and_never_falls_back_to_cloud(self):
        self.decide.side_effect = FileNotFoundError("No local weights")
        self.assertEqual(self.session(("monthly_pulse", 1401)), reactor.EXIT_HALTED)
        self.assertEqual(self.actions[-1], {"type": "control_time", "pause": True})
        self.assertEqual(self.policies[-1], self.original)

    def test_stop_at_start_blocks_reactor_and_watchdog_before_io(self):
        reactor.save_directive({"stop": True})
        self.assertEqual(self.session(), reactor.EXIT_HALTED)
        self.api.assert_not_called()
        with patch.object(sys, "argv", ["watchdog"]):
            self.assertEqual(watchdog.main(), 0)
        self.http.assert_not_called()
        self.spawn.assert_not_called()

    def test_safety_stop_prevents_respawn_and_dialog_clicks(self):
        with patch.object(reactor, "error_log_lines", side_effect=[0, 99, 99]):
            code = self.session(("monthly_pulse", 1401))
        self.assertEqual(code, reactor.EXIT_HALTED)
        proc = Mock()
        proc.poll.return_value = code
        with self.assertRaises(reactor.ReactorHalt):
            watchdog.resume_session(SimpleNamespace(brain="local"), {"reactor": proc})
        self.http.assert_not_called()
        self.spawn.assert_not_called()

    def test_local_default_and_legacy_cli(self):
        parser = argparse.ArgumentParser()
        reactor.add_brain_options(parser)
        for argv, expected in (([], "local"), (["--brain", "off"], "off"),
                               (["--use-gemini"], "gemini"), (["--no-gemini"], "off")):
            self.assertEqual(parser.parse_args(argv).brain, expected)
        args = SimpleNamespace(brain="local", no_manage_reactor=False, api_base="http://127.0.0.1:7888",
                               gemini_model="unused", brain_every_months=6, reactor_heartbeat=20,
                               save_every=10, max_err_delta=80)
        watchdog.resume_session(args, {})
        self.http.assert_not_called()
        command = self.spawn.call_args.args[0]
        self.assertEqual(command[command.index("--brain") + 1], "local")
        self.assertEqual(self.spawn.call_args.kwargs["env"]["EU5_API_BASE"], args.api_base)

    def test_auto_started_server_uses_the_same_local_port(self):
        self.http.side_effect = [(503, {}), (200, {}), (503, {})]
        with patch.object(watchdog, "SERVER_EXE", Mock()):
            self.assertTrue(watchdog.ensure_api_server("http://127.0.0.1:7888", {}))
            self.assertFalse(watchdog.ensure_api_server("https://example.invalid", {}))
        self.spawn.assert_called_once()
        self.assertEqual(self.spawn.call_args.args[0][-2:], ["--bind", "127.0.0.1:7888"])

    def test_watchdog_requests_graceful_cleanup_before_forcing_shutdown(self):
        proc = Mock()
        proc.poll.return_value = None
        watchdog.stop_reactor({"reactor": proc})
        proc.stdin.close.assert_called_once()
        proc.wait.assert_called_once()
        proc.terminate.assert_not_called()
