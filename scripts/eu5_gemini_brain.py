"""Google Gemini Decision 2 Strategic Engine for EU5 via OpenRouter Decisions API.

Uses OpenRouter's dedicated Decisions API (`POST /api/v1/decisions`) with
`google/gemini-decision-2` (~400ms latency, 0 output tokens, ~$0.00004/call,
calibrated `choice`, `noul`, and `score` probability distributions).

Emergency fallback to `google/gemini-4-hydrogen` via chat completions only if
`/api/v1/decisions` fails transiently.

NEVER prints, logs, or embeds API key values.

Usage:
    python scripts/eu5_gemini_brain.py --smoke-test
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import pathlib
import re
import sys
import time
import urllib.error
import urllib.request
from typing import Any

sys.stdout.reconfigure(encoding="utf-8", errors="replace")

DEFAULT_MODEL = "google/gemini-decision-2"
FALLBACK_CHAT_MODEL = "google/gemini-4-hydrogen"
DECISIONS_URL = "https://openrouter.ai/api/v1/decisions"
CHAT_URL = "https://openrouter.ai/api/v1/chat/completions"
REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
LOCAL_KEY_POINTER = REPO_ROOT / "data" / "local_key_path.txt"
DEFAULT_KEY_FILE = REPO_ROOT / "openrouter_key.txt"
DECISION_LOG = REPO_ROOT / "data" / "ono_brain_decisions.jsonl"
EU5_API_BASE = os.environ.get("EU5_API_BASE", "http://127.0.0.1:7555")


def _parse_num(v: Any) -> float:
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


def _read_key_from_file(path: pathlib.Path) -> str | None:
    if not path.exists():
        return None
    raw = path.read_text(encoding="utf-8", errors="ignore")
    m = re.search(r"sk-or-v1-[0-9a-fA-F]{32,}", raw)
    return m.group(0) if m else None


def load_openrouter_key() -> str:
    env_k = os.environ.get("OPENROUTER_API_KEY", "").strip()
    if env_k.startswith("sk-or-v1-"):
        return env_k
    env_path = os.environ.get("OPENROUTER_KEY_FILE", "").strip()
    if env_path:
        found = _read_key_from_file(pathlib.Path(env_path))
        if found:
            return found
    if LOCAL_KEY_POINTER.exists():
        pointed = LOCAL_KEY_POINTER.read_text(encoding="utf-8", errors="ignore").strip()
        if pointed:
            found = _read_key_from_file(pathlib.Path(pointed))
            if found:
                return found
    found = _read_key_from_file(DEFAULT_KEY_FILE)
    if found:
        return found
    raise RuntimeError(
        "OpenRouter API key not found. Set OPENROUTER_API_KEY, OPENROUTER_KEY_FILE, "
        "or create data/local_key_path.txt / openrouter_key.txt."
    )


def _build_decision_questions(context: dict[str, Any]) -> tuple[dict[str, Any], dict[str, dict[str, Any]], dict[str, dict[str, Any]]]:
    """Dynamically constructs strictly legal & affordable `choice` menus and maps keys -> ActionKind."""
    phase = str(context.get("phase") or "DOMESTIC").upper()
    directive = context.get("directive") or {}
    focus = str(directive.get("focus") or "").lower()
    aggressive = focus == "aggressive_state_building"
    ov = context.get("overview") or {}
    gold = _parse_num(ov.get("gold"))
    stab = _parse_num(ov.get("stab"))
    diplomats = _parse_num(ov.get("diplomats"))
    our_pwr = _parse_num(ov.get("levy_power")) + _parse_num(ov.get("army_size"))
    army_size = _parse_num(ov.get("army_size"))
    wars = ov.get("active_wars") or []
    charters = ov.get("colonial_charters") or []
    cap_tag = str(ov.get("capital_tag") or "").strip()
    cap_rank = str(ov.get("capital_rank") or "").strip()
    gov_type = str(ov.get("gov_type") or "").strip()
    legitimacy = _parse_num(ov.get("legitimacy") or ov.get("coh"))
    cabinet_actions = [str(c.get("action") or "") for c in (ov.get("cabinet") or [])]
    has_strengthen = any(("强化政府" in a) or ("Strengthen" in a) for a in cabinet_actions)
    has_stab = any(("稳定" in a) or ("Stabilize" in a) for a in cabinet_actions)
    sb_state = context.get("state_building") or {}
    aristo_pushes = int(sb_state.get("aristo_pushes") or 0)
    centr_pushes = int(sb_state.get("centr_pushes") or 0)
    in_confederation = bool(sb_state.get("in_confederation"))
    is_tribe = gov_type in ("部落", "Tribe", "tribe")
    uncol_provs = list(context.get("uncolonized_neighbor_provinces") or [])
    road_cands = list(context.get("owned_road_candidates") or [])
    nbrs = list(context.get("neighbor_countries") or [])

    colonize_min_gold = 80.0 if aggressive else 110.0
    road_min_gold = 180.0 if aggressive else 240.0
    war_min_gold = 80.0 if aggressive else 200.0
    war_ratio = 1.05 if aggressive else 1.25

    primary_criteria: dict[str, str] = {
        "hold_and_save": "Take no manual primary action; let EU5 accumulate treasury/stability/cohesion (preferred when gold < 80g and cabinet is already on target).",
    }
    primary_map: dict[str, dict[str, Any]] = {}
    if not has_stab:
        primary_criteria["stabilize_cabinet"] = f"Assign cabinet to stabilize_country (current stability={stab:.0f}; preferred when stability < 55 and no slot is stabilizing)."
        primary_map["stabilize_cabinet"] = {"type": "assign_cabinet", "action_id": "stabilize_country"}
    if is_tribe and legitimacy < 82.0 and not has_strengthen:
        primary_criteria["strengthen_government"] = (
            f"Assign cabinet to strengthen_government (+0.10/mo tribal_cohesion/legitimacy; current={legitimacy:.1f}; "
            "HIGHEST PRIORITY when Tribe and legitimacy < 82 so tribal_to_monarchy can unlock)."
        )
        primary_map["strengthen_government"] = {"type": "assign_cabinet", "action_id": "strengthen_government"}
    if is_tribe and aggressive and aristo_pushes < 6:
        primary_criteria["push_aristocracy"] = (
            f"Push societal value aristocracy_vs_plutocracy by -5 toward -25 (pushes_done={aristo_pushes}/6; unlocks tribal_to_monarchy)."
        )
        primary_map["push_aristocracy"] = {
            "type": "change_societal_value",
            "value_type": "aristocracy_vs_plutocracy",
            "delta": -5.0,
        }
    if is_tribe and aggressive and centr_pushes < 6:
        primary_criteria["push_centralization"] = (
            f"Push societal value centralization_vs_decentralization by -5 toward < 0 (pushes_done={centr_pushes}/6; unlocks tribal_to_monarchy)."
        )
        primary_map["push_centralization"] = {
            "type": "change_societal_value",
            "value_type": "centralization_vs_decentralization",
            "delta": -5.0,
        }
    if cap_tag and stab >= (45.0 if aggressive else 50.0):
        primary_criteria["develop_capital"] = f"Assign cabinet to develop_province on capital {cap_tag} (preferred when stability >= {'45' if aggressive else '55'})."
        primary_map["develop_capital"] = {"type": "assign_cabinet", "action_id": "develop_province", "target_location": cap_tag}

    if phase != "DOMESTIC" and not charters and gold >= colonize_min_gold:
        for pd in uncol_provs[:4]:
            k = f"colonize:{pd}"
            primary_criteria[k] = f"Launch colonial charter in uncolonized neighbor province {pd} to expand territory."
            primary_map[k] = {"type": "create_colonial_charter", "province_definition": pd}

    if cap_tag and cap_rank in ("乡村", "Rural Settlement") and gold >= 420.0:
        k = f"upgrade_town:{cap_tag}"
        primary_criteria[k] = f"Upgrade capital {cap_tag} from Rural Settlement to Town (costs ~400g, boosts tax/market/buildings)."
        primary_map[k] = {"type": "upgrade_location_rank", "location": cap_tag, "rank": "town"}
    elif cap_tag and cap_rank in ("城镇", "Town") and gold >= 1000.0:
        k = f"upgrade_city:{cap_tag}"
        primary_criteria[k] = f"Upgrade capital {cap_tag} from Town to City (high long-term economic & control boost)."
        primary_map[k] = {"type": "upgrade_location_rank", "location": cap_tag, "rank": "city"}

    if cap_tag and gold >= road_min_gold:
        for nt in road_cands[:3]:
            k = f"build_road:{cap_tag}->{nt}"
            primary_criteria[k] = f"Construct gravel road between capital {cap_tag} and owned neighbor {nt} (boosts proximity/control)."
            primary_map[k] = {"type": "construct_road", "from": cap_tag, "to": nt, "road_type": "gravel_road"}

    if phase != "DOMESTIC" and not wars and gold >= war_min_gold:
        for c in nbrs[:4]:
            tag = str(c.get("tag") or "").upper()
            if is_tribe and in_confederation and tag in ("GYO", "ONY"):
                continue
            their_pwr = _parse_num(c.get("levy_power")) + _parse_num(c.get("army_size"))
            if tag and their_pwr > 0.0 and our_pwr >= their_pwr * war_ratio:
                k = f"declare_war:{tag}"
                primary_criteria[k] = f"Declare conquest war on weaker neighbor {tag} with cb_beaver_wars (our_pwr={our_pwr:.3f} vs their_pwr={their_pwr:.3f})."
                primary_map[k] = {"type": "declare_war", "target": tag, "cb": "cb_beaver_wars"}

    secondary_criteria: dict[str, str] = {
        "none": "No secondary diplomatic or military action needed right now.",
    }
    secondary_map: dict[str, dict[str, Any]] = {}
    if wars and army_size == 0.0:
        secondary_criteria["raise_levies"] = "Immediately raise all army levies to defend or fight the active war."
        secondary_map["raise_levies"] = {"type": "raise_all_levies", "unit_type": "army"}
    if wars:
        secondary_criteria["peace_suggest"] = "Suggest and send a peace treaty to close out the active war."
        secondary_map["peace_suggest"] = {"type": "peace_suggest_and_send"}
    if diplomats >= 2.0:
        for c in nbrs[:3]:
            tag = str(c.get("tag") or "").upper()
            if tag:
                sk = f"spy:{tag}"
                secondary_criteria[sk] = f"Build +10 spy network on neighbor {tag} to prepare casus belli."
                secondary_map[sk] = {"type": "add_spy_network", "target": tag, "value": 10.0}
    for c in nbrs[:3]:
        tag = str(c.get("tag") or "").upper()
        if tag:
            ck = f"cb:{tag}"
            secondary_criteria[ck] = f"Fabricate cb_beaver_wars casus belli against neighbor {tag}."
            secondary_map[ck] = {"type": "add_casus_belli", "target": tag, "cb": "cb_beaver_wars"}
    for c in nbrs[:2]:
        tag = str(c.get("tag") or "").upper()
        if tag:
            rk = f"rival:{tag}"
            secondary_criteria[rk] = f"Declare neighbor {tag} as rival (power projection/prestige)."
            secondary_map[rk] = {"type": "add_rival", "target": tag}

    questions: dict[str, Any] = {
        "primary_action": {
            "type": "choice",
            "instructions": (
                f"You are commanding ONO in EU5 (phase={phase}, focus={focus or 'balanced'}). "
                + (
                    "AGGRESSIVE STATE-BUILDING MODE: "
                    "(1) When Tribe and legitimacy/tribal_cohesion < 82, prioritize strengthen_government + keeping stability > 15 so tribal_to_monarchy fires (confederation blocks attacking GYO/ONY until Monarchy reform!). "
                    "(2) Accumulate treasury (hold_and_save) when gold < 80g instead of spamming redundant actions. "
                    "(3) Once Monarchy (out of confederation), aggressively colonize, build roads, and conquer GYO/ONY to form IRO_f."
                    if aggressive
                    else "Follow strict two-stage grand strategy: in DOMESTIC secure stability>=50, estate loyalty>=50%, "
                    "positive income, levies>=0.05; in EXPAND urbanize, build roads, chain colonial charters, "
                    "and defeat weaker neighbors. Pick the single highest-value legal primary action."
                )
            ),
            "criteria": primary_criteria,
        },
        "secondary_action": {
            "type": "choice",
            "instructions": "Pick the best optional secondary diplomatic/military support action (or 'none').",
            "criteria": secondary_criteria,
        },
        "ready_to_expand": {
            "type": "noul",
            "instructions": "Is ONO domestically stable and fiscally self-sustaining enough (stability >= 50, estate satisfaction >= 50%, positive income, levies > 0.05) to unlock territorial expansion?",
        },
        "crisis_level": {
            "type": "score",
            "instructions": "Assess current national crisis severity for ONO.",
            "criteria": [
                "0: Calm growth",
                "1: Minor dip (watch)",
                "2: Active war or low stability",
                "3: Severe emergency",
            ],
        },
    }
    return questions, primary_map, secondary_map


def _compact_state(context: dict[str, Any]) -> dict[str, Any]:
    ov = context.get("overview") or {}
    estates = [
        {
            "name": e.get("name"),
            "sat": e.get("satisfaction"),
            "tgt": e.get("target_satisfaction"),
            "pwr": e.get("power"),
        }
        for e in (ov.get("estates") or [])
    ]
    return {
        "trigger_event": context.get("trigger_event"),
        "phase": context.get("phase"),
        "date": ov.get("date"),
        "gold": ov.get("gold"),
        "income": ov.get("income"),
        "est_trade_tax": ov.get("est_trade_tax"),
        "stability": ov.get("stab"),
        "cohesion": ov.get("coh"),
        "pop": ov.get("pop"),
        "owned_locations_count": ov.get("locs"),
        "levy_power": ov.get("levy_power"),
        "army_size": ov.get("army_size"),
        "diplomats": ov.get("diplomats"),
        "capital_tag": ov.get("capital_tag"),
        "capital_rank": ov.get("capital_rank"),
        "gov_type": ov.get("gov_type"),
        "legitimacy": ov.get("legitimacy"),
        "state_building": context.get("state_building") or {},
        "in_confederation": bool((context.get("state_building") or {}).get("in_confederation")),
        "research": ov.get("research_name"),
        "cabinet": [c.get("action") for c in (ov.get("cabinet") or [])],
        "estates": estates,
        "active_charters": len(ov.get("colonial_charters") or []),
        "active_wars": ov.get("active_wars") or [],
        "owned_locations": context.get("owned_locations") or [],
        "uncolonized_neighbor_provinces": context.get("uncolonized_neighbor_provinces") or [],
        "owned_road_candidates": context.get("owned_road_candidates") or [],
        "neighbor_countries": context.get("neighbor_countries") or [],
        "recent_actions": (context.get("recent_actions") or [])[-8:],
    }


def _call_decisions_api(key: str, model: str, state: dict[str, Any], questions: dict[str, Any], timeout: float) -> tuple[dict[str, Any], int]:
    body = {
        "model": model,
        "state": json.dumps(state, ensure_ascii=False),
        "questions": questions,
    }
    req = urllib.request.Request(
        DECISIONS_URL,
        data=json.dumps(body).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {key}",
            "Content-Type": "application/json",
            "HTTP-Referer": "https://localhost/eu5-api",
            "X-Title": "eu5-api-autonomous-commander",
        },
        method="POST",
    )
    t0 = time.time()
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    return data, int((time.time() - t0) * 1000)


def _call_chat_fallback(key: str, state: dict[str, Any], primary_map: dict[str, dict[str, Any]], timeout: float) -> tuple[dict[str, Any], int]:
    prompt = (
        "Pick the single best key from allowed_keys (or 'hold_and_save') for ONO in EU5. "
        'Return JSON: {"choice":"<key>","reasoning":"<1 sentence zh-TW>"}.'
    )
    body = {
        "model": FALLBACK_CHAT_MODEL,
        "temperature": 0.1,
        "max_tokens": 200,
        "response_format": {"type": "json_object"},
        "messages": [
            {"role": "system", "content": prompt},
            {"role": "user", "content": json.dumps({"state": state, "allowed_keys": list(primary_map.keys()) + ["hold_and_save"]}, ensure_ascii=False)},
        ],
    }
    req = urllib.request.Request(
        CHAT_URL,
        data=json.dumps(body).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {key}",
            "Content-Type": "application/json",
            "HTTP-Referer": "https://localhost/eu5-api",
            "X-Title": "eu5-api-autonomous-commander",
        },
        method="POST",
    )
    t0 = time.time()
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    latency_ms = int((time.time() - t0) * 1000)
    txt = (((data.get("choices") or [{}])[0]).get("message") or {}).get("content") or "{}"
    parsed = json.loads(txt.strip().strip("`"))
    return {"model": data.get("model", FALLBACK_CHAT_MODEL), "parsed": parsed, "usage": data.get("usage") or {}}, latency_ms


def decide_with_gemini_decision(
    context: dict[str, Any],
    model: str = DEFAULT_MODEL,
    timeout: float = 15.0,
) -> dict[str, Any]:
    key = load_openrouter_key()
    state = _compact_state(context)
    questions, primary_map, secondary_map = _build_decision_questions(context)

    try:
        res, latency_ms = _call_decisions_api(key, model, state, questions, timeout)
        ans = res.get("answers") or {}
        pa = ans.get("primary_action") or {}
        sa = ans.get("secondary_action") or {}
        re_exp = ans.get("ready_to_expand") or {}
        cr = ans.get("crisis_level") or {}

        p_choice = str(pa.get("choice") or "hold_and_save")
        p_conf = float(pa.get("confidence") or 0.0)
        s_choice = str(sa.get("choice") or "none")
        s_conf = float(sa.get("confidence") or 0.0)
        expand_prob = float(re_exp.get("noul") or 0.0)
        crisis_score = float(cr.get("score") or 0.0)
        cost = float((res.get("usage") or {}).get("cost") or 0.0)

        actions: list[dict[str, Any]] = []
        if p_choice != "hold_and_save" and p_conf >= 0.35 and p_choice in primary_map:
            actions.append(primary_map[p_choice])
        if s_choice != "none" and s_conf >= 0.45 and s_choice in secondary_map:
            actions.append(secondary_map[s_choice])

        reasoning = (
            f"主決策={p_choice}({p_conf*100:.0f}%) | 輔決策={s_choice}({s_conf*100:.0f}%) "
            f"| 擴張就緒度={expand_prob*100:.0f}% | 危機分={crisis_score:.2f}"
        )
        rec = {
            "ts": dt.datetime.now(dt.timezone.utc).isoformat(),
            "date": state.get("date"),
            "event": context.get("trigger_event"),
            "phase": context.get("phase"),
            "model": str(res.get("model") or model),
            "latency_ms": latency_ms,
            "cost": cost,
            "primary_choice": p_choice,
            "primary_conf": round(p_conf, 4),
            "secondary_choice": s_choice,
            "secondary_conf": round(s_conf, 4),
            "ready_to_expand_prob": round(expand_prob, 4),
            "crisis_score": round(crisis_score, 4),
            "reasoning": reasoning,
            "actions": actions,
        }
    except Exception as dec_err:
        fb, latency_ms = _call_chat_fallback(key, state, primary_map, timeout=20.0)
        ch = str((fb.get("parsed") or {}).get("choice") or "hold_and_save")
        rs = str((fb.get("parsed") or {}).get("reasoning") or f"Decisions API fallback: {dec_err}")
        actions = [primary_map[ch]] if ch in primary_map else []
        rec = {
            "ts": dt.datetime.now(dt.timezone.utc).isoformat(),
            "date": state.get("date"),
            "event": context.get("trigger_event"),
            "phase": context.get("phase"),
            "model": str(fb.get("model") or FALLBACK_CHAT_MODEL),
            "latency_ms": latency_ms,
            "cost": float((fb.get("usage") or {}).get("cost") or 0.0),
            "primary_choice": ch,
            "reasoning": f"[fallback] {rs}",
            "actions": actions,
        }

    DECISION_LOG.parent.mkdir(parents=True, exist_ok=True)
    with DECISION_LOG.open("a", encoding="utf-8") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")
    return rec


# Alias for seamless compatibility with eu5_event_reactor.py
decide_with_gemini = decide_with_gemini_decision


def _smoke_test(model: str) -> int:
    with urllib.request.urlopen(f"{EU5_API_BASE}/api/v1/live/briefing?limit=10", timeout=15) as r:
        brief = json.loads(r.read().decode("utf-8"))
    ov = brief.get("overview") or {}
    strat = brief.get("strategic") or {}
    locs = (brief.get("top_locations") or {}).get("locations") or []
    ctx = {
        "trigger_event": "smoke_test",
        "phase": "DOMESTIC",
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
            "research_name": ov.get("research_name"),
            "cabinet": ov.get("cabinet"),
            "estates": ov.get("estates"),
            "colonial_charters": ov.get("colonial_charters") or [],
            "active_wars": strat.get("wars") or [],
        },
        "owned_locations": [
            {"tag": l.get("tag"), "pop": l.get("pop"), "dev": l.get("dev"), "control": l.get("control"), "raw_material": l.get("raw_material")}
            for l in locs
        ],
        "uncolonized_neighbor_provinces": ["wyoming_province"],
        "owned_road_candidates": ["oswego", "otsiningo"],
        "neighbor_countries": strat.get("neighbor_countries") or [],
        "recent_actions": [],
    }
    res = decide_with_gemini_decision(ctx, model=model)
    print(json.dumps(res, ensure_ascii=False, indent=2))
    return 0


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--smoke-test", action="store_true")
    ap.add_argument("--model", default=DEFAULT_MODEL)
    args = ap.parse_args()
    if args.smoke_test:
        raise SystemExit(_smoke_test(args.model))


if __name__ == "__main__":
    main()
