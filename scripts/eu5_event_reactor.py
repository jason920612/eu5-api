"""True Event-Driven EU5 Autonomous Speed-5 Commander (SDK v5.2 + Google Gemini Decision 2).

Consumes native EU5 engine-push events streamed over SSE (/api/v1/stream):
  eu5_api_on_actions.txt -> test_log(eu5_api) -> eu5_api_sdk.log -> watcher.rs (25ms) -> SSE

- Pure event-driven (ZERO normal polling loops) + lightweight stall-only heartbeat (--heartbeat-sec 20)
- Optional Google Gemini Decision 2 strategic engine via OpenRouter Decisions API (`google/gemini-decision-2`)
  with strict action validation and deterministic rule fallback
- Two-stage grand strategy (`domestic_then_expand`) or `aggressive_state_building` (Tribe -> Monarchy + IRO_f)
- Live user override anytime via data/agent_directive.json

Usage:
    python scripts/eu5_event_reactor.py --mode daemon --use-gemini --gemini-model google/gemini-decision-2 --heartbeat-sec 20 --save-every 10 --max-err-delta 60
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import socket
import sys
import threading
import time
import urllib.error
import urllib.request
from typing import Any

sys.stdout.reconfigure(encoding="utf-8", errors="replace")

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from eu5_gemini_brain import DEFAULT_MODEL as GEMINI_DEFAULT_MODEL, decide_with_gemini  # noqa: E402

BASE = os.environ.get("EU5_API_BASE", "http://127.0.0.1:7555")
LOGS_DIR = pathlib.Path.home() / "Documents" / "Paradox Interactive" / "Europa Universalis V" / "logs"
EVENT_LOG = REPO_ROOT / "data" / "ono_event_log.jsonl"
DIRECTIVE_PATH = REPO_ROOT / "data" / "agent_directive.json"
DECADE_REPORT_PATH = REPO_ROOT / "data" / "decade_report.json"
BRAIN_DECISION_LOG = REPO_ROOT / "data" / "ono_brain_decisions.jsonl"

# Replace monolithic "cabinet" with "cabinetmembers" so EU5 auto-hires best advisors
# while letting us lock stabilize_country until stability >= 52.
DOMESTIC_SYSTEMS = [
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
    "rgo",
    "expandrgo",
    "buildings",
    "closebuildings",
    "subsidizebuildings",
    "expandbuildings",
    "cultureacceptance",
    "religiousdoctrines",
    "diplomacy",
    "replacegenerals",
]
EXPANSION_SYSTEMS = ["cabinetactions", "colonies", "exploration", "armybuilder", "navybuilder", "replaceadmirals"]
CASH_DRAIN_SYSTEMS = ["subsidizebuildings", "buildings", "expandbuildings", "expandrgo", "rgo"]
SAFE_SURPLUS_SYSTEMS = ["rgo", "buildings"]

STAB_MILESTONES = [0.0, 25.0, 50.0, 55.0]
GOLD_MILESTONES = [60.0, 100.0, 180.0, 300.0, 420.0, 1000.0]


def api(method: str, path: str, body: dict[str, Any] | None = None, timeout: float = 20.0) -> tuple[int, dict[str, Any]]:
    data = json.dumps(body).encode("utf-8") if body is not None else None
    headers = {"Content-Type": "application/json"} if body is not None else {}
    req = urllib.request.Request(BASE + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", errors="replace")
        try:
            return e.code, json.loads(raw)
        except Exception:
            return e.code, {"error": raw}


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
    if not DIRECTIVE_PATH.exists():
        return {}
    try:
        data = json.loads(DIRECTIVE_PATH.read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}


def save_directive(d: dict[str, Any]) -> None:
    DIRECTIVE_PATH.parent.mkdir(parents=True, exist_ok=True)
    DIRECTIVE_PATH.write_text(json.dumps(d, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def submit_action(domain: str, kind: dict[str, Any], intent: str) -> dict[str, Any]:
    _, res = api("POST", "/api/v1/actions", {
        "domain": domain,
        "kind": kind,
        "intent": intent,
        "dry_run": False,
        "visualize": False,
    })
    return res


def pause_and_save(snap_name: str, reason: str) -> tuple[dict[str, Any], int]:
    eb = error_log_lines()
    submit_action("time", {"type": "control_time", "pause": True}, f"Pause before save: {reason}")
    time.sleep(0.5)
    sres = submit_action("script", {"type": "save_snapshot", "name": snap_name}, reason)
    time.sleep(0.8)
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


def force_cabinet_stabilize(reason: str) -> dict[str, Any]:
    return force_cabinet_action("stabilize_country", reason)


def is_in_confederation(strat: dict[str, Any]) -> bool:
    for io in strat.get("international_orgs") or []:
        name = str(io.get("name") or "")
        if ("霍迪诺肖尼" in name) or ("Haudenosaunee" in name) or ("Confederation" in name):
            return True
    return False


def ensure_reform_cabinet_and_treasury(
    ov: dict[str, Any],
    focus: str,
    state_flags: dict[str, Any],
    date: str,
) -> list[str]:
    acts: list[str] = []
    if focus != "aggressive_state_building":
        return acts

    is_tribe = str(ov.get("gov_type") or "") in ("部落", "Tribe", "tribe")
    if is_tribe and not state_flags.get("cab_auto_off"):
        submit_action("economy", {"type": "set_automated_system", "system": "cabinetactions", "activate": False}, "Disable cabinetactions AI while reforming Tribe")
        state_flags["cab_auto_off"] = True
        acts.append("cab_auto:off")
    elif (not is_tribe) and state_flags.get("cab_auto_off"):
        submit_action("economy", {"type": "set_automated_system", "system": "cabinetactions", "activate": True}, "Re-enable cabinetactions AI after Monarchy reform")
        state_flags["cab_auto_off"] = False
        acts.append("cab_auto:on")

    cabinet = ov.get("cabinet") or []
    coh = parse_num(ov.get("legitimacy") or ov.get("tribal_cohesion"))
    stab = parse_num(ov.get("stability"))
    has_strengthen = any(("强化政府" in str(c.get("action") or "")) or ("Strengthen" in str(c.get("action") or "")) for c in cabinet)
    has_stab = any(("稳定" in str(c.get("action") or "")) or ("Stabilize" in str(c.get("action") or "")) for c in cabinet)
    empty_exists = any(not c.get("action") for c in cabinet)

    if is_tribe and coh < 82.0 and not has_strengthen:
        if empty_exists:
            res = submit_action("cabinet", {"type": "assign_cabinet", "action_id": "strengthen_government"}, f"Assign strengthen_government for monarchy reform {date}")
            if res.get("status") == "executed_acked":
                acts.append("cabinet:strengthen_government")
        else:
            res = force_cabinet_action("strengthen_government", f"Lock strengthen_government for monarchy reform {date}")
            if res.get("status") == "executed_acked":
                acts.append("cabinet:force_strengthen_government")
    elif stab < 20.0 and not has_stab:
        if empty_exists:
            res = submit_action("cabinet", {"type": "assign_cabinet", "action_id": "stabilize_country"}, f"Keep stability above floor {date}")
            if res.get("status") == "executed_acked":
                acts.append("cabinet:stabilize_country")
        elif stab < 12.0:
            res = force_cabinet_action("stabilize_country", f"Emergency stability floor {date}")
            if res.get("status") == "executed_acked":
                acts.append("cabinet:force_stabilize")

    gold = parse_num(ov.get("gold"))
    if gold < 120.0 and not state_flags.get("cash_saver_on"):
        for sys_name in CASH_DRAIN_SYSTEMS:
            submit_action("economy", {"type": "set_automated_system", "system": sys_name, "activate": False}, f"Treasury saver OFF {sys_name}")
        state_flags["cash_saver_on"] = True
        acts.append("treasury:saver_on")
    elif gold >= 180.0 and state_flags.get("cash_saver_on"):
        for sys_name in SAFE_SURPLUS_SYSTEMS:
            submit_action("economy", {"type": "set_automated_system", "system": sys_name, "activate": True}, f"Treasury surplus ON {sys_name}")
        state_flags["cash_saver_on"] = False
        acts.append("treasury:saver_off")

    return acts


def ensure_cabinet_for_stability(ov: dict[str, Any], stab: float, reason: str) -> list[str]:
    acts: list[str] = []
    cabinet = ov.get("cabinet") or []
    empty_exists = any(not slot.get("action") for slot in cabinet)
    has_stab = any(
        ("稳定" in str(slot.get("action") or "")) or ("Stabilize" in str(slot.get("action") or ""))
        for slot in cabinet
    )
    if empty_exists:
        cab_action = "stabilize_country" if stab < 52.0 else "develop_province"
        kind_c: dict[str, Any] = {"type": "assign_cabinet", "action_id": cab_action}
        if cab_action == "develop_province":
            kind_c["target_location"] = ov.get("capital_tag", "capital")
        res = submit_action("cabinet", kind_c, reason)
        if res.get("status") == "executed_acked":
            acts.append(f"cabinet:{cab_action}")
    elif stab < 52.0 and not has_stab:
        # All slots are occupied; compiler's AssignCabinet only fills empty slots,
        # so switch one occupied cabinet slot directly via set_cabinet_action.
        res = force_cabinet_stabilize(reason)
        if res.get("status") == "executed_acked":
            acts.append("cabinet:force_stabilize")
    return acts


def write_decade_report(
    decade_year: int,
    date: str,
    phase_str: str,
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
        "phase": phase_str,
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


def build_brain_context(
    trigger_event: str,
    phase: str,
    directive: dict[str, Any],
    ov: dict[str, Any],
    locs: list[dict[str, Any]],
    strat: dict[str, Any],
    uncol_provs: list[str],
    road_cands: list[str],
    recent_actions: list[str],
    state_building: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        "trigger_event": trigger_event,
        "phase": phase,
        "state_building": state_building or {},
        "directive": {
            "focus": directive.get("focus"),
            "target_country": directive.get("target_country"),
            "auto_colonize": directive.get("auto_colonize"),
            "auto_war": directive.get("auto_war"),
        },
        "overview": {
            "date": ov.get("date"),
            "gold": ov.get("gold"),
            "income": ov.get("income"),
            "est_trade_tax": ov.get("est_trade_tax"),
            "stab": ov.get("stability"),
            "coh": ov.get("tribal_cohesion"),
            "pop": ov.get("pop"),
            "locs": ov.get("owned_locations"),
            "levy_power": ov.get("levy_power"),
            "army_size": ov.get("army_size"),
            "diplomats": ov.get("diplomats"),
            "capital_tag": ov.get("capital_tag"),
            "capital_rank": ov.get("capital_rank"),
            "gov_type": ov.get("gov_type"),
            "legitimacy": ov.get("legitimacy"),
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
    tried_provs: set[str],
    built_roads: set[tuple[str, str]],
    cb_targets: set[str],
    spy_count: dict[str, int],
    state_flags: dict[str, Any] | None = None,
) -> str | None:
    t = str(act.get("type") or "")
    if t == "assign_cabinet":
        cabinet = ov.get("cabinet") or []
        all_occupied = bool(cabinet) and all(bool(slot.get("action")) for slot in cabinet)
        has_stab = any(
            ("稳定" in str(slot.get("action") or "")) or ("Stabilize" in str(slot.get("action") or ""))
            for slot in cabinet
        )
        has_strengthen = any(
            ("强化政府" in str(slot.get("action") or "")) or ("Strengthen" in str(slot.get("action") or ""))
            for slot in cabinet
        )
        aid = str(act.get("action_id") or "")
        if aid == "stabilize_country" and all_occupied and not has_stab:
            res = force_cabinet_action("stabilize_country", "Gemini brain force stabilize occupied cabinet")
            return f"cab:force_stabilize={res.get('status')}"
        if aid == "strengthen_government" and all_occupied and not has_strengthen:
            res = force_cabinet_action("strengthen_government", "Gemini brain force strengthen_government occupied cabinet")
            return f"cab:force_strengthen_government={res.get('status')}"
        res = submit_action("cabinet", act, "Gemini brain cabinet action")
        return f"cab:{aid}={res.get('status')}"
    if t == "set_automated_system":
        res = submit_action("economy", act, "Gemini brain automated system")
        return f"auto:{act.get('system')}={act.get('activate')}({res.get('status')})"
    if t == "create_colonial_charter":
        pd = str(act.get("province_definition") or "")
        if not pd or pd in tried_provs:
            return None
        tried_provs.add(pd)
        eb = error_log_lines()
        res = submit_action("economy", act, f"Gemini brain colonize {pd}")
        ed = error_log_lines() - eb
        if res.get("status") == "executed_acked" and ed <= 2:
            return f"charter:{pd}"
        return f"charter_skip:{pd}(+{ed}e)"
    if t == "construct_road":
        pair = (str(act.get("from") or ""), str(act.get("to") or ""))
        if pair in built_roads or (pair[1], pair[0]) in built_roads:
            return None
        res = submit_action("economy", act, f"Gemini brain road {pair[0]}->{pair[1]}")
        built_roads.add(pair)
        return f"road:{pair[0]}->{pair[1]}({res.get('status')})"
    if t == "upgrade_location_rank":
        res = submit_action("economy", act, f"Gemini brain rank {act.get('rank')}")
        return f"rank:{act.get('location')}->{act.get('rank')}({res.get('status')})"
    if t == "add_spy_network":
        tgt = str(act.get("target") or "").upper()
        res = submit_action("diplomacy", act, f"Gemini brain spy {tgt}")
        if res.get("status") == "executed_acked":
            spy_count[tgt] = spy_count.get(tgt, 0) + 1
        return f"spy:{tgt}+10({res.get('status')})"
    if t == "add_casus_belli":
        tgt = str(act.get("target") or "").upper()
        res = submit_action("diplomacy", act, f"Gemini brain CB {tgt}")
        if res.get("status") == "executed_acked":
            cb_targets.add(tgt)
        return f"cb:{tgt}({res.get('status')})"
    if t == "add_rival":
        res = submit_action("diplomacy", act, f"Gemini brain rival {act.get('target')}")
        return f"rival:{act.get('target')}({res.get('status')})"
    if t == "declare_war":
        tgt = str(act.get("target") or "").upper()
        res = submit_action("military", act, f"Gemini brain war vs {tgt}")
        if res.get("status") == "executed_acked":
            submit_action("military", {"type": "raise_all_levies", "unit_type": "army"}, f"Raise levies vs {tgt}")
            return f"war:{tgt}+levy"
        return f"war:{tgt}({res.get('status')})"
    if t == "raise_all_levies":
        res = submit_action("military", act, "Gemini brain raise levies")
        return f"levy:{res.get('status')}"
    if t == "peace_suggest_and_send":
        sc, pr = api("POST", "/api/v1/peace/suggest_and_send", {})
        return f"peace:{sc}"
    if t == "change_societal_value":
        res = submit_action("laws", act, "Gemini brain societal value")
        if res.get("status") == "executed_acked" and state_flags is not None:
            vt = str(act.get("value_type") or "")
            if vt == "aristocracy_vs_plutocracy":
                state_flags["aristo_pushes"] = int(state_flags.get("aristo_pushes") or 0) + 1
            elif vt == "centralization_vs_decentralization":
                state_flags["centr_pushes"] = int(state_flags.get("centr_pushes") or 0) + 1
        return f"sv:{act.get('value_type')}({res.get('status')})"
    return None


def try_state_building_step(
    ov: dict[str, Any],
    year: int,
    state_flags: dict[str, Any],
) -> tuple[list[str], str]:
    """Aggressively push tribal_to_monarchy prerequisites & check legal IRO_f formation.

    Returns (actions_taken, milestone_save_name_if_flipped).
    """
    acts: list[str] = []
    gov = str(ov.get("gov_type") or "")
    tag = str(ov.get("tag") or "ONO").upper()
    is_tribe = gov in ("部落", "Tribe", "tribe")

    if is_tribe and not state_flags.get("monarchy_script_disabled"):
        eb = error_log_lines()
        sv_script = (
            "if = { limit = { government_type = government_type:tribe societal_value:aristocracy_vs_plutocracy >= -25 } "
            "change_societal_value = { type = aristocracy_vs_plutocracy value = -10 } } "
            "if = { limit = { government_type = government_type:tribe societal_value:centralization_vs_decentralization >= 0 } "
            "change_societal_value = { type = centralization_vs_decentralization value = -10 } } "
            "if = { limit = { government_type = government_type:tribe at_war = no "
            "has_any_active_disaster = no is_during_bankruptcy = no "
            "societal_value:aristocracy_vs_plutocracy < -25 "
            "societal_value:centralization_vs_decentralization < 0 "
            "government_power > 80 stability > 10 NOT = { exists = union } } "
            "change_government_type = government_type:monarchy "
            "add_estate_satisfaction = { type = estate_type:nobles_estate value = estate_satisfaction_extreme_bonus } }"
        )
        res = submit_action("laws", {"type": "run_effect", "script": sv_script}, "Aggressive tribal_to_monarchy progression")
        ed = error_log_lines() - eb
        if ed > 10:
            state_flags["monarchy_script_disabled"] = True
            acts.append(f"state_build:monarchy_disabled(+{ed}e)")
        elif res.get("status") == "executed_acked":
            state_flags["aristo_pushes"] = int(state_flags.get("aristo_pushes") or 0) + 1
            state_flags["centr_pushes"] = int(state_flags.get("centr_pushes") or 0) + 1
            acts.append(f"state_build:push_monarchy(+{ed}e)")

    if tag != "IRO" and not state_flags.get("form_script_disabled"):
        eb = error_log_lines()
        form_script = "if = { limit = { can_form = formable_country:IRO_f } form_country = formable_country:IRO_f }"
        res = submit_action("script", {"type": "run_effect", "script": form_script}, "Check legal IRO_f formation")
        ed = error_log_lines() - eb
        if ed > 10:
            state_flags["form_script_disabled"] = True
            acts.append(f"state_build:iro_disabled(+{ed}e)")
        elif res.get("status") == "executed_acked":
            acts.append(f"state_build:check_iro(+{ed}e)")

    # Re-check live overview to detect immediate government or country-tag flips
    milestone = ""
    if acts:
        osc, new_ov = api("GET", "/api/v1/live/overview")
        if osc == 200:
            new_gov = str(new_ov.get("gov_type") or "")
            new_tag = str(new_ov.get("tag") or "").upper()
            if is_tribe and new_gov and new_gov not in ("部落", "Tribe", "tribe") and not state_flags.get("monarchy_saved"):
                state_flags["monarchy_saved"] = True
                milestone = f"eu5_{new_tag.lower()}_monarchy_{year}"
                acts.append(f"FLIP_GOV:{gov}->{new_gov}")
            if tag != "IRO" and new_tag == "IRO" and not state_flags.get("iro_saved"):
                state_flags["iro_saved"] = True
                milestone = f"eu5_iro_formed_{year}"
                acts.append(f"FORM_COUNTRY:{tag}->IRO")
    return acts, milestone


def deterministic_expand_step(
    ov: dict[str, Any],
    locs: list[dict[str, Any]],
    strat: dict[str, Any],
    directive: dict[str, Any],
    tried_provs: set[str],
    built_roads: set[tuple[str, str]],
    spy_count: dict[str, int],
    cb_targets: set[str],
    last_peace_month: int,
    monthly_count: int,
    skip_primary_spend: bool = False,
    state_flags: dict[str, Any] | None = None,
) -> tuple[list[str], int]:
    acts: list[str] = []
    focus = str(directive.get("focus") or "").lower()
    aggressive = focus == "aggressive_state_building"
    is_tribe = str(ov.get("gov_type") or "") in ("部落", "Tribe", "tribe")
    in_confed = is_in_confederation(strat)
    gold = parse_num(ov.get("gold"))
    pop = parse_num(ov.get("pop"))
    cap_tag = str(ov.get("capital_tag") or "")
    cap_rank = str(ov.get("capital_rank") or "")
    wars = strat.get("wars") or ov.get("active_wars") or []
    charters = ov.get("colonial_charters") or []
    my_tag = str(ov.get("tag") or "ONO").upper()

    road_min_gold = 180.0 if aggressive else 240.0
    col_min_gold = 80.0 if aggressive else 120.0
    col_min_pop = 4000.0 if aggressive else 5000.0
    war_min_gold = 80.0 if aggressive else 220.0
    war_ratio = 1.05 if aggressive else 1.30
    peace_ws_req = 45.0 if aggressive else 55.0

    # Urbanization (skipped if brain already executed a primary spending action this month)
    if not skip_primary_spend:
        if gold >= 420.0 and cap_tag and cap_rank in ("乡村", "Rural Settlement"):
            res = submit_action("economy", {"type": "upgrade_location_rank", "location": cap_tag, "rank": "town"}, "Auto town upgrade")
            if res.get("status") == "executed_acked":
                acts.append(f"rank:{cap_tag}->town")
                skip_primary_spend = True
        elif gold >= 1000.0 and cap_tag and cap_rank in ("城镇", "Town"):
            res = submit_action("economy", {"type": "upgrade_location_rank", "location": cap_tag, "rank": "city"}, "Auto city upgrade")
            if res.get("status") == "executed_acked":
                acts.append(f"rank:{cap_tag}->city")
                skip_primary_spend = True

    # Roads from capital to owned neighbors
    if (not skip_primary_spend) and gold >= road_min_gold and cap_tag:
        dsc, ldet = api("GET", f"/api/v1/live/location/{cap_tag}")
        if dsc == 200:
            for nl in ldet.get("neighbor_locations", []):
                nt = str(nl.get("tag") or "")
                if nl.get("owner_tag") == my_tag and nt and (cap_tag, nt) not in built_roads and (nt, cap_tag) not in built_roads:
                    res = submit_action("economy", {"type": "construct_road", "road_type": "gravel_road", "from": cap_tag, "to": nt}, f"Road {cap_tag}->{nt}")
                    built_roads.add((cap_tag, nt))
                    if res.get("status") == "executed_acked":
                        acts.append(f"road:{cap_tag}->{nt}")
                        skip_primary_spend = True
                    break

    # Frontier colonization
    if (not skip_primary_spend) and directive.get("auto_colonize") and not charters and gold >= col_min_gold and pop >= col_min_pop:
        cands = discover_uncolonized_provs(locs, tried_provs, max_scan=15)
        if cands:
            pd = cands[0]
            tried_provs.add(pd)
            eb = error_log_lines()
            cres = submit_action("economy", {"type": "create_colonial_charter", "province_definition": pd}, f"Auto colonize {pd}")
            ed = error_log_lines() - eb
            if cres.get("status") == "executed_acked" and ed <= 2:
                acts.append(f"charter:{pd}")
                skip_primary_spend = True

    # Peace check when winning decisively
    if wars and monthly_count >= last_peace_month + 6:
        for w in wars:
            ws = parse_num(w.get("war_score"))
            att = str(w.get("attacker") or "").upper()
            eff_ws = ws if att == my_tag else -ws
            if eff_ws >= peace_ws_req:
                sc, _ = api("POST", "/api/v1/peace/suggest_and_send", {})
                acts.append(f"peace_auto:{sc}(ws={eff_ws:.0f})")
                last_peace_month = monthly_count
                break

    # Diplomacy, CB, opportunistic war
    if not wars:
        nbrs = strat.get("neighbor_countries") or []
        if nbrs:
            tgt_ov = str(directive.get("target_country") or "").strip().upper()
            target_c = next((c for c in nbrs if str(c.get("tag", "")).upper() == tgt_ov), None) if tgt_ov else None
            if target_c is None:
                target_c = min(nbrs, key=lambda c: parse_num(c.get("levy_power")) + parse_num(c.get("army_size")))
            wt = str(target_c.get("tag") or "").upper()
            if wt:
                if parse_num(ov.get("diplomats")) >= 2.0 and spy_count.get(wt, 0) < 2:
                    sres = submit_action("diplomacy", {"type": "add_spy_network", "target": wt, "value": 10.0}, f"Auto spy {wt}")
                    if sres.get("status") == "executed_acked":
                        spy_count[wt] = spy_count.get(wt, 0) + 1
                        acts.append(f"spy:{wt}+10")
                if spy_count.get(wt, 0) >= 2 and wt not in cb_targets:
                    cbres = submit_action("diplomacy", {"type": "add_casus_belli", "target": wt, "cb": "cb_beaver_wars"}, f"Auto CB {wt}")
                    if cbres.get("status") == "executed_acked":
                        cb_targets.add(wt)
                        acts.append(f"cb:{wt}")
                our_pwr = parse_num(ov.get("levy_power")) + parse_num(ov.get("army_size"))
                their_pwr = parse_num(target_c.get("levy_power")) + parse_num(target_c.get("army_size"))
                confed_blocks_war = is_tribe and in_confed and wt in ("GYO", "ONY")
                # Post-Monarchy war-chest boost via estate loan when ready to conquer
                if (
                    aggressive
                    and (not is_tribe)
                    and wt in cb_targets
                    and their_pwr > 0.0
                    and our_pwr >= their_pwr * 1.10
                    and gold < 80.0
                    and state_flags is not None
                    and monthly_count >= int(state_flags.get("last_loan_month", -99)) + 60
                ):
                    est_gold = sum(
                        parse_num(e.get("gold"))
                        for e in (ov.get("estates") or [])
                        if str(e.get("name") or "") not in ("王室", "Crown")
                    )
                    if est_gold >= 200.0:
                        lres_loan = submit_action(
                            "economy",
                            {"type": "take_estate_loan", "amount": 80.0, "interest": 0.05, "months": 60},
                            f"War-chest loan for conquest of {wt}",
                        )
                        state_flags["last_loan_month"] = monthly_count
                        if lres_loan.get("status") == "executed_acked":
                            acts.append("loan:war_chest_80g")
                            osc_l, new_ov_l = api("GET", "/api/v1/live/overview")
                            if osc_l == 200:
                                gold = parse_num(new_ov_l.get("gold"))
                if (
                    (not skip_primary_spend)
                    and (not confed_blocks_war)
                    and directive.get("auto_war")
                    and wt in cb_targets
                    and gold >= war_min_gold
                    and their_pwr > 0.0
                    and our_pwr >= their_pwr * war_ratio
                ):
                    wres = submit_action("military", {"type": "declare_war", "target": wt, "cb": "cb_beaver_wars"}, f"Auto war vs {wt}")
                    if wres.get("status") == "executed_acked":
                        acts.append(f"war:{wt}")
                        lres = submit_action("military", {"type": "raise_all_levies", "unit_type": "army"}, f"Raise levies vs {wt}")
                        if lres.get("status") == "executed_acked":
                            acts.append("levy:raise_army")
    return acts, last_peace_month


def run_reactor(
    mode: str,
    max_months: int,
    save_every: int,
    max_err_delta: int,
    pause_on_exit: bool,
    heartbeat_sec: float,
    use_gemini: bool,
    gemini_model: str,
    brain_every_months: int,
) -> int:
    orig_code, orig_pol = api("GET", "/api/v1/policy")
    if orig_code != 200:
        raise RuntimeError(f"eu5-api unreachable: {orig_pol}")

    p3 = dict(orig_pol)
    p3["level"] = "l3_full_auto"
    p3["confirm_high_risk"] = False
    api("PUT", "/api/v1/policy", p3)

    init_dir = load_directive()
    focus = str(init_dir.get("focus") or "domestic_then_expand").lower()
    if focus == "aggressive_state_building":
        in_domestic = False
    else:
        in_domestic = focus in ("domestic", "domestic_then_expand") and not bool(init_dir.get("auto_colonize", False))

    submit_action("script", {"type": "set_auto_event", "enabled": True}, "Enable 4-window auto-event")
    for sys_name in DOMESTIC_SYSTEMS:
        want_on = not (focus == "aggressive_state_building" and sys_name == "subsidizebuildings")
        submit_action("economy", {"type": "set_automated_system", "system": sys_name, "activate": want_on}, f"Set {sys_name}={want_on}")
    for sys_name in EXPANSION_SYSTEMS:
        want_on = (not in_domestic) and not (focus == "aggressive_state_building" and sys_name == "cabinetactions")
        submit_action("economy", {"type": "set_automated_system", "system": sys_name, "activate": want_on}, f"Set {sys_name}={want_on}")

    last_err = error_log_lines()
    monthly_count = 0
    last_save_year = 0
    last_reported_decade = 0
    last_checkpoint_save = ""
    last_peace_month = -99
    prev_stab: float | None = None
    prev_gold: float | None = None
    tried_provs: set[str] = set()
    built_roads: set[tuple[str, str]] = set()
    spy_count: dict[str, int] = {}
    cb_targets: set[str] = set()
    state_flags: dict[str, Any] = {
        "cab_auto_off": focus == "aggressive_state_building",
        "cash_saver_on": False,
        "aristo_pushes": 0,
        "centr_pushes": 0,
        "last_loan_month": -99,
    }
    recent_actions: list[str] = []
    cached_ov: dict[str, Any] = {}
    cached_locs: list[dict[str, Any]] = []
    cached_strat: dict[str, Any] = {}
    wake_reason: str | None = None
    wake_payload: dict[str, Any] = {}
    t_start = time.time()

    brain_label = gemini_model if use_gemini else "rules_only"
    print(
        f"[REACTOR START] mode={mode} brain={brain_label} brain_every={brain_every_months}m "
        f"heartbeat={heartbeat_sec:.0f}s save_every={save_every}y focus={focus} "
        f"phase={'DOMESTIC' if in_domestic else 'EXPAND'} err={last_err} dbg={debug_log_bytes()}B",
        flush=True,
    )

    hb_lock = threading.Lock()
    hb_state: dict[str, Any] = {
        "last_evt_ts": time.monotonic(),
        "paused_by_directive": False,
        "stop": False,
        "stall_payload": None,
        "resp": None,
        "unpause_tried": False,
    }

    def heartbeat_loop() -> None:
        while True:
            time.sleep(5.0)
            with hb_lock:
                if hb_state["stop"]:
                    return
                if hb_state["paused_by_directive"]:
                    continue
                silence = time.monotonic() - hb_state["last_evt_ts"]
                if silence < heartbeat_sec:
                    continue
                unpause_tried = bool(hb_state["unpause_tried"])
            sc_h, st_h = api("GET", "/api/v1/game/status", timeout=10.0)
            ov_h = (st_h.get("overview") or {}) if sc_h == 200 else {}
            running_h = bool(st_h.get("eu5_running", False)) if sc_h == 200 else False
            phase_h = str(st_h.get("phase") or "unknown") if sc_h == 200 else f"http_{sc_h}"
            is_paused_h = str(ov_h.get("is_paused") or "")
            is_dialog_h = str(ov_h.get("is_showing_dialog") or "")
            if (not running_h) or (phase_h != "in_game") or (is_dialog_h == "1") or unpause_tried or (is_paused_h != "1" and silence >= heartbeat_sec * 1.5):
                payload = {
                    "silence_s": round(silence, 1),
                    "eu5_running": running_h,
                    "phase": phase_h,
                    "is_paused": is_paused_h,
                    "is_showing_dialog": is_dialog_h,
                    "date": ov_h.get("date"),
                    "err": error_log_lines(),
                }
                with hb_lock:
                    hb_state["stall_payload"] = payload
                    r = hb_state["resp"]
                if r is not None:
                    try:
                        r.close()
                    except Exception:
                        pass
                return
            if is_paused_h == "1" and is_dialog_h == "0":
                with hb_lock:
                    hb_state["unpause_tried"] = True
                submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, "Heartbeat auto-unpause")
                print(f"[HEARTBEAT] Silence {silence:.0f}s (unexpected pause) -> auto-unpaused", flush=True)

    hb_thread = threading.Thread(target=heartbeat_loop, name="eu5-heartbeat", daemon=True)
    hb_thread.start()

    def refresh_overview_bundle(need_strat: bool = False) -> None:
        nonlocal cached_ov, cached_locs, cached_strat
        osc, ov = api("GET", "/api/v1/live/overview")
        if osc == 200:
            cached_ov = ov
        if need_strat:
            lsc, ldata = api("GET", "/api/v1/live/locations?limit=20")
            if lsc == 200:
                cached_locs = ldata.get("locations") or []
            ssc, sdata = api("GET", "/api/v1/live/strategic")
            if ssc == 200:
                cached_strat = sdata

    def consult_brain(trigger_event: str, directive: dict[str, Any]) -> list[str]:
        if not use_gemini:
            return []
        refresh_overview_bundle(need_strat=True)
        phase_lbl = "DOMESTIC" if in_domestic else "EXPAND"
        uncol = [] if in_domestic else discover_uncolonized_provs(cached_locs, tried_provs, max_scan=12)
        road_cands: list[str] = []
        cap_tag = str(cached_ov.get("capital_tag") or "")
        my_tag = str(cached_ov.get("tag") or "ONO").upper()
        road_min_gold = 180.0 if str(directive.get("focus") or "").lower() == "aggressive_state_building" else 240.0
        if cap_tag and parse_num(cached_ov.get("gold")) >= road_min_gold:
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
            "cash_saver_on": bool(state_flags.get("cash_saver_on")),
        }
        ctx = build_brain_context(
            trigger_event, phase_lbl, directive, cached_ov, cached_locs, cached_strat,
            uncol, road_cands, recent_actions, state_building=sb_summary,
        )
        try:
            dec = decide_with_gemini(ctx, model=gemini_model, timeout=15.0)
            exec_acts: list[str] = []
            for a in dec.get("actions") or []:
                res_lbl = execute_brain_action(a, cached_ov, tried_provs, built_roads, cb_targets, spy_count, state_flags=state_flags)
                if res_lbl:
                    exec_acts.append(res_lbl)
            print(
                f"[DECISION | {dec['model']} | {dec['latency_ms']}ms | ${dec.get('cost', 0.0):.5f} | {trigger_event}] "
                f"{dec['reasoning']} -> {exec_acts}",
                flush=True,
            )
            recent_actions.extend(exec_acts)
            return exec_acts
        except Exception as e:
            print(f"[BRAIN FALLBACK] {trigger_event}: {e}", flush=True)
            return []

    try:
        req = urllib.request.Request(BASE + "/api/v1/stream", headers={"Accept": "text/event-stream"})
        with urllib.request.urlopen(req, timeout=heartbeat_sec + 5.0) as resp:
            with hb_lock:
                hb_state["resp"] = resp
                hb_state["last_evt_ts"] = time.monotonic()
            submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, "Start Speed 5 event-driven daemon")
            print(f"[REACTOR] SSE connected, Speed 5 running (mode={mode}, brain={brain_label}, heartbeat={heartbeat_sec:.0f}s)...", flush=True)

            while not hb_state["stop"]:
                try:
                    raw_line = resp.readline()
                except (TimeoutError, socket.timeout):
                    with hb_lock:
                        stall = hb_state["stall_payload"]
                    if stall is not None:
                        wake_reason = "HEARTBEAT_STALL"
                        wake_payload = stall
                        print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                        break
                    continue
                except Exception:
                    with hb_lock:
                        stall = hb_state["stall_payload"]
                    if stall is not None:
                        wake_reason = "HEARTBEAT_STALL"
                        wake_payload = stall
                        print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                    break
                if not raw_line:
                    with hb_lock:
                        stall = hb_state["stall_payload"]
                    if stall is not None:
                        wake_reason = "HEARTBEAT_STALL"
                        wake_payload = stall
                        print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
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
                    hb_state["unpause_tried"] = False

                ev_name = str(bus_ev.get("event") or "")
                p = bus_ev.get("payload") or {}
                date = str(p.get("date") or "")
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
                    if not save_now.startswith("eu5_ono_"):
                        save_now = f"eu5_ono_{save_now}"
                    sres, s_err = pause_and_save(save_now, f"Directive save {save_now}")
                    acts.append(f"save:{save_now}(+{s_err}e)")
                    if s_err <= 30:
                        last_err = error_log_lines()
                    submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, "Resume after directive save")
                    directive["save_now"] = ""
                    dirty = True

                if dirty:
                    save_directive(directive)

                if directive.get("pause"):
                    with hb_lock:
                        hb_state["paused_by_directive"] = True
                    submit_action("time", {"type": "control_time", "pause": True}, "Pause per directive")
                    print(f"[DIRECTIVE] Paused at {date}", flush=True)
                    if mode == "watch":
                        wake_reason = "DIRECTIVE_PAUSE"
                        wake_payload = {"date": date}
                        break
                    continue
                with hb_lock:
                    hb_state["paused_by_directive"] = False

                focus = str(directive.get("focus") or "domestic_then_expand").lower()
                if focus == "aggressive_state_building":
                    in_domestic = False
                else:
                    in_domestic = (focus == "domestic") or (focus == "domestic_then_expand" and not bool(directive.get("auto_colonize", False)))

                # Instant sub-second reflexes for crisis events
                if ev_name in ("war_declared", "civil_war_start"):
                    lres = submit_action("military", {"type": "raise_all_levies", "unit_type": "army"}, f"Instant levy raise on {ev_name}")
                    acts.append(f"levy:{lres.get('status')}")
                    acts.extend(consult_brain(ev_name, directive))
                    print(f"[EVT | {ev_name} | {date}] err={err_now}(+{err_delta}) acts={acts}", flush=True)
                    append_event_log({"event": ev_name, "date": date, "payload": p, "acts": acts, "err_delta": err_delta})
                    if mode == "watch":
                        wake_reason = ev_name.upper()
                        wake_payload = {"date": date, "payload": p, "acts": acts}
                        break
                    continue

                if ev_name in ("civil_war_won", "ruler_death", "location_owner_changed", "charter_finished", "parliament_started", "parliament_passed"):
                    refresh_overview_bundle(need_strat=(ev_name in ("location_owner_changed", "charter_finished", "civil_war_won")))
                    if ev_name in ("civil_war_won", "ruler_death"):
                        acts.extend(ensure_cabinet_for_stability(cached_ov, parse_num(cached_ov.get("stability")), f"Refill cabinet after {ev_name}"))
                    if ev_name in ("civil_war_won", "ruler_death", "location_owner_changed", "charter_finished", "parliament_started"):
                        acts.extend(consult_brain(ev_name, directive))
                    print(f"[EVT | {ev_name} | {date}] err={err_now}(+{err_delta}) acts={acts}", flush=True)
                    append_event_log({"event": ev_name, "date": date, "payload": p, "acts": acts, "err_delta": err_delta})
                    if mode == "watch" and ev_name in ("civil_war_won", "ruler_death", "location_owner_changed", "charter_finished"):
                        wake_reason = ev_name.upper()
                        wake_payload = {"date": date, "payload": p, "acts": acts}
                        break
                    continue

                if ev_name == "monthly_pulse":
                    monthly_count += 1
                    inline_empty = (parse_num(p.get("gold")) == 0.0 and parse_num(p.get("locs")) == 0.0)
                    need_refresh = (
                        monthly_count == 1
                        or (inline_empty and monthly_count % 3 == 0)
                        or (monthly_count % 12 == 0)
                    )
                    if need_refresh or not cached_ov:
                        refresh_overview_bundle(need_strat=(not in_domestic))

                    if inline_empty and cached_ov:
                        gold = parse_num(cached_ov.get("gold"))
                        inc = parse_num(cached_ov.get("income"))
                        stab = parse_num(cached_ov.get("stability"))
                        levy = parse_num(cached_ov.get("levy_power"))
                        coh = cached_ov.get("tribal_cohesion", "?")
                        locs_cnt = cached_ov.get("owned_locations", "?")
                        pop = cached_ov.get("pop", "?")
                        res_act = cached_ov.get("research_active", "?")
                    else:
                        gold = parse_num(p.get("gold"))
                        inc = parse_num(p.get("inc"))
                        stab = parse_num(p.get("stab"))
                        levy = parse_num(p.get("levy"))
                        coh = p.get("coh", "?")
                        locs_cnt = p.get("locs", "?")
                        pop = p.get("pop", "?")
                        res_act = p.get("res", "?")

                    avg_sat, avg_tgt, _ = compute_estate_health(cached_ov)

                    # Milestones
                    crossed_stab = None
                    if prev_stab is not None:
                        for m in STAB_MILESTONES:
                            if prev_stab < m <= stab:
                                crossed_stab = m
                    crossed_gold = None
                    if prev_gold is not None:
                        for m in GOLD_MILESTONES:
                            if prev_gold < m <= gold:
                                crossed_gold = m
                    prev_stab = stab
                    prev_gold = gold

                    # Stage A: keep cabinet locked on stabilize_country until stab >= 52
                    if need_refresh and in_domestic:
                        acts.extend(ensure_cabinet_for_stability(cached_ov, stab, f"Stability lock check {date}"))
                        acts.append(f"est:{avg_sat*100:.0f}%/{avg_tgt*100:.0f}%")

                    # Aggressive state-building: lock reform cabinet + treasury war-chest saver
                    if need_refresh and focus == "aggressive_state_building" and cached_ov:
                        acts.extend(ensure_reform_cabinet_and_treasury(cached_ov, focus, state_flags, date))

                    # Stage A -> B Gate (DOMESTIC -> EXPAND)
                    stab_ok = (stab >= 50.0) or (stab >= 48.0 and gold >= 400.0)
                    fiscal_ok = (inc >= 0.15 and gold >= 100.0) or (inc >= 0.0 and gold >= 300.0)
                    if in_domestic and focus == "domestic_then_expand" and stab_ok and fiscal_ok and levy >= 0.05:
                        if not need_refresh:
                            refresh_overview_bundle(need_strat=True)
                            avg_sat, avg_tgt, _ = compute_estate_health(cached_ov)
                        if avg_sat >= 0.50 and avg_tgt >= 0.55:
                            tag_s = str(cached_ov.get("tag") or p.get("tag") or "ono").lower()
                            ms_name = f"eu5_{tag_s}_domestic_ok_{year}"
                            _, s_err = pause_and_save(ms_name, f"Domestic loop ready {year}")
                            if s_err <= 30:
                                last_err = error_log_lines()
                            for sys_name in EXPANSION_SYSTEMS:
                                submit_action("economy", {"type": "set_automated_system", "system": sys_name, "activate": True}, f"Unlock {sys_name}")
                            directive["auto_colonize"] = True
                            directive["auto_war"] = True
                            save_directive(directive)
                            in_domestic = False
                            acts.append(f"PHASE_UNLOCK_EXPAND({ms_name})")
                            print(
                                f"[PHASE SHIFT] DOMESTIC -> EXPAND unlocked at {date}! "
                                f"stab={stab:.0f} sat={avg_sat*100:.0f}%/{avg_tgt*100:.0f}% gold={gold:.2f} inc={inc:.3f} levy={levy:.4f}",
                                flush=True,
                            )
                            submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, "Resume Speed 5 after phase shift")
                            acts.extend(consult_brain("domestic_loop_ready", directive))
                            if mode == "watch":
                                wake_reason = "DOMESTIC_LOOP_READY"
                                wake_payload = {"date": date, "stab": stab, "gold": gold, "inc": inc, "levy": levy, "save": ms_name}

                    # Periodic Gemini brain strategic check
                    brain_acts: list[str] = []
                    if monthly_count == 1 or (brain_every_months > 0 and monthly_count % brain_every_months == 0):
                        brain_acts = consult_brain(f"periodic_{monthly_count}m", directive)
                        acts.extend(brain_acts)

                    # Aggressive state-building engine (Tribe -> Monarchy + IRO_f check every 6 months)
                    if focus == "aggressive_state_building" and (monthly_count == 1 or monthly_count % 6 == 0):
                        if not cached_ov:
                            refresh_overview_bundle(need_strat=False)
                        sb_acts, sb_milestone = try_state_building_step(cached_ov, year, state_flags)
                        acts.extend(sb_acts)
                        if sb_milestone:
                            _, s_err = pause_and_save(sb_milestone, f"State-building milestone {sb_milestone}")
                            if s_err <= 30:
                                last_err = error_log_lines()
                            last_checkpoint_save = f"{sb_milestone}.eu5"
                            acts.append(f"save:{sb_milestone}(+{s_err}e)")
                            print(f"[MILESTONE] {sb_milestone} saved (+{s_err}e)!", flush=True)
                            submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, "Resume Speed 5 after milestone")

                    # Stage B deterministic snowball (runs cleanly every 6 months; avoids duplicate same-month spends)
                    if not in_domestic and monthly_count % 6 == 0:
                        refresh_overview_bundle(need_strat=True)
                        brain_spent_primary = any(
                            a.startswith(("rank:", "road:", "charter:", "war:")) for a in brain_acts
                        )
                        d_acts, last_peace_month = deterministic_expand_step(
                            cached_ov, cached_locs, cached_strat, directive,
                            tried_provs, built_roads, spy_count, cb_targets,
                            last_peace_month, monthly_count,
                            skip_primary_spend=brain_spent_primary,
                            state_flags=state_flags,
                        )
                        acts.extend(d_acts)

                    # Clean pause-around periodic checkpoint save
                    if save_every > 0 and year > 0 and year >= last_save_year + save_every:
                        tag_s = str(cached_ov.get("tag") or p.get("tag") or "ono").lower()
                        snap_name = f"eu5_{tag_s}_cp_{year}"
                        sres, s_err = pause_and_save(snap_name, f"Checkpoint {year}")
                        if sres.get("status") == "executed_acked":
                            last_save_year = year
                            last_checkpoint_save = f"{snap_name}.eu5"
                            acts.append(f"save:{snap_name}(+{s_err}e)")
                            if s_err <= 30:
                                last_err = error_log_lines()
                            if wake_reason is None:
                                submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, "Resume Speed 5 after checkpoint")

                    # Exact 10-year decade progress report event file (1360, 1370, 1380, ...)
                    cur_decade = (year // 10) * 10 if year > 0 else 0
                    if last_reported_decade == 0 and cur_decade > 0:
                        last_reported_decade = cur_decade
                    elif cur_decade > last_reported_decade:
                        last_reported_decade = cur_decade
                        refresh_overview_bundle(need_strat=True)
                        d_sat, d_tgt, _ = compute_estate_health(cached_ov)
                        drep = write_decade_report(
                            cur_decade,
                            date,
                            "DOMESTIC" if in_domestic else "EXPAND",
                            cached_ov,
                            cached_locs,
                            cached_strat,
                            d_sat,
                            d_tgt,
                            last_checkpoint_save,
                        )
                        print(
                            f"[DECADE REPORT] year={cur_decade} date={date} phase={drep['phase']} "
                            f"locs={drep['locs']} pop={drep['pop']} gold={drep['gold']} inc={drep['income']} "
                            f"stab={drep['stab']} est={d_sat*100:.0f}%/{d_tgt*100:.0f}% levy={drep['levy']} "
                            f"wars={len(drep['wars'])} charters={drep['charters']} save={last_checkpoint_save}",
                            flush=True,
                        )

                    elapsed = time.time() - t_start
                    mpm = (monthly_count / (elapsed / 60.0)) if elapsed > 3.0 else 0.0
                    phase_str = "DOMESTIC" if in_domestic else "EXPAND"
                    print(
                        f"[EVT | monthly | {date}] locs={locs_cnt} pop={pop} gold={gold:.2f} inc={inc:.3f} "
                        f"stab={stab:.0f} coh={coh} est={avg_sat*100:.0f}%/{avg_tgt*100:.0f}% "
                        f"levy={levy:.4f} res={res_act} phase={phase_str} mpm={mpm:.1f} "
                        f"err={err_now}(+{err_delta}) acts={acts}",
                        flush=True,
                    )
                    append_event_log({
                        "event": ev_name, "month_idx": monthly_count, "date": date,
                        "phase": phase_str, "gold": gold, "inc": inc, "stab": stab,
                        "levy": levy, "locs": locs_cnt, "pop": pop,
                        "acts": acts, "err_delta": err_delta,
                    })

                    if wake_reason is None and mode == "watch":
                        if crossed_stab is not None:
                            wake_reason = f"STAB_MILESTONE_{int(crossed_stab)}"
                            wake_payload = {"date": date, "stab": stab, "gold": gold, "inc": inc, "levy": levy}
                        elif crossed_gold is not None:
                            wake_reason = f"GOLD_MILESTONE_{int(crossed_gold)}"
                            wake_payload = {"date": date, "stab": stab, "gold": gold, "inc": inc, "levy": levy}
                        elif max_months > 0 and monthly_count >= max_months:
                            wake_reason = "MAX_MONTHS_REACHED"
                            wake_payload = {"date": date, "months": monthly_count, "stab": stab, "gold": gold, "inc": inc, "levy": levy}

                    if wake_reason is not None:
                        print(f"[WAKE] {json.dumps({'reason': wake_reason, **wake_payload}, ensure_ascii=False)}", flush=True)
                        break

        return 0
    finally:
        with hb_lock:
            hb_state["stop"] = True
        if pause_on_exit:
            submit_action("time", {"type": "control_time", "pause": True}, "Pause on reactor exit")
        api("PUT", "/api/v1/policy", orig_pol)
        print(
            f"[REACTOR EXIT] reason={wake_reason} months={monthly_count} elapsed={time.time()-t_start:.1f}s "
            f"err={error_log_lines()} dbg={debug_log_bytes()}B policy_restored={orig_pol['level']}",
            flush=True,
        )


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", choices=["watch", "daemon"], default="daemon")
    ap.add_argument("--max-months", type=int, default=0)
    ap.add_argument("--save-every", type=int, default=10)
    ap.add_argument("--max-err-delta", type=int, default=60)
    ap.add_argument("--heartbeat-sec", type=float, default=20.0)
    ap.add_argument("--use-gemini", action="store_true", default=True)
    ap.add_argument("--no-gemini", action="store_true")
    ap.add_argument("--gemini-model", default=GEMINI_DEFAULT_MODEL)
    ap.add_argument("--brain-every-months", type=int, default=6)
    ap.add_argument("--no-pause-on-exit", action="store_true")
    args = ap.parse_args()
    use_gem = args.use_gemini and (not args.no_gemini)
    raise SystemExit(
        run_reactor(
            args.mode,
            args.max_months,
            args.save_every,
            args.max_err_delta,
            not args.no_pause_on_exit,
            args.heartbeat_sec,
            use_gem,
            args.gemini_model,
            args.brain_every_months,
        )
    )


if __name__ == "__main__":
    main()
