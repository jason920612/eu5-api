"""Event-driven EU5 commander. Local decisions by default, optional OpenRouter.

Consumes native EU5 engine-push events streamed over SSE (/api/v1/stream):
  eu5_api_on_actions.txt -> test_log(eu5_api) -> eu5_api_sdk.log -> watcher.rs (25ms) -> SSE

Runtime controls:
- SSE event loop & 20s stall-only heartbeat watchdog
- error.log spike circuit breaker (--max-err-delta)
- Periodic checkpoint saves (--save-every) & decade_report.json writer
- Live user override forwarding via data/agent_directive.json

Usage:
    python scripts/eu5_event_reactor.py --mode daemon --brain local
"""
from __future__ import annotations

import argparse
from collections import deque
from contextlib import contextmanager
import http.client
import json
import os
import pathlib
import re
import socket
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

# A deliberate halt is distinct from a dropped stream or a crashed game.
EXIT_HALTED = 20
PARENT_STOPPED = threading.Event()
DECISION_EVENTS = {
    "war_declared", "civil_war_start", "civil_war_won", "ruler_death", "location_owner_changed",
    "charter_finished", "parliament_started", "parliament_passed", "colonial_charter_failed",
    "parliament_failed", "war_ended", "revolt_start", "bankruptcy", "country_formed",
}
BASE = os.environ.get("EU5_API_BASE", "http://127.0.0.1:7555")
DATA_DIR = pathlib.Path(os.environ.get("EU5_AGENT_DATA_DIR") or REPO_ROOT / "data").resolve()
EU5_USER_DIR = pathlib.Path(os.environ.get("EU5_USER_DATA_DIR") or pathlib.Path.home() / "Documents" / "Paradox Interactive" / "Europa Universalis V").resolve()
LOGS_DIR = EU5_USER_DIR / "logs"
EVENT_LOG = DATA_DIR / "ono_event_log.jsonl"
DIRECTIVE_PATH = DATA_DIR / "agent_directive.json"
DECADE_REPORT_PATH = DATA_DIR / "decade_report.json"
BRAIN_DECISION_LOG = pathlib.Path(os.environ.get("EU5_LOCAL_DECISION_LOG") or DATA_DIR / "ono_brain_decisions.jsonl")

CORE_SYSTEMS = [
    "trade",
    "research",
    "finances",
    "credit",
    "cabinetmembers",
    "parliament",
    "estates",
    "bureaucracy",
    "laws",
    "governmentreforms",
    "productionmethods",
    "closebuildings",
    "cultureacceptance",
    "religiousdoctrines",
    "diplomacy",
    "replacegenerals",
]
CASH_DRAIN_SYSTEMS = ["subsidizebuildings", "buildings", "expandbuildings", "expandrgo", "rgo"]
SAFE_SURPLUS_SYSTEMS = ["rgo", "buildings"]
EXPANSION_SYSTEMS = ["colonies", "exploration", "armybuilder", "navybuilder", "replaceadmirals"]


def add_brain_options(parser: argparse.ArgumentParser) -> None:
    select = parser.add_mutually_exclusive_group()
    select.add_argument("--brain", choices=("local", "gemini", "off"), default="local")
    select.add_argument("--use-gemini", dest="brain", action="store_const", const="gemini")
    select.add_argument("--no-gemini", dest="brain", action="store_const", const="off")
    parser.add_argument("--gemini-model", default="google/gemini-decision-2")


_HTTP_TLS = threading.local()
_BASE_PARTS = urllib.parse.urlparse(BASE)
_BASE_HOST = _BASE_PARTS.hostname or "127.0.0.1"
_BASE_PORT = _BASE_PARTS.port or (443 if _BASE_PARTS.scheme == "https" else 80)


def _get_conn(timeout: float) -> http.client.HTTPConnection:
    conn = getattr(_HTTP_TLS, "conn", None)
    if conn is not None:
        conn.timeout = timeout
        if conn.sock is not None:
            conn.sock.settimeout(timeout)
        return conn
    if _BASE_PARTS.scheme == "https":
        conn = http.client.HTTPSConnection(_BASE_HOST, _BASE_PORT, timeout=timeout)
    else:
        conn = http.client.HTTPConnection(_BASE_HOST, _BASE_PORT, timeout=timeout)
    _HTTP_TLS.conn = conn
    return conn


def _reset_conn() -> None:
    conn = getattr(_HTTP_TLS, "conn", None)
    if conn is not None:
        try:
            conn.close()
        except Exception:
            pass
        _HTTP_TLS.conn = None


def api(method: str, path: str, body: dict[str, Any] | None = None, timeout: float = 20.0) -> tuple[int, Any]:
    """HTTP/1.1 Keep-Alive client (reuses 1 socket per thread; retries transient WinError 10055)."""
    data = json.dumps(body).encode("utf-8") if body is not None else None
    headers = {"Connection": "keep-alive"}
    if data is not None:
        headers["Content-Type"] = "application/json"
    last_err: Exception | None = None
    for attempt in range(4):
        try:
            conn = _get_conn(timeout)
            conn.request(method, path, body=data, headers=headers)
            resp = conn.getresponse()
            raw = resp.read().decode("utf-8", errors="replace")
            status = resp.status
            try:
                return status, json.loads(raw)
            except Exception:
                return status, {"error": raw}
        except (http.client.HTTPException, OSError, urllib.error.URLError) as e:
            last_err = e
            _reset_conn()
            time.sleep(0.4 * (attempt + 1))
    return 503, {"error": str(last_err)}


def parse_num(v: Any) -> float:
    if v is None:
        return 0.0
    s = str(v).replace(",", "").replace("%", "").strip()
    mult = 1.0
    if s.endswith("M"):
        mult = 1_000_000.0
        s = s[:-1]
    elif s.endswith("K") or s.endswith("k"):
        mult = 1_000.0
        s = s[:-1]
    try:
        return float(s) * mult
    except ValueError:
        return 0.0


def error_log_lines() -> int:
    p = LOGS_DIR / "error.log"
    if not p.exists():
        return 0
    return len(p.read_text(encoding="utf-8", errors="replace").splitlines())


def debug_log_bytes() -> int:
    p = LOGS_DIR / "debug.log"
    return p.stat().st_size if p.exists() else 0


def load_directive() -> dict[str, Any]:
    if PARENT_STOPPED.is_set():
        return {"stop": True}
    try:
        data = json.loads(DIRECTIVE_PATH.read_text(encoding="utf-8-sig"))
        if not isinstance(data, dict):
            raise ValueError("expected an object")
        return data
    except FileNotFoundError:
        return {}
    except (OSError, ValueError) as exc:
        print(f"[DIRECTIVE] Cannot read {DIRECTIVE_PATH}: {exc}. Suspending automation.", flush=True)
        return {"pause": True}


def save_directive(d: dict[str, Any]) -> None:
    DIRECTIVE_PATH.parent.mkdir(parents=True, exist_ok=True)
    pending = DIRECTIVE_PATH.with_suffix(".tmp")
    pending.write_text(json.dumps(d, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    pending.replace(DIRECTIVE_PATH)


def blocked_by_directive(kind: dict[str, Any], directive: dict[str, Any]) -> bool:
    action = kind.get("type")
    system = str(kind.get("system") or "").lower() if action == "set_automated_system" and kind.get("activate") else ""
    return (
        (not directive.get("auto_war", True) and (action == "declare_war" or system == "diplomacy"))
        or (not directive.get("auto_colonize", True) and (action == "create_colonial_charter" or system in ("colonies", "exploration")))
    )


def submit_action(domain: str, kind: dict[str, Any], intent: str) -> dict[str, Any]:
    directive = load_directive()
    stopping = directive.get("stop") or directive.get("pause")
    if blocked_by_directive(kind, directive) or (stopping and not (
        (kind.get("type") == "control_time" and kind.get("pause") is True)
        or (kind.get("type") == "set_auto_event" and kind.get("enabled") is False)
    )):
        return {"status": "blocked_by_directive"}
    _, res = api(
        "POST",
        "/api/v1/actions",
        {
            "domain": domain,
            "kind": kind,
            "intent": intent,
            "dry_run": False,
            "visualize": False,
        },
    )
    return res


def confirmed_snapshot(result: dict[str, Any]) -> str:
    ack = result.get("ack_payload") or {}
    if result.get("status") != "executed_acked" or ack.get("ok") is False:
        return ""
    return str(ack.get("name") or (result.get("compiled") or {}).get("snapshot_name") or "")


def pause_and_save(snap_name: str, reason: str, *, auto_resume: bool = True) -> tuple[dict[str, Any], int]:
    eb = error_log_lines()
    submit_action("script", {"type": "set_auto_event", "enabled": False}, f"Suspend auto-resume for save: {reason}")
    try:
        submit_action("time", {"type": "control_time", "pause": True}, f"Pause before save: {reason}")
        time.sleep(0.5)
        sres = submit_action("script", {"type": "save_snapshot", "name": snap_name}, reason)
        time.sleep(0.8)
    finally:
        if auto_resume:
            submit_action("script", {"type": "set_auto_event", "enabled": True}, "Restore auto-resume after save")
    return sres, error_log_lines() - eb


def append_event_log(record: dict[str, Any]) -> None:
    EVENT_LOG.parent.mkdir(parents=True, exist_ok=True)
    with EVENT_LOG.open("a", encoding="utf-8") as f:
        f.write(json.dumps(record, ensure_ascii=False) + "\n")


def compute_estate_health(ov: dict[str, Any]) -> tuple[float, float, float]:
    estates = [e for e in (ov.get("estates") or []) if str(e.get("name") or "") not in ("王室", "Crown")]
    if not estates:
        return 0.0, 0.0, 0.0
    avg_sat = sum(parse_num(e.get("satisfaction")) for e in estates) / len(estates)
    avg_tgt = sum(parse_num(e.get("target_satisfaction")) for e in estates) / len(estates)
    tax_sum = sum(parse_num(e.get("last_month_tax")) for e in estates)
    return avg_sat, avg_tgt, tax_sum


def force_cabinet_action(action_id: str, reason: str) -> dict[str, Any]:
    return submit_action(
        "cabinet",
        {
            "type": "run_effect",
            "script": f"random_cabinet = {{ set_cabinet_action = {{ type = cabinet_action:{action_id} }} }}",
        },
        reason,
    )


def is_game_over_overview(ov: dict[str, Any]) -> bool:
    tag = str(ov.get("tag") or "").strip()
    locs = str(ov.get("owned_locations", "")).strip()
    return bool(tag) and locs == "0"


class ReactorHalt(Exception):
    """Do not restart an unattended session after this condition."""


def recent_records(limit: int) -> list[dict[str, Any]]:
    code, rows = api("GET", f"/api/v1/events/recent?limit={limit}", timeout=3.0)
    if code != 200 or not isinstance(rows, list) or any(
        not isinstance(row, dict) or not isinstance(row.get("id"), int) for row in rows
    ):
        raise ReactorHalt("Cannot verify recent game events")
    return rows  # The server returns newest first.


class DialogCursor:
    """Catch GUI events queued while a synchronous bridge action is in flight."""

    def __init__(self) -> None:
        rows = recent_records(1)
        self.latest = rows[0]["id"] if rows else 0
        self.lock = threading.Lock()
        self.halted = False

    def collect(self) -> list[dict[str, Any]]:
        rows = recent_records(24)
        if len(rows) == 24 and rows[-1]["id"] > self.latest + 1:
            rows = recent_records(300)
        if (rows[0]["id"] if rows else 0) < self.latest:
            raise ReactorHalt("Game event history changed during session")
        if len(rows) == 300 and rows[-1]["id"] > self.latest + 1:
            raise ReactorHalt("Unverified gap in game event history")
        batch = []
        for row in reversed(rows):
            if row["id"] <= self.latest:
                continue
            self.latest = row["id"]
            if row.get("source") == "bridge" and row.get("event_type") == "dialog_opened":
                payload = row.get("payload_json")
                batch.append(payload if isinstance(payload, dict) else {})
        return batch

    def check(self, ov: dict[str, Any], opened: dict[str, Any] | None = None) -> None:
        with self.lock:
            if self.halted:
                raise ReactorHalt("PENDING_DIALOG")
            batch = self.collect()
            if opened is None and not batch and not dialog_visible(ov):
                return
            self.halted = True
            # Pause first. Other windows from the same GUI update can be logged
            # while waiting for the pause ACK. Each DB id is consumed only once.
            submit_action("time", {"type": "control_time", "pause": True}, "Dialog requires player confirmation")
            try:
                batch.extend(self.collect())
            except ReactorHalt as exc:
                print(f"[DIALOG] Unable to check for additional windows: {exc}", flush=True)
            if opened is not None and opened not in batch:
                batch.append(opened)
            check_dialog(ov, batch)


def dialog_options(payload: dict[str, Any]) -> list[str]:
    options = payload.get("options")
    if isinstance(options, str):
        options = [name.strip() for name in options.split(",", 24)]
    if not isinstance(options, list):
        return []
    return [option for option in options[:24] if isinstance(option, str)
            and re.fullmatch(r"[A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)*", option) and len(option) <= 120]


def dialog_actions(window: str, target: str, options: list[str]) -> list[dict[str, Any]]:
    if target == "message":
        allowed = ("accept", "decline") if window == "message" else ("accept",)
        choices = ["accept" if option == "default" else option for option in options]
        choices = [option for option in choices if option in allowed]
    elif target == "event":
        choices = options
    else:
        return []
    return [{"method": "POST", "path": "/api/v1/dialog/select", "body": {"target": target, "option": option}}
            for option in dict.fromkeys(choices)]


def dialog_visible(ov: dict[str, Any]) -> bool:
    # A fresh load sets is_paused_by_game even with no window open.
    return (str(ov.get("is_showing_dialog")).lower() in ("1", "true", "yes")
            or bool(ov.get("dialog") or ov.get("pending_events")))


def dialog_record(ov: dict[str, Any], opened: dict[str, Any] | None = None) -> dict[str, Any]:
    payload = opened if opened is not None else ov.get("dialog")
    if not isinstance(payload, dict):
        payload = {}
    window = str(payload.get("window") or "unknown")[:40]
    target = payload.get("target")
    if target not in ("message", "event"):
        if window in ("message", "battle", "expedition_message_popup"):
            target = "message"
        elif window in ("standard", "expedition", "age", "omen"):
            target = "event"
        else:
            target = ""
    options = dialog_options(payload)
    pending = {key: ov.get(key) for key in ("tag", "date", "is_showing_dialog", "is_paused", "is_paused_by_game", "is_paused_by_player")}
    pending.update({
        "event": "dialog_opened" if opened is not None else "dialog_detected",
        "tag": ov.get("tag") or payload.get("tag"),
        "date": payload.get("date") or ov.get("date"),
        "window": window,
        "title": str(payload.get("title") or "")[:512],
        "event_key": str(payload.get("event_key") or "")[:128],
        "target": target,
        "options": options,
        "choices": [
            {"key": item.get("key") if item.get("key") in options else None,
             "text": str(item.get("text") or "")[:512]}
            for item in (payload.get("choices") or [])[:16] if isinstance(item, dict)
        ],
        "available_actions": dialog_actions(window, target, options),
    })
    return pending


def check_dialog(ov: dict[str, Any], batch: list[dict[str, Any]]) -> None:
    records = [dialog_record(ov, item) for item in batch] or [dialog_record(ov)]
    # Backwards compatible details for a single window. No per-window selection
    # is implied by the display title, event key, or event log record.
    pending = dict(records[0], dialogs=records, count=len(records))
    pending["warning"] = (
        "The API targets all matching windows of a type. One accept may apply to multiple "
        "messages. Review each window in the game before continuing."
    )
    if len(records) > 1:
        pending["available_actions"] = []
        print(f"[DIALOG] {pending['warning']}", flush=True)
    path = DATA_DIR / "pending_dialog.json"
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(pending, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        for record in records:
            append_event_log(compact_event(record["event"], record))
        print(f"[DIALOG] {len(records)} dialog(s) require player confirmation. See {path}", flush=True)
    except OSError as exc:
        print(f"[DIALOG] Cannot write {path}: {exc}", flush=True)
    raise ReactorHalt("PENDING_DIALOG")


def is_in_confederation(strat: dict[str, Any]) -> bool:
    for io in strat.get("international_orgs") or []:
        name = str(io.get("name") or "")
        if ("霍迪诺肖尼" in name) or ("Haudenosaunee" in name) or ("Confederation" in name):
            return True
    return False


def write_decade_report(
    decade_year: int,
    date: str,
    ov: dict[str, Any],
    locs: list[dict[str, Any]],
    strat: dict[str, Any],
    avg_sat: float,
    avg_tgt: float,
    checkpoint_save: str,
) -> dict[str, Any]:
    recent_dec: list[dict[str, Any]] = []
    if BRAIN_DECISION_LOG.exists():
        lines = BRAIN_DECISION_LOG.read_text(encoding="utf-8", errors="replace").splitlines()
        for ln in lines[-5:]:
            try:
                recent_dec.append(json.loads(ln))
            except Exception:
                pass
    report = {
        "decade_year": decade_year,
        "date": date,
        "phase": "AI_DRIVEN",
        "locs": ov.get("owned_locations", len(locs)),
        "pop": ov.get("pop"),
        "gold": ov.get("gold"),
        "income": ov.get("income"),
        "est_trade_tax": ov.get("est_trade_tax"),
        "stab": ov.get("stability"),
        "coh": ov.get("tribal_cohesion"),
        "est_sat": round(avg_sat, 4),
        "est_tgt": round(avg_tgt, 4),
        "levy": ov.get("levy_power"),
        "army": ov.get("army_size"),
        "capital_tag": ov.get("capital_tag"),
        "capital_rank": ov.get("capital_rank"),
        "capital_dev": ov.get("capital_dev"),
        "gov_type": ov.get("gov_type"),
        "legitimacy": ov.get("legitimacy"),
        "research": ov.get("research_name"),
        "cabinet": [
            {"character": c.get("character"), "action": c.get("action"), "skill": c.get("skill")}
            for c in (ov.get("cabinet") or [])
        ],
        "charters": len(ov.get("colonial_charters") or []),
        "wars": strat.get("wars") or ov.get("active_wars") or [],
        "neighbors": [
            {
                "tag": n.get("tag"),
                "locs": n.get("owned_locations"),
                "pop": n.get("pop"),
                "gold": n.get("gold"),
                "levy": n.get("levy_power"),
            }
            for n in (strat.get("neighbor_countries") or [])
        ],
        "recent_decisions_tail": [
            {
                "date": d.get("date"),
                "model": d.get("model"),
                "latency_ms": d.get("latency_ms"),
                "cost": d.get("cost"),
                "reasoning": d.get("reasoning"),
            }
            for d in recent_dec
        ],
        "checkpoint_save": checkpoint_save,
        "err_lines": error_log_lines(),
        "dbg_bytes": debug_log_bytes(),
    }
    DECADE_REPORT_PATH.parent.mkdir(parents=True, exist_ok=True)
    DECADE_REPORT_PATH.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return report


def discover_uncolonized_provs(locs: list[dict[str, Any]], tried_provs: set[str], max_scan: int = 12) -> list[str]:
    owned_provs = {str(l.get("prov_def_tag") or "") for l in locs if l.get("prov_def_tag")}
    water_topos = {"湖泊", "Lake", "海洋", "Ocean", "沿海", "Coastal", "内陆海"}
    found: list[str] = []
    seen: set[str] = set()
    for loc in locs[:max_scan]:
        lt = loc.get("tag", "")
        if not lt:
            continue
        dsc, ldet = api("GET", f"/api/v1/live/location/{lt}")
        if dsc != 200:
            continue
        for nl in ldet.get("neighbor_locations", []):
            pd = str(nl.get("prov_def_tag") or "").strip()
            if (
                nl.get("owner_tag", "") == ""
                and parse_num(nl.get("pop")) > 0
                and nl.get("topography", "") not in water_topos
                and pd
                and pd not in owned_provs
                and pd not in tried_provs
                and pd not in seen
            ):
                seen.add(pd)
                found.append(pd)
    return found


def _memory_path(tag: str) -> pathlib.Path:
    safe_tag = re.sub(r"[^A-Za-z0-9_]", "", str(tag or "EU5").upper()) or "EU5"
    return DATA_DIR / f"campaign_memory_{safe_tag}.json"


def load_campaign_memory(tag: str) -> dict[str, Any]:
    p = _memory_path(tag)
    if p.exists():
        try:
            data = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                data.setdefault("tag", tag.upper())
                data.setdefault("rolling_summary", "")
                data.setdefault("milestones", [])
                data.setdefault("history", [])
                return data
        except Exception:
            pass
    return {"tag": tag.upper(), "rolling_summary": "", "milestones": [], "history": []}


def save_campaign_memory(tag: str, mem: dict[str, Any]) -> None:
    p = _memory_path(tag)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(json.dumps(mem, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def migrate_campaign_memory(old_tag: str, new_tag: str, date_lbl: str = "") -> None:
    old_u = str(old_tag or "").strip().upper()
    new_u = str(new_tag or "").strip().upper()
    if not old_u or not new_u or old_u == new_u:
        return
    old_p = _memory_path(old_u)
    if not old_p.exists():
        return
    old_mem = load_campaign_memory(old_u)
    marker = f"{date_lbl}: TAG_CHANGE:{old_u}->{new_u}" if date_lbl else f"TAG_CHANGE:{old_u}->{new_u}"
    new_p = _memory_path(new_u)
    if new_p.exists():
        new_mem = load_campaign_memory(new_u)
        if marker in new_mem.get("milestones", []):
            return
        if not old_mem.get("history") and new_mem.get("history"):
            return
        # The source is the active campaign and contains the latest FORM decision.
        merged_ms = list(dict.fromkeys((new_mem.get("milestones") or []) + (old_mem.get("milestones") or [])))
        active = old_mem.get("history") or []
        earlier = [entry for entry in (new_mem.get("history") or []) if entry not in active]
        merged_hist = (earlier + active)[-6:]
        summary = str(old_mem.get("rolling_summary") or new_mem.get("rolling_summary") or "")
    else:
        merged_ms = list(old_mem.get("milestones") or [])
        merged_hist = (old_mem.get("history") or [])[-6:]
        summary = str(old_mem.get("rolling_summary") or "")
    if marker not in merged_ms:
        merged_ms.append(marker)
    migrated = {
        "tag": new_u,
        "rolling_summary": summary,
        "milestones": merged_ms[-12:],
        "history": merged_hist,
    }
    save_campaign_memory(new_u, migrated)
    print(f"[MEMORY] Migrated campaign memory {old_u} -> {new_u} (history={len(merged_hist)}, milestones={len(migrated['milestones'])})", flush=True)


def _snapshot_state_brief(ov: dict[str, Any], strat: dict[str, Any]) -> dict[str, Any]:
    return {
        "gov": str(ov.get("gov_type") or ""),
        "locs": int(parse_num(ov.get("owned_locations"))),
        "pop": int(parse_num(ov.get("pop"))),
        "gold": round(parse_num(ov.get("gold")), 2),
        "stab": round(parse_num(ov.get("stability")), 1),
        "levy_sz": round(parse_num(ov.get("my_army_levy_size")), 1),
        "levy": round(parse_num(ov.get("levy_power")), 4),
        "wars": len(strat.get("wars") or ov.get("active_wars") or []),
    }


def _format_state_delta(before: dict[str, Any], after: dict[str, Any]) -> str:
    parts: list[str] = []
    for k, fmt in (("locs", "+d"), ("pop", "+d"), ("gold", "+.2f"), ("stab", "+.0f"), ("levy_sz", "+.0f"), ("wars", "+d")):
        if k in before and k in after:
            d = after[k] - before[k]
            if d != 0 or k in ("pop", "gold", "stab", "locs"):
                parts.append(f"{k}:{format(d, fmt)}")
    if before.get("gov") and after.get("gov") and before["gov"] != after["gov"]:
        parts.append(f"gov:{before['gov']}->{after['gov']}")
    return ", ".join(parts)


def compact_event(name: str, payload: dict[str, Any]) -> dict[str, Any]:
    # Only game facts go to the model. Do not forward arbitrary nested data.
    allowed = ("year", "tag", "country", "target", "attacker", "defender", "location",
               "province", "owner", "old_owner", "new_owner", "ruler", "event_id",
               "title", "event_key", "name", "window", "option", "result", "subject", "reason")
    entry = {
        "event": name[:80],
        "date": str(payload.get("date") or "")[:60],
        "payload": {
            key: value[:128] if isinstance(value, str) else value
            for key in allowed
            if isinstance(value := payload.get(key), (str, int, float, bool))
        },
    }
    if name == "dialog_opened":
        entry["payload"]["options"] = dialog_options(payload)
    return entry


def build_brain_context(
    trigger_event: str,
    directive: dict[str, Any],
    ov: dict[str, Any],
    locs: list[dict[str, Any]],
    strat: dict[str, Any],
    uncol_provs: list[str],
    road_cands: list[str],
    recent_actions: list[str],
    state_building: dict[str, Any],
    context_summary: dict[str, Any] | None = None,
    previous_decisions_context: list[dict[str, Any]] | None = None,
    recent_events: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    return {
        "trigger_event": trigger_event,
        "recent_events": (recent_events or [])[-12:],
        "dialog": ov.get("dialog") or strat.get("dialog"),
        "pending_events": ov.get("pending_events") or strat.get("pending_events") or [],
        "available_actions": ov.get("available_actions") or strat.get("available_actions") or [],
        "state_building": state_building,
        "context_summary": context_summary or {},
        "previous_decisions_context": (previous_decisions_context or [])[-6:],
        "directive": {
            "focus": directive.get("focus"),
            "target_country": directive.get("target_country"),
            "auto_war": directive.get("auto_war", True),
            "auto_colonize": directive.get("auto_colonize", True),
            "experimental_actions": directive.get("experimental_actions") is True,
        },
        "overview": {
            "tag": ov.get("tag"),
            "date": ov.get("date"),
            "is_showing_dialog": ov.get("is_showing_dialog"),
            "is_paused": ov.get("is_paused"),
            "is_paused_by_game": ov.get("is_paused_by_game"),
            "is_paused_by_player": ov.get("is_paused_by_player"),
            "gold": ov.get("gold"),
            "income": ov.get("income"),
            "est_trade_tax": ov.get("est_trade_tax"),
            "stab": ov.get("stability"),
            "coh": ov.get("tribal_cohesion"),
            "pop": ov.get("pop"),
            "locs": ov.get("owned_locations"),
            "levy_power": ov.get("levy_power"),
            "army_size": ov.get("army_size"),
            "navy_size": ov.get("navy_size"),
            "manpower": ov.get("manpower"),
            "max_manpower": ov.get("max_manpower"),
            "war_exhaustion": ov.get("war_exhaustion"),
            "inflation": ov.get("inflation"),
            "prestige": ov.get("prestige"),
            "active_disasters": ov.get("active_disasters") or strat.get("active_disasters") or [],
            "active_constructions": ov.get("active_constructions") or strat.get("active_constructions") or [],
            "my_army_levy_size": ov.get("my_army_levy_size"),
            "my_defensive_alliance_strength": ov.get("my_defensive_alliance_strength"),
            "diplomats": ov.get("diplomats"),
            "capital_tag": ov.get("capital_tag"),
            "capital_rank": ov.get("capital_rank"),
            "gov_type": ov.get("gov_type"),
            "legitimacy": ov.get("legitimacy"),
            "societal_values": ov.get("societal_values") or {},
            "can_reform_monarchy": ov.get("can_reform_monarchy"),
            "can_form_iro": ov.get("can_form_iro"),
            "research_name": ov.get("research_name"),
            "cabinet": ov.get("cabinet") or [],
            "estates": ov.get("estates") or [],
            "colonial_charters": ov.get("colonial_charters") or [],
            "active_wars": strat.get("wars") or ov.get("active_wars") or [],
        },
        "owned_locations": [
            {
                "tag": l.get("tag"),
                "pop": l.get("pop"),
                "dev": l.get("dev"),
                "control": l.get("control"),
                "raw_material": l.get("raw_material"),
                "rank": l.get("rank"),
            }
            for l in locs[:15]
        ],
        "uncolonized_neighbor_provinces": uncol_provs,
        "owned_road_candidates": road_cands,
        "neighbor_countries": strat.get("neighbor_countries") or [],
        "recent_actions": recent_actions[-10:],
    }


def execute_brain_action(
    act: dict[str, Any],
    ov: dict[str, Any],
    year: int,
    tried_provs: set[str],
    built_roads: set[tuple[str, str]],
    cb_targets: set[str],
    spy_count: dict[str, int],
    state_flags: dict[str, Any],
) -> tuple[str | None, str]:
    """Execute one model-chosen action. Returns (action_label, milestone_save_name)."""
    t = str(act.get("type") or "")
    if t == "assign_cabinet":
        cabinet = ov.get("cabinet") or []
        all_occupied = bool(cabinet) and all(bool(slot.get("action")) for slot in cabinet)
        has_stab = any(("稳定" in str(slot.get("action") or "")) or ("Stabilize" in str(slot.get("action") or "")) for slot in cabinet)
        has_strengthen = any(("强化政府" in str(slot.get("action") or "")) or ("Strengthen" in str(slot.get("action") or "")) for slot in cabinet)
        aid = str(act.get("action_id") or "")
        if aid == "stabilize_country" and all_occupied and not has_stab:
            res = force_cabinet_action("stabilize_country", "Model chose stabilize_country on occupied cabinet")
            return f"cab:force_stabilize={res.get('status')}", ""
        if aid == "strengthen_government" and all_occupied and not has_strengthen:
            res = force_cabinet_action("strengthen_government", "Model chose strengthen_government on occupied cabinet")
            return f"cab:force_strengthen_government={res.get('status')}", ""
        res = submit_action("cabinet", act, "Model cabinet action")
        return f"cab:{aid}={res.get('status')}", ""

    if t == "reform_to_monarchy":
        gov = str(ov.get("gov_type") or "")
        eb = error_log_lines()
        sv_script = (
            "if = { limit = { government_type = government_type:tribe at_war = no "
            "has_any_active_disaster = no is_during_bankruptcy = no "
            "societal_value:aristocracy_vs_plutocracy < -25 "
            "societal_value:centralization_vs_decentralization < 0 "
            "government_power > 80 stability > 0 NOT = { exists = union } } "
            "change_government_type = government_type:monarchy "
            "add_estate_satisfaction = { type = estate_type:nobles_estate value = estate_satisfaction_extreme_bonus } }"
        )
        res = submit_action("laws", {"type": "run_effect", "script": sv_script}, "Model reform_to_monarchy")
        ed = error_log_lines() - eb
        milestone = ""
        if res.get("status") == "executed_acked" and ed <= 10:
            osc, new_ov = api("GET", "/api/v1/live/overview")
            if osc == 200:
                new_gov = str(new_ov.get("gov_type") or "")
                new_tag = str(new_ov.get("tag") or "eu5").lower()
                if gov in ("部落", "Tribe", "tribe") and new_gov and new_gov not in ("部落", "Tribe", "tribe"):
                    milestone = f"eu5_{new_tag}_monarchy_{year}"
                    return f"FLIP_GOV:{gov}->{new_gov}", milestone
        return f"reform_monarchy:{res.get('status')}(+{ed}e)", ""

    if t == "construct_building":
        eb = error_log_lines()
        res = submit_action("buildings", act, f"Model build {act.get('building_type')} in {act.get('location')}")
        ed = error_log_lines() - eb
        return f"build:{act.get('location')}/{act.get('building_type')}({res.get('status')},+{ed}e)", ""

    if t == "add_reform":
        eb = error_log_lines()
        res = submit_action("laws", act, f"Model reform {act.get('reform_id')}")
        ed = error_log_lines() - eb
        return f"reform:{act.get('reform_id')}({res.get('status')},+{ed}e)", ""

    if t == "grant_estate_privilege":
        eb = error_log_lines()
        res = submit_action("estates", act, f"Model privilege {act.get('privilege_id')}")
        ed = error_log_lines() - eb
        return f"priv:{act.get('privilege_id')}({res.get('status')},+{ed}e)", ""

    if t == "enact_policy":
        eb = error_log_lines()
        res = submit_action("laws", act, f"Model policy {act.get('policy_id')}")
        ed = error_log_lines() - eb
        return f"policy:{act.get('policy_id')}({res.get('status')},+{ed}e)", ""

    if t == "create_relation":
        eb = error_log_lines()
        res = submit_action("diplomacy", act, f"Model relation {act.get('relation_type')} with {act.get('target')}")
        ed = error_log_lines() - eb
        return f"rel:{act.get('target')}/{act.get('relation_type')}({res.get('status')},+{ed}e)", ""

    if t == "create_market":
        eb = error_log_lines()
        res = submit_action("economy", act, f"Model create market in {act.get('location')}")
        ed = error_log_lines() - eb
        return f"market:{act.get('location')}({res.get('status')},+{ed}e)", ""

    if t == "white_peace":
        eb = error_log_lines()
        res = submit_action("military", act, f"Model white peace with {act.get('target')}")
        ed = error_log_lines() - eb
        return f"wpeace:{act.get('target')}({res.get('status')},+{ed}e)", ""

    if t in ("form_country", "form_iroquois"):
        fid = re.sub(r"[^A-Za-z0-9_]", "", str(act.get("formable") or "IRO_f"))
        if not fid:
            return None, ""
        old_tag = str(ov.get("tag") or "EU5").upper()
        eb = error_log_lines()
        form_script = f"if = {{ limit = {{ can_form = formable_country:{fid} }} form_country = formable_country:{fid} }}"
        res = submit_action("script", {"type": "run_effect", "script": form_script}, f"Model form_country {fid}")
        ed = error_log_lines() - eb
        milestone = ""
        if res.get("status") == "executed_acked" and ed <= 10:
            osc, new_ov = api("GET", "/api/v1/live/overview")
            if osc == 200:
                new_tag = str(new_ov.get("tag") or "").upper()
                if new_tag and new_tag != old_tag:
                    # consult_brain commits the FORM decision before migrating the window.
                    state_flags["formed_overview"] = new_ov
                    milestone = f"eu5_{new_tag.lower()}_formed_{year}"
                    return f"FORM_COUNTRY:{old_tag}->{new_tag}", milestone
        return f"form:{fid}({res.get('status')},+{ed}e)", ""

    if t == "take_estate_loan":
        res = submit_action("economy", act, "Model estate loan")
        return f"loan:{act.get('amount')}g({res.get('status')})", ""

    if t == "set_automated_system":
        res = submit_action("economy", act, "Model automated system")
        return f"auto:{act.get('system')}={act.get('activate')}({res.get('status')})", ""

    if t == "create_colonial_charter":
        pd = str(act.get("province_definition") or "")
        if not pd or pd in tried_provs:
            return None, ""
        eb = error_log_lines()
        res = submit_action("economy", act, f"Model colonize {pd}")
        ed = error_log_lines() - eb
        if res.get("status") == "executed_acked" and ed <= 2:
            tried_provs.add(pd)
            return f"charter:{pd}", ""
        return f"charter_skip:{pd}(+{ed}e)", ""

    if t == "construct_road":
        pair = (str(act.get("from") or ""), str(act.get("to") or ""))
        if pair in built_roads or (pair[1], pair[0]) in built_roads:
            return None, ""
        res = submit_action("economy", act, f"Model road {pair[0]}->{pair[1]}")
        built_roads.add(pair)
        return f"road:{pair[0]}->{pair[1]}({res.get('status')})", ""

    if t == "upgrade_location_rank":
        res = submit_action("economy", act, f"Model rank {act.get('rank')}")
        return f"rank:{act.get('location')}->{act.get('rank')}({res.get('status')})", ""

    if t == "add_spy_network":
        tgt = str(act.get("target") or "").upper()
        res = submit_action("diplomacy", act, f"Model spy {tgt}")
        if res.get("status") == "executed_acked":
            spy_count[tgt] = spy_count.get(tgt, 0) + 1
        return f"spy:{tgt}+10({res.get('status')})", ""

    if t == "add_casus_belli":
        tgt = str(act.get("target") or "").upper()
        res = submit_action("diplomacy", act, f"Model CB {tgt}")
        if res.get("status") == "executed_acked":
            cb_targets.add(tgt)
        return f"cb:{tgt}({res.get('status')})", ""

    if t == "add_rival":
        res = submit_action("diplomacy", act, f"Model rival {act.get('target')}")
        return f"rival:{act.get('target')}({res.get('status')})", ""

    if t == "arrange_royal_marriage":
        tgt_label = act.get("target") or "domestic"
        res = submit_action("diplomacy", act, f"Model royal marriage {tgt_label}")
        return f"marriage:{tgt_label}({res.get('status')})", ""

    if t == "declare_war":
        tgt = str(act.get("target") or "").upper()
        res = submit_action("military", act, f"Model war vs {tgt}")
        if res.get("status") == "executed_acked":
            submit_action("military", {"type": "raise_all_levies", "unit_type": "army"}, f"Raise levies vs {tgt}")
            return f"war:{tgt}+levy", ""
        return f"war:{tgt}({res.get('status')})", ""

    if t == "raise_all_levies":
        res = submit_action("military", act, "Model raise levies")
        return f"levy:{res.get('status')}", ""

    if t == "peace_suggest_and_send":
        return "peace_skipped(use_white_peace)", ""

    if t == "change_societal_value":
        res = submit_action("laws", act, "Model societal value")
        if res.get("status") == "executed_acked":
            vt = str(act.get("value_type") or "")
            if vt == "aristocracy_vs_plutocracy":
                state_flags["aristo_pushes"] = int(state_flags.get("aristo_pushes") or 0) + 1
            elif vt == "centralization_vs_decentralization":
                state_flags["centr_pushes"] = int(state_flags.get("centr_pushes") or 0) + 1
        return f"sv:{act.get('value_type')}({res.get('status')})", ""

    return None, ""


def apply_model_toggles(toggles: dict[str, Any], state_flags: dict[str, Any]) -> list[str]:
    acts: list[str] = []
    def set_systems(systems: list[str], activate: bool) -> bool:
        for name in systems:
            result = submit_action("economy", {"type": "set_automated_system", "system": name,
                                               "activate": activate}, f"Model {name}={activate}")
            if result.get("status") != "executed_acked":
                acts.append(f"toggle_failed:{name}={result.get('status')}")
                return False
        return True

    if "save_treasury" in toggles:
        want_save = bool(toggles["save_treasury"])
        if want_save != state_flags.get("cash_saver_on"):
            if set_systems(CASH_DRAIN_SYSTEMS if want_save else SAFE_SURPLUS_SYSTEMS, not want_save):
                state_flags["cash_saver_on"] = want_save
                acts.append(f"toggle:save_treasury={want_save}")
            else:
                state_flags["cash_saver_on"] = None
    if "enable_expansion_automation" in toggles:
        want_exp = bool(toggles["enable_expansion_automation"])
        if want_exp != state_flags.get("expansion_auto_on"):
            if set_systems(EXPANSION_SYSTEMS, want_exp):
                state_flags["expansion_auto_on"] = want_exp
                acts.append(f"toggle:expansion_auto={want_exp}")
            else:
                state_flags["expansion_auto_on"] = None
    return acts


def sync_native_directives(directive: dict[str, Any], state_flags: dict[str, Any]) -> None:
    """Disable previously enabled native automation when the player opts out."""
    for option, systems in (("auto_war", ("diplomacy",)), ("auto_colonize", ("colonies", "exploration"))):
        enabled = bool(directive.get(option, True))
        if state_flags.get(option) == enabled:
            continue
        if not enabled:
            for system in systems:
                result = submit_action("economy", {"type": "set_automated_system", "system": system, "activate": False}, f"Disable per {option}")
                if result.get("status") != "executed_acked":
                    raise ReactorHalt(f"Cannot disable {system} per {option}")
        if option == "auto_colonize":
            state_flags["expansion_auto_on"] = None
        state_flags[option] = enabled


@contextmanager
def automation_policy(pause_on_exit: bool, stopping: threading.Event):
    orig_code, orig_pol = api("GET", "/api/v1/policy")
    if orig_code != 200 or not orig_pol.get("level"):
        raise RuntimeError(f"eu5-api unreachable: {orig_pol}")
    p3 = dict(orig_pol, level="l3_full_auto", confirm_high_risk=False)
    try:
        code, active = api("PUT", "/api/v1/policy", p3)
        if code != 200 or active != p3:
            raise ReactorHalt(f"Policy change failed (HTTP {code})")
        completed = False
        try:
            yield
            completed = True
        finally:
            stopping.set()
            if pause_on_exit or not completed:
                submit_action("script", {"type": "set_auto_event", "enabled": False}, "Disable auto-resume on exit")
                submit_action("time", {"type": "control_time", "pause": True}, "Pause on reactor exit")
    finally:
        code, restored = api("PUT", "/api/v1/policy", orig_pol)
        if code != 200 or restored != orig_pol:
            raise ReactorHalt(f"Could not restore original policy (HTTP {code})")
        print(f"[REACTOR] Restored original policy {orig_pol['level']}", flush=True)


def run_reactor(
    mode: str,
    max_months: int,
    save_every: int,
    max_err_delta: int,
    pause_on_exit: bool,
    heartbeat_sec: float,
    brain: str,
    gemini_model: str,
    brain_every_months: int,
    native_setup: bool = True,
) -> int:
    initial = load_directive()
    if initial.get("stop") or initial.get("pause"):
        print("[REACTOR] Start suppressed by player directive", flush=True)
        return EXIT_HALTED
    auto_resume = brain != "local"
    last_err = error_log_lines()
    monthly_count = 0
    last_save_year = 0
    last_reported_decade = 0
    last_checkpoint_save = ""
    tried_provs: set[str] = set()
    built_roads: set[tuple[str, str]] = set()
    spy_count: dict[str, int] = {}
    cb_targets: set[str] = set()
    state_flags: dict[str, Any] = {
        "cash_saver_on": None,
        "expansion_auto_on": None,
        "aristo_pushes": 0,
        "centr_pushes": 0,
        "last_active_tag": "",
    }
    recent_actions: list[str] = []
    recent_events: deque[dict[str, Any]] = deque(maxlen=12)
    cached_ov: dict[str, Any] = {}
    cached_locs: list[dict[str, Any]] = []
    cached_strat: dict[str, Any] = {}
    wake_reason: str | None = None
    wake_payload: dict[str, Any] = {}
    t_start = time.time()

    brain_label = gemini_model if brain == "gemini" else brain
    print(
        f"[REACTOR START] mode={mode} "
        f"brain={brain_label} brain_every={brain_every_months}m heartbeat={heartbeat_sec:.0f}s save_every={save_every}y "
        f"err={last_err} dbg={debug_log_bytes()}B",
        flush=True,
    )

    hb_lock = threading.Lock()
    stopping = threading.Event()
    hb_state: dict[str, Any] = {
        "last_evt_ts": time.monotonic(),
        "paused_by_directive": False,
        "in_cycle": False,
        "stall_payload": None,
        "resp": None,
        "unpause_attempts": 0,
        "non_ingame_streak": 0,
    }

    def heartbeat_loop() -> None:
        def abort_stream(payload: dict[str, Any]) -> None:
            with hb_lock:
                hb_state["stall_payload"] = payload
                r = hb_state["resp"]
            if r is not None:
                try:
                    raw = getattr(getattr(r, "fp", None), "raw", None)
                    sock = getattr(raw, "_sock", None)
                    if sock is not None:
                        sock.shutdown(socket.SHUT_RDWR)
                except Exception:
                    pass
                try:
                    r.close()
                except Exception:
                    pass

        while not stopping.wait(0.5):
            directive = load_directive()
            if directive.get("stop"):
                abort_stream({"reason": "DIRECTIVE_STOP"})
                return
            with hb_lock:
                if hb_state["in_cycle"]:
                    continue
                paused = bool(directive.get("pause"))
                changed = paused != hb_state["paused_by_directive"]
                hb_state["paused_by_directive"] = paused
                silence = time.monotonic() - hb_state["last_evt_ts"]
            if changed:
                if paused:
                    submit_action("script", {"type": "set_auto_event", "enabled": False}, "Disable auto-resume during directive pause")
                    submit_action("time", {"type": "control_time", "pause": True}, "Pause per directive")
                    if mode == "watch":
                        abort_stream({"reason": "DIRECTIVE_PAUSE"})
                        return
                else:
                    if auto_resume:
                        submit_action("script", {"type": "set_auto_event", "enabled": True}, "Restore auto-resume")
                    # Check the current dialog and game status before unpausing below.
            if paused or (not changed and silence < heartbeat_sec):
                continue
            sc_h, st_h = api("GET", "/api/v1/game/status", timeout=12.0)
            ov_h = (st_h.get("overview") or {}) if sc_h == 200 else {}
            running_h = bool(st_h.get("eu5_running", False)) if sc_h == 200 else False
            phase_h = str(st_h.get("phase") or "unknown") if sc_h == 200 else f"http_{sc_h}"
            is_paused_h = str(ov_h.get("is_paused") or "")
            is_dialog_h = str(ov_h.get("is_showing_dialog") or "")
            if not running_h:
                abort_stream({
                    "silence_s": round(silence, 1),
                    "eu5_running": running_h,
                    "phase": phase_h,
                    "is_paused": is_paused_h,
                    "is_showing_dialog": is_dialog_h,
                    "date": ov_h.get("date"),
                    "err": error_log_lines(),
                })
                return
            if phase_h != "in_game":
                with hb_lock:
                    hb_state["non_ingame_streak"] += 1
                    streak = hb_state["non_ingame_streak"]
                if streak < 3:
                    print(f"[HEARTBEAT] Transient phase={phase_h} (streak {streak}/3), retrying", flush=True)
                    continue
                abort_stream({
                    "silence_s": round(silence, 1),
                    "eu5_running": running_h,
                    "phase": phase_h,
                    "is_paused": is_paused_h,
                    "is_showing_dialog": is_dialog_h,
                    "date": ov_h.get("date"),
                    "err": error_log_lines(),
                })
                return
            with hb_lock:
                hb_state["non_ingame_streak"] = 0
                if stopping.is_set() or hb_state["in_cycle"] or hb_state["paused_by_directive"]:
                    continue
                attempts = hb_state["unpause_attempts"]
            try:
                if dialogs:
                    dialogs.check(ov_h)
            except ReactorHalt as exc:
                abort_stream({"reason": str(exc), "safety_stop": True, "tag": ov_h.get("tag"), "date": ov_h.get("date")})
                return
            if is_game_over_overview(ov_h):
                abort_stream({
                    "reason": "GAME_OVER",
                    "tag": ov_h.get("tag"),
                    "date": ov_h.get("date"),
                    "owned_locations": ov_h.get("owned_locations"),
                    "pop": ov_h.get("pop"),
                    "err": error_log_lines(),
                })
                return
            if directive.get("pause"):
                continue
            if is_paused_h == "1":
                if attempts < 5:
                    with hb_lock:
                        hb_state["unpause_attempts"] += 1
                        attempts = hb_state["unpause_attempts"]
                    if auto_resume:
                        api("POST", "/api/v1/dialog/select", {"target": "message", "option": "accept"}, timeout=8.0)
                        time.sleep(0.4)
                        api("POST", "/api/v1/dialog/select", {"target": "event", "option": "default"}, timeout=8.0)
                        time.sleep(0.4)
                    with hb_lock:
                        if stopping.is_set() or hb_state["in_cycle"]:
                            continue
                    submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, "Heartbeat auto-dismiss & unpause")
                    print(
                        f"[HEARTBEAT] Silence {silence:.0f}s (paused, dialog={is_dialog_h}, attempt={attempts}/5) -> requested resume",
                        flush=True,
                    )
                    continue
                abort_stream({
                    "silence_s": round(silence, 1),
                    "eu5_running": running_h,
                    "phase": phase_h,
                    "is_paused": is_paused_h,
                    "is_showing_dialog": is_dialog_h,
                    "date": ov_h.get("date"),
                    "err": error_log_lines(),
                })
                return
            if silence >= max(heartbeat_sec * 4, 45.0):
                abort_stream({
                    "silence_s": round(silence, 1),
                    "eu5_running": running_h,
                    "phase": phase_h,
                    "is_paused": is_paused_h,
                    "is_showing_dialog": is_dialog_h,
                    "date": ov_h.get("date"),
                    "err": error_log_lines(),
                })
                return

    def refresh_overview_bundle(need_strat: bool = False, opened: dict[str, Any] | None = None) -> None:
        nonlocal cached_ov, cached_locs, cached_strat
        osc, ov = api("GET", "/api/v1/live/overview")
        if osc == 200:
            cached_ov = ov
        if dialogs:
            dialogs.check(cached_ov, opened)
        if brain == "local" and osc != 200:
            raise ReactorHalt("Cannot refresh game state")
        if need_strat:
            lsc, ldata = api("GET", "/api/v1/live/locations?limit=20")
            if lsc == 200:
                cached_locs = ldata.get("locations") or []
            ssc, sdata = api("GET", "/api/v1/live/strategic")
            if ssc == 200:
                cached_strat = sdata
            elif brain == "local":
                raise ReactorHalt("Cannot refresh strategic state")

    def consult_brain(trigger_event: str, directive: dict[str, Any], year: int) -> tuple[list[str], str]:
        nonlocal cached_ov
        if brain == "off":
            return [], ""
        refresh_overview_bundle(need_strat=True)
        if dialogs:
            dialogs.check(cached_ov)
        uncol = discover_uncolonized_provs(cached_locs, tried_provs, max_scan=12) if brain == "gemini" else []
        road_cands: list[str] = []
        cap_tag = str(cached_ov.get("capital_tag") or "")
        my_tag = str(cached_ov.get("tag") or "EU5").upper()
        prev_tag = str(state_flags.get("last_active_tag") or "").upper()
        if prev_tag and my_tag and my_tag != "EU5" and prev_tag != my_tag:
            migrate_campaign_memory(prev_tag, my_tag, str(cached_ov.get("date") or ""))
        if my_tag and my_tag != "EU5":
            state_flags["last_active_tag"] = my_tag
        if brain == "gemini" and cap_tag:
            dsc, ldet = api("GET", f"/api/v1/live/location/{cap_tag}")
            if dsc == 200:
                for nl in ldet.get("neighbor_locations", []):
                    nt = str(nl.get("tag") or "")
                    if nl.get("owner_tag") == my_tag and nt and (cap_tag, nt) not in built_roads and (nt, cap_tag) not in built_roads:
                        road_cands.append(nt)
        sb_summary = {
            "aristo_pushes": int(state_flags.get("aristo_pushes") or 0),
            "centr_pushes": int(state_flags.get("centr_pushes") or 0),
            "in_confederation": is_in_confederation(cached_strat),
            "cash_saver_on": state_flags.get("cash_saver_on"),
            "expansion_auto_on": state_flags.get("expansion_auto_on"),
        }
        mem = load_campaign_memory(my_tag)
        cur_snap = _snapshot_state_brief(cached_ov, cached_strat)
        hist: list[dict[str, Any]] = mem.get("history") or []
        if hist and not hist[-1].get("observed_delta"):
            prev_sb = hist[-1].get("state_before") or {}
            hist[-1]["observed_delta"] = _format_state_delta(prev_sb, cur_snap)
        nbrs = cached_strat.get("neighbor_countries") or []
        campaign_facts = {
            "active_truces": [str(n.get("tag") or "") for n in nbrs if parse_num(n.get("has_truce")) >= 1.0 and n.get("tag")],
            "active_allies": [str(n.get("tag") or "") for n in nbrs if parse_num(n.get("is_ally")) >= 1.0 and n.get("tag")],
            "active_wars_with": [str(n.get("tag") or "") for n in nbrs if parse_num(n.get("at_war")) >= 1.0 and n.get("tag")],
            "milestones": (mem.get("milestones") or [])[-8:],
            "trend_since_earliest_in_window": _format_state_delta(hist[0].get("state_before") or {}, cur_snap) if hist else "",
        }
        ctx_summary = {
            "rolling_summary": str(mem.get("rolling_summary") or ""),
            "campaign_facts": campaign_facts,
        }
        ctx = build_brain_context(
            trigger_event, directive, cached_ov, cached_locs, cached_strat,
            uncol, road_cands, recent_actions, sb_summary,
            context_summary=ctx_summary,
            previous_decisions_context=hist[-6:],
            recent_events=list(recent_events),
        )
        try:
            if brain == "local":
                from eu5_local_brain import decide_local
                dec = decide_local(ctx)
                if dec.get("abstention") == "dialog":
                    dialogs.check({**cached_ov, "dialog": ctx["dialog"], "pending_events": ctx["pending_events"]})
            else:
                from eu5_gemini_brain import decide_with_gemini
                dec = decide_with_gemini(ctx, model=gemini_model, timeout=15.0)
            directive = load_directive()
            if directive.get("stop"):
                raise ReactorHalt("DIRECTIVE_STOP")
            if directive.get("pause"):
                return [], ""
            sync_native_directives(directive, state_flags)
            exec_acts: list[str] = []
            exec_acts.extend(apply_model_toggles(dec.get("toggles") or {}, state_flags))
            milestone = ""
            for a in dec.get("actions") or []:
                if blocked_by_directive(a, directive):
                    exec_acts.append(f"blocked_by_directive:{a.get('type')}")
                    continue
                res_lbl, ms = execute_brain_action(
                    a, cached_ov, year, tried_provs, built_roads, cb_targets, spy_count, state_flags,
                )
                if res_lbl:
                    exec_acts.append(res_lbl)
                if ms:
                    milestone = ms
                if state_flags.get("formed_overview"):
                    break  # Subsequent proposals were made for the old country.
            upd_sum = str(dec.get("updated_context_summary") or "").strip()
            if upd_sum:
                mem["rolling_summary"] = upd_sum[:480]
            date_lbl = str(cached_ov.get("date") or "")
            for lbl in exec_acts:
                if any(lbl.startswith(pfx) for pfx in ("FLIP_GOV:", "FORM_COUNTRY:", "war:", "wpeace:", "charter:")):
                    mem.setdefault("milestones", []).append(f"{date_lbl}: {lbl}")
            mem["milestones"] = (mem.get("milestones") or [])[-12:]
            hist.append({
                "date": date_lbl,
                "event": trigger_event,
                "state_before": cur_snap,
                "chosen_actions": exec_acts,
                "reasoning": str(dec.get("reasoning") or "")[:200],
                "observed_delta": "",
            })
            mem["history"] = hist[-6:]
            save_campaign_memory(my_tag, mem)
            formed = state_flags.pop("formed_overview", None)
            if formed:
                new_tag = str(formed["tag"]).upper()
                migrate_campaign_memory(my_tag, new_tag, str(formed.get("date") or date_lbl))
                state_flags["last_active_tag"] = new_tag
                cached_ov = formed
            print(
                f"[DECISION | {dec.get('model', brain_label)} | {dec.get('latency_ms', 0)}ms | ${dec.get('cost', 0.0):.5f} | {trigger_event}] "
                f"{dec.get('reasoning', '')} -> {exec_acts}",
                flush=True,
            )
            recent_actions.extend(exec_acts)
            return exec_acts, milestone
        except ReactorHalt:
            raise
        except Exception as e:
            if brain == "local":
                raise ReactorHalt(f"Local decision failed: {e}") from e
            print(f"[BRAIN ERROR] {trigger_event}: {e}", flush=True)
            return [], ""

    paused_for_decision = False

    def finish_decision() -> None:
        if not paused_for_decision:
            return
        dialogs.check(cached_ov)
        if pause_on_exit and wake_reason is not None:
            return
        result = submit_action("time", {"type": "control_time", "pause": False, "speed": 5},
                               "Resume after local decision")
        if result.get("status") != "executed_acked":
            raise ReactorHalt("Could not resume after decision")

    def save_checkpoint(name: str, reason: str, acts: list[str]) -> bool:
        nonlocal last_err, last_checkpoint_save
        result, delta = pause_and_save(name, reason, auto_resume=auto_resume)
        filename = confirmed_snapshot(result)
        if filename:
            last_checkpoint_save = filename
            acts.append(f"save:{filename}(+{delta}e)")
            if delta <= 30:
                last_err = error_log_lines()
            print(f"[SAVE] {reason} -> {filename} (+{delta}e)", flush=True)
        else:
            acts.append(f"save_failed:{name}({result.get('status')})")
            print(f"[SAVE FAILED] {reason} status={result.get('status')}", flush=True)
        if dialogs:
            refresh_overview_bundle()
        if not paused_for_decision:
            submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, f"Resume after {reason}")
        return bool(filename)

    def check_startup() -> None:
        directive = load_directive()
        if directive.get("stop") or directive.get("pause"):
            raise ReactorHalt("Player interrupted startup")

    try:
        # The DB cursor covers the gap before SSE subscription, and lets a dialog
        # preempt speed changes even while other notifications remain queued.
        dialogs = DialogCursor() if brain == "local" else None
        req = urllib.request.Request(BASE + "/api/v1/stream", headers={"Accept": "text/event-stream"})
        with urllib.request.urlopen(req, timeout=heartbeat_sec + 5.0) as resp, automation_policy(pause_on_exit, stopping):
            check_startup()
            setup = submit_action("script", {"type": "set_auto_event", "enabled": auto_resume}, "Configure automatic dialog handling")
            if dialogs:
                if setup.get("status") != "executed_acked":
                    raise ReactorHalt("Cannot confirm automatic dialog handling is off")
                # An already visible event may predate both subscriptions. EU5 can
                # report is_showing_dialog=0 even for a blocking event window.
                code, scan = api("POST", "/api/v1/dialog/rescan")
                if code != 200 or scan.get("ok") is not True:
                    raise ReactorHalt("Cannot rescan dialogs. Check the server and bridge versions.")
                refresh_overview_bundle()
                if is_game_over_overview(cached_ov):
                    raise ReactorHalt("GAME_OVER")
                (DATA_DIR / "pending_dialog.json").unlink(missing_ok=True)
            check_startup()
            sync_native_directives(load_directive(), state_flags)
            for sys_name in (CORE_SYSTEMS if native_setup else ()):
                check_startup()
                submit_action("economy", {"type": "set_automated_system", "system": sys_name, "activate": True}, f"Enable core {sys_name}")
                if dialogs:
                    dialogs.check(cached_ov)
            check_startup()
            if dialogs:
                refresh_overview_bundle()
                if is_game_over_overview(cached_ov):
                    raise ReactorHalt("GAME_OVER")
            check_startup()
            with hb_lock:
                hb_state["resp"] = resp
                hb_state["last_evt_ts"] = time.monotonic()
            submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, "Start Speed 5 daemon")
            threading.Thread(target=heartbeat_loop, name="eu5-heartbeat", daemon=True).start()
            print(f"[REACTOR] SSE connected (brain={brain_label}, heartbeat={heartbeat_sec:.0f}s)...", flush=True)

            while not stopping.is_set():
                with hb_lock:
                    stall = hb_state["stall_payload"]
                if stall is not None:
                    wake_reason = str(stall.get("reason") or "HEARTBEAT_STALL")
                    wake_payload = stall
                    print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                    break
                try:
                    raw_line = resp.readline()
                except (TimeoutError, socket.timeout):
                    with hb_lock:
                        stall = hb_state["stall_payload"]
                    if stall is not None:
                        wake_reason = str(stall.get("reason") or "HEARTBEAT_STALL")
                        wake_payload = stall
                        print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                        break
                    continue
                except Exception:
                    with hb_lock:
                        stall = hb_state["stall_payload"]
                    if stall is not None:
                        wake_reason = str(stall.get("reason") or "HEARTBEAT_STALL")
                        wake_payload = stall
                        print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                        break
                    break
                if not raw_line:
                    with hb_lock:
                        stall = hb_state["stall_payload"]
                    if stall is not None:
                        wake_reason = str(stall.get("reason") or "HEARTBEAT_STALL")
                        wake_payload = stall
                        print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                        break
                    break
                line = raw_line.decode("utf-8", errors="replace").strip()
                if not line.startswith("data:"):
                    continue
                json_part = line[5:].strip()
                if not json_part:
                    continue
                try:
                    bus_ev = json.loads(json_part)
                except Exception:
                    continue
                if bus_ev.get("type") != "bridge_telemetry":
                    continue

                with hb_lock:
                    hb_state["last_evt_ts"] = time.monotonic()
                    hb_state["unpause_attempts"] = 0
                    hb_state["non_ingame_streak"] = 0
                    hb_state["in_cycle"] = True

                paused_for_decision = False
                event_logged = False
                try:
                    ev_name = str(bus_ev.get("event") or "")
                    p = bus_ev.get("payload") or {}
                    date = str(p.get("date") or "")
                    if ev_name and ev_name != "monthly_pulse":
                        recent_events.append(compact_event(ev_name, p))
                    if ev_name == "dialog_opened":
                        if brain == "local":
                            # The GUI event can arrive before IsShowingDialog changes.
                            refresh_overview_bundle(opened=p)
                        append_event_log(recent_events[-1])
                    year = int(p.get("year") or 0) if str(p.get("year") or "").isdigit() else 0
                    if year == 0:
                        m = re.search(r"(\d+)\s*年", date)
                        if m:
                            year = int(m.group(1))
                    if last_save_year == 0 and year > 0:
                        last_save_year = year

                    err_now = error_log_lines()
                    err_delta = err_now - last_err
                    last_err = err_now
                    acts: list[str] = []

                    if err_delta > max_err_delta:
                        submit_action("time", {"type": "control_time", "pause": True}, "Safety pause on error.log spike")
                        wake_reason = "ERROR_SPIKE"
                        wake_payload = {"event": ev_name, "date": date, "err_delta": err_delta, "err_now": err_now}
                        print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                        break

                    directive = load_directive()
                    if directive.get("stop"):
                        wake_reason = "DIRECTIVE_STOP"
                        wake_payload = {"date": date}
                        print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                        break

                    if directive.get("pause"):
                        with hb_lock:
                            was_paused = hb_state["paused_by_directive"]
                            hb_state["paused_by_directive"] = True
                        if not was_paused:
                            submit_action("script", {"type": "set_auto_event", "enabled": False}, "Disable auto-resume during directive pause")
                            submit_action("time", {"type": "control_time", "pause": True}, "Pause per directive")
                            print(f"[DIRECTIVE] Paused at {date}", flush=True)
                        if mode == "watch":
                            wake_reason = "DIRECTIVE_PAUSE"
                            wake_payload = {"date": date}
                            break
                        continue
                    # Querying several views at speed 5 can advance beyond the next
                    # pulse. Keep the overview, strategic view and action on one date.
                    next_month = monthly_count + 1
                    scheduled = next_month == 1 or (brain_every_months > 0 and next_month % brain_every_months == 0)
                    final_month = mode == "watch" and 0 < max_months <= next_month
                    if dialogs and (ev_name in DECISION_EVENTS or (
                            ev_name == "monthly_pulse" and (scheduled or final_month))):
                        result = submit_action("time", {"type": "control_time", "pause": True},
                                               "Pause for local decision")
                        confirmed = (result.get("ack_payload") or {}).get("is_paused")
                        if result.get("status") != "executed_acked" or str(confirmed).lower() not in ("1", "true"):
                            raise ReactorHalt("Could not pause for decision")
                        paused_for_decision = True
                        dialogs.check(cached_ov)
                    sync_native_directives(directive, state_flags)
                    original_directive = dict(directive)
                    dirty = False
                    if directive.get("custom_actions"):
                        for ca in directive["custom_actions"]:
                            if isinstance(ca, dict) and ca.get("domain") and ca.get("kind"):
                                cres = submit_action(str(ca["domain"]), ca["kind"], str(ca.get("intent", "Directive custom")))
                                acts.append(f"custom:{ca['kind'].get('type')}={cres.get('status')}")
                        directive["custom_actions"] = []
                        dirty = True

                    save_now = str(directive.get("save_now") or "").strip()
                    if save_now:
                        tag_s = str(cached_ov.get("tag") or p.get("tag") or "eu5").lower()
                        prefix = f"eu5_{tag_s}_"
                        if not save_now.startswith(prefix):
                            save_now = f"{prefix}{save_now}"
                        if save_checkpoint(save_now, f"Directive save {save_now}", acts):
                            directive["save_now"] = ""
                            dirty = True

                    if dirty and load_directive() == original_directive:
                        save_directive(directive)

                    if ev_name in DECISION_EVENTS:
                        b_acts, milestone = consult_brain(ev_name, directive, year)
                        acts.extend(b_acts)
                        if milestone:
                            save_checkpoint(milestone, f"Milestone {milestone}", acts)
                        print(f"[EVT | {ev_name} | {date}] err={err_now}(+{err_delta}) acts={acts}", flush=True)
                        append_event_log({"event": ev_name, "date": date, "payload": p, "acts": acts, "err_delta": err_delta})
                        event_logged = True
                        if mode == "watch" and ev_name not in ("parliament_started", "parliament_passed"):
                            wake_reason = ev_name.upper()
                            wake_payload = {"date": date, "payload": p, "acts": acts}
                        finish_decision()
                        if wake_reason is not None:
                            break
                        continue

                    if ev_name == "monthly_pulse":
                        monthly_count += 1
                        inline_empty = parse_num(p.get("gold")) == 0.0 and parse_num(p.get("locs")) == 0.0
                        need_refresh = (
                            monthly_count == 1
                            or (inline_empty and monthly_count % 3 == 0)
                            or (monthly_count % 12 == 0)
                        )
                        if need_refresh or not cached_ov:
                            refresh_overview_bundle(need_strat=True)

                        if inline_empty and cached_ov:
                            gold = parse_num(cached_ov.get("gold"))
                            inc = parse_num(cached_ov.get("income"))
                            stab = parse_num(cached_ov.get("stability"))
                            levy = parse_num(cached_ov.get("levy_power"))
                            coh = cached_ov.get("tribal_cohesion", "?")
                            locs_cnt = cached_ov.get("owned_locations", "?")
                            pop = cached_ov.get("pop", "?")
                            res_act = cached_ov.get("research_active", "?")
                            gov_lbl = cached_ov.get("gov_type", "?")
                        else:
                            gold = parse_num(p.get("gold"))
                            inc = parse_num(p.get("inc"))
                            stab = parse_num(p.get("stab"))
                            levy = parse_num(p.get("levy"))
                            coh = p.get("coh", "?")
                            locs_cnt = p.get("locs", "?")
                            pop = p.get("pop", "?")
                            res_act = p.get("res", "?")
                            gov_lbl = cached_ov.get("gov_type", "?")

                        avg_sat, avg_tgt, _ = compute_estate_health(cached_ov)

                        if is_game_over_overview(cached_ov):
                            wake_reason = "GAME_OVER"
                            wake_payload = {
                                "tag": cached_ov.get("tag"),
                                "date": date,
                                "owned_locations": cached_ov.get("owned_locations"),
                                "pop": cached_ov.get("pop"),
                            }
                            print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                            break

                        # Pure model strategic decision on cycle 1 and every brain_every_months
                        if scheduled:
                            b_acts, milestone = consult_brain(f"periodic_{monthly_count}m", directive, year)
                            acts.extend(b_acts)
                            if milestone:
                                save_checkpoint(milestone, f"Milestone {milestone}", acts)

                        # Clean pause-around periodic checkpoint save
                        if save_every > 0 and year > 0 and year >= last_save_year + save_every:
                            tag_s = str(cached_ov.get("tag") or p.get("tag") or "eu5").lower()
                            snap_name = f"eu5_{tag_s}_cp_{year}"
                            if save_checkpoint(snap_name, f"Checkpoint {year}", acts):
                                last_save_year = year

                        # Exact 10-year decade progress report
                        cur_decade = (year // 10) * 10 if year > 0 else 0
                        if last_reported_decade == 0 and cur_decade > 0:
                            last_reported_decade = cur_decade
                        elif cur_decade > last_reported_decade:
                            last_reported_decade = cur_decade
                            refresh_overview_bundle(need_strat=True)
                            d_sat, d_tgt, _ = compute_estate_health(cached_ov)
                            drep = write_decade_report(
                                cur_decade, date, cached_ov, cached_locs, cached_strat,
                                d_sat, d_tgt, last_checkpoint_save,
                            )
                            print(
                                f"[DECADE REPORT] year={cur_decade} date={date} gov={drep['gov_type']} "
                                f"locs={drep['locs']} pop={drep['pop']} gold={drep['gold']} inc={drep['income']} "
                                f"stab={drep['stab']} est={d_sat*100:.0f}%/{d_tgt*100:.0f}% levy={drep['levy']} "
                                f"wars={len(drep['wars'])} charters={drep['charters']} save={last_checkpoint_save}",
                                flush=True,
                            )

                        elapsed = time.time() - t_start
                        mpm = (monthly_count / (elapsed / 60.0)) if elapsed > 3.0 else 0.0
                        print(
                            f"[EVT | monthly | {date}] gov={gov_lbl} locs={locs_cnt} pop={pop} gold={gold:.2f} inc={inc:.3f} "
                            f"stab={stab:.0f} coh={coh} est={avg_sat*100:.0f}%/{avg_tgt*100:.0f}% "
                            f"levy={levy:.4f} res={res_act} mpm={mpm:.1f} "
                            f"err={err_now}(+{err_delta}) acts={acts}",
                            flush=True,
                        )
                        append_event_log(
                            {
                                "event": ev_name,
                                "month_idx": monthly_count,
                                "date": date,
                                "gov": gov_lbl,
                                "gold": gold,
                                "inc": inc,
                                "stab": stab,
                                "levy": levy,
                                "locs": locs_cnt,
                                "pop": pop,
                                "acts": acts,
                                "err_delta": err_delta,
                            }
                        )

                        event_logged = True
                        if wake_reason is None and final_month:
                            wake_reason = "MAX_MONTHS_REACHED"
                            wake_payload = {"date": date, "months": monthly_count, "stab": stab, "gold": gold, "inc": inc, "levy": levy}

                        finish_decision()
                        if wake_reason is not None:
                            print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                            break
                except ReactorHalt as exc:
                    if not event_logged and (ev_name == "monthly_pulse" or ev_name in DECISION_EVENTS):
                        append_event_log({**compact_event(ev_name, p), "interrupted": str(exc)})
                    raise
                finally:
                    with hb_lock:
                        hb_state["in_cycle"] = False
                        hb_state["last_evt_ts"] = time.monotonic()

            if wake_payload.get("safety_stop") or wake_reason in ("DIRECTIVE_STOP", "GAME_OVER", "ERROR_SPIKE", "PENDING_DIALOG"):
                raise ReactorHalt(wake_reason)
            if wake_reason == "HEARTBEAT_STALL" and wake_payload.get("phase") == "in_game":
                raise ReactorHalt(wake_reason)
        return 0
    except ReactorHalt as exc:
        wake_reason = wake_reason or str(exc)
        print(f"[REACTOR HALTED] {exc}", flush=True)
        return EXIT_HALTED
    finally:
        stopping.set()
        print(
            f"[REACTOR EXIT] reason={wake_reason} months={monthly_count} elapsed={time.time()-t_start:.1f}s "
            f"err={error_log_lines()} dbg={debug_log_bytes()}B",
            flush=True,
        )


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", choices=["watch", "daemon"], default="daemon")
    ap.add_argument("--max-months", type=int, default=0)
    ap.add_argument("--save-every", type=int, default=10)
    ap.add_argument("--max-err-delta", type=int, default=60)
    ap.add_argument("--heartbeat-sec", type=float, default=20.0)
    add_brain_options(ap)
    ap.add_argument("--brain-every-months", type=int, default=6)
    ap.add_argument("--no-native-setup", action="store_true",
                    help="Skip enabling core game automation on startup. Directives and decisions still apply.")
    ap.add_argument("--no-pause-on-exit", action="store_true")
    args = ap.parse_args()
    if os.environ.get("EU5_MANAGED_REACTOR") == "1":
        def watch_parent() -> None:
            try:
                os.read(sys.stdin.fileno(), 1)
            finally:
                PARENT_STOPPED.set()

        threading.Thread(target=watch_parent, name="eu5-parent", daemon=True).start()
    try:
        return run_reactor(
            args.mode,
            args.max_months,
            args.save_every,
            args.max_err_delta,
            not args.no_pause_on_exit,
            args.heartbeat_sec,
            args.brain,
            args.gemini_model,
            args.brain_every_months,
            native_setup=not args.no_native_setup,
        )
    except ReactorHalt as exc:
        print(f"[REACTOR HALTED] {exc}", flush=True)
        return EXIT_HALTED


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    raise SystemExit(main())
