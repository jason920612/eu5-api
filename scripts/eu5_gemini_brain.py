"""Google Gemini Decision 2 Strategic Engine for EU5 via OpenRouter Decisions API.

Pure model-driven architecture: ZERO hardcoded strategy thresholds or overrides.
Every legal game action is exposed with rich factual context; any `choice` or `noul`
toggle whose calibrated probability is >= DECISION_THRESHOLD (0.50) executes.

Uses OpenRouter's dedicated Decisions API (`POST /api/v1/decisions`) with
`google/gemini-decision-2` (~400-650ms latency, 0 output tokens, ~$0.00015/call).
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
DECISION_THRESHOLD = 0.50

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


def _build_decision_questions(
    context: dict[str, Any],
) -> tuple[dict[str, Any], dict[str, dict[str, Any]], dict[str, dict[str, Any]]]:
    """Expose every legal game action & toggle with factual context; zero hardcoded strategy rules."""
    directive = context.get("directive") or {}
    focus = str(directive.get("focus") or "balanced")
    target_country = str(directive.get("target_country") or "").strip().upper()
    ov = context.get("overview") or {}
    my_tag = str(ov.get("tag") or "ONO").upper()
    gold = _parse_num(ov.get("gold"))
    stab = _parse_num(ov.get("stab"))
    legitimacy = _parse_num(ov.get("legitimacy") or ov.get("coh"))
    our_pwr = _parse_num(ov.get("levy_power")) + _parse_num(ov.get("army_size"))
    army_size = _parse_num(ov.get("army_size"))
    wars = ov.get("active_wars") or []
    charters = ov.get("colonial_charters") or []
    cap_tag = str(ov.get("capital_tag") or "").strip()
    cap_rank = str(ov.get("capital_rank") or "").strip()
    gov_type = str(ov.get("gov_type") or "").strip()
    is_tribe = gov_type in ("部落", "Tribe", "tribe")
    sb_state = context.get("state_building") or {}
    in_confederation = bool(sb_state.get("in_confederation"))
    aristo_pushes = int(sb_state.get("aristo_pushes") or 0)
    centr_pushes = int(sb_state.get("centr_pushes") or 0)
    est_gold = sum(
        _parse_num(e.get("gold"))
        for e in (ov.get("estates") or [])
        if str(e.get("name") or "") not in ("王室", "Crown")
    )
    uncol_provs = list(context.get("uncolonized_neighbor_provinces") or [])
    road_cands = list(context.get("owned_road_candidates") or [])
    nbrs = list(context.get("neighbor_countries") or [])

    primary_criteria: dict[str, str] = {
        "hold": "Take no manual primary action this cycle; let EU5 native systems run.",
        "stabilize_cabinet": f"Assign a cabinet slot to stabilize_country (current stability={stab:.1f}).",
        "strengthen_government": f"Assign a cabinet slot to strengthen_government (+0.10/mo legitimacy/tribal_cohesion; current={legitimacy:.1f}).",
    }
    primary_map: dict[str, dict[str, Any]] = {
        "stabilize_cabinet": {"type": "assign_cabinet", "action_id": "stabilize_country"},
        "strengthen_government": {"type": "assign_cabinet", "action_id": "strengthen_government"},
    }

    if cap_tag:
        primary_criteria["develop_capital"] = f"Assign a cabinet slot to develop_province on capital {cap_tag} (boosts dev/tax/growth)."
        primary_map["develop_capital"] = {"type": "assign_cabinet", "action_id": "develop_province", "target_location": cap_tag}

    if is_tribe:
        primary_criteria["push_aristocracy"] = (
            f"Shift societal value aristocracy_vs_plutocracy by -10 toward < -25 "
            f"(needed for tribal_to_monarchy; pushes_so_far={aristo_pushes})."
        )
        primary_map["push_aristocracy"] = {
            "type": "change_societal_value",
            "value_type": "aristocracy_vs_plutocracy",
            "delta": -10.0,
        }
        primary_criteria["push_centralization"] = (
            f"Shift societal value centralization_vs_decentralization by -10 toward < 0 "
            f"(needed for tribal_to_monarchy; pushes_so_far={centr_pushes})."
        )
        primary_map["push_centralization"] = {
            "type": "change_societal_value",
            "value_type": "centralization_vs_decentralization",
            "delta": -10.0,
        }
        primary_criteria["reform_to_monarchy"] = (
            f"Execute guarded tribal_to_monarchy reform if all vanilla requirements pass "
            f"(current gov={gov_type}, legitimacy={legitimacy:.1f}, stability={stab:.1f})."
        )
        primary_map["reform_to_monarchy"] = {"type": "reform_to_monarchy"}

    if my_tag != "IRO":
        primary_criteria["form_iroquois"] = (
            "Execute guarded form_country = IRO_f (Iroquois Confederacy Kingdom) if can_form passes "
            "(requires >=80% of the 5 core Haudenosaunee provinces)."
        )
        primary_map["form_iroquois"] = {"type": "form_iroquois"}

    if cap_tag and cap_rank in ("乡村", "Rural Settlement"):
        primary_criteria[f"upgrade_town:{cap_tag}"] = (
            f"Upgrade capital {cap_tag} from Rural Settlement to Town (typical cost ~400g; current gold={gold:.2f})."
        )
        primary_map[f"upgrade_town:{cap_tag}"] = {"type": "upgrade_location_rank", "location": cap_tag, "rank": "town"}
    elif cap_tag and cap_rank in ("城镇", "Town"):
        primary_criteria[f"upgrade_city:{cap_tag}"] = (
            f"Upgrade capital {cap_tag} from Town to City (typical cost ~1000g; current gold={gold:.2f})."
        )
        primary_map[f"upgrade_city:{cap_tag}"] = {"type": "upgrade_location_rank", "location": cap_tag, "rank": "city"}

    if cap_tag:
        for nt in road_cands[:3]:
            k = f"build_road:{cap_tag}->{nt}"
            primary_criteria[k] = f"Construct gravel road between {cap_tag} and owned neighbor {nt} (typical cost ~145g; current gold={gold:.2f})."
            primary_map[k] = {"type": "construct_road", "from": cap_tag, "to": nt, "road_type": "gravel_road"}

    if not charters:
        for pd in uncol_provs[:4]:
            k = f"colonize:{pd}"
            primary_criteria[k] = f"Launch colonial charter in uncolonized neighbor province {pd} (current gold={gold:.2f})."
            primary_map[k] = {"type": "create_colonial_charter", "province_definition": pd}

    if est_gold > 0.0:
        primary_criteria["take_estate_loan"] = (
            f"Borrow 80g estate loan at 5% interest for 60 months (current gold={gold:.2f}, total estate gold={est_gold:.1f})."
        )
        primary_map["take_estate_loan"] = {"type": "take_estate_loan", "amount": 80.0, "interest": 0.05, "months": 60}

    if not wars:
        for c in nbrs[:4]:
            tag = str(c.get("tag") or "").upper()
            if not tag:
                continue
            their_pwr = _parse_num(c.get("levy_power")) + _parse_num(c.get("army_size"))
            confed_note = " (NOTE: Tribe in Haudenosaunee confederation cannot declare war on fellow members)" if (is_tribe and in_confederation) else ""
            k = f"declare_war:{tag}"
            primary_criteria[k] = (
                f"Declare conquest war on {tag} using cb_beaver_wars "
                f"(our_pwr={our_pwr:.3f} vs their_pwr={their_pwr:.3f}, gold={gold:.2f}){confed_note}."
            )
            primary_map[k] = {"type": "declare_war", "target": tag, "cb": "cb_beaver_wars"}

    secondary_criteria: dict[str, str] = {
        "none": "No secondary diplomatic or military support action needed right now.",
    }
    secondary_map: dict[str, dict[str, Any]] = {}
    if wars and army_size == 0.0:
        secondary_criteria["raise_levies"] = "Raise all army levies for the active war."
        secondary_map["raise_levies"] = {"type": "raise_all_levies", "unit_type": "army"}
    if wars:
        secondary_criteria["peace_suggest"] = "Suggest and send a peace treaty for the active war."
        secondary_map["peace_suggest"] = {"type": "peace_suggest_and_send"}
    for c in nbrs[:3]:
        tag = str(c.get("tag") or "").upper()
        if not tag:
            continue
        secondary_criteria[f"spy:{tag}"] = f"Build +10 spy network on neighbor {tag}."
        secondary_map[f"spy:{tag}"] = {"type": "add_spy_network", "target": tag, "value": 10.0}
        secondary_criteria[f"cb:{tag}"] = f"Fabricate cb_beaver_wars casus belli against neighbor {tag}."
        secondary_map[f"cb:{tag}"] = {"type": "add_casus_belli", "target": tag, "cb": "cb_beaver_wars"}
    for c in nbrs[:2]:
        tag = str(c.get("tag") or "").upper()
        if not tag:
            continue
        secondary_criteria[f"rival:{tag}"] = f"Declare neighbor {tag} as rival."
        secondary_map[f"rival:{tag}"] = {"type": "add_rival", "target": tag}

    target_clause = f" Preferred conquest target from user directive: {target_country}." if target_country else ""
    questions: dict[str, Any] = {
        "primary_action": {
            "type": "choice",
            "instructions": (
                f"You are commanding {my_tag} in EU5 with full autonomy (user focus={focus}).{target_clause} "
                "Evaluate the full factual state (treasury, income, estate cash, stability, legitimacy, government type, "
                "confederation membership, cabinet, and neighbor strength). Choose the single best legal primary action. "
                "Any option or toggle you score >= 50% probability will be executed directly."
            ),
            "criteria": primary_criteria,
        },
        "secondary_action": {
            "type": "choice",
            "instructions": "Choose the single best optional secondary diplomatic/military action (or 'none'). Executed iff probability >= 50%.",
            "criteria": secondary_criteria,
        },
        "save_treasury": {
            "type": "noul",
            "instructions": (
                "Should automated building/RGO/subsidy spending be paused right now to accumulate treasury gold "
                "for roads, urbanization, colonization, or war? (True if probability >= 50%.)"
            ),
        },
        "enable_expansion_automation": {
            "type": "noul",
            "instructions": (
                "Should EU5 native expansion automation (colonies, exploration, army/navy builder, cabinet actions) "
                "be enabled right now? (True if probability >= 50%.)"
            ),
        },
        "crisis_level": {
            "type": "score",
            "instructions": "Assess current national crisis severity.",
            "criteria": [
                "0: Calm growth",
                "1: Minor dip",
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
            "gold": e.get("gold"),
            "sat": e.get("satisfaction"),
            "tgt": e.get("target_satisfaction"),
            "pwr": e.get("power"),
        }
        for e in (ov.get("estates") or [])
    ]
    return {
        "trigger_event": context.get("trigger_event"),
        "directive": context.get("directive") or {},
        "tag": ov.get("tag"),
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
        "recent_actions": (context.get("recent_actions") or [])[-10:],
    }


def _call_decisions_api(
    key: str,
    model: str,
    state: dict[str, Any],
    questions: dict[str, Any],
    timeout: float,
) -> tuple[dict[str, Any], int]:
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


def _call_chat_fallback(
    key: str,
    state: dict[str, Any],
    primary_map: dict[str, dict[str, Any]],
    timeout: float,
) -> tuple[dict[str, Any], int]:
    prompt = (
        "Pick the single best key from allowed_keys (or 'hold') for EU5. "
        'Return JSON: {"choice":"<key>","reasoning":"<1 sentence zh-TW>"}.'
    )
    body = {
        "model": FALLBACK_CHAT_MODEL,
        "temperature": 0.1,
        "max_tokens": 200,
        "response_format": {"type": "json_object"},
        "messages": [
            {"role": "system", "content": prompt},
            {
                "role": "user",
                "content": json.dumps(
                    {"state": state, "allowed_keys": list(primary_map.keys()) + ["hold"]},
                    ensure_ascii=False,
                ),
            },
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
    return {
        "model": data.get("model", FALLBACK_CHAT_MODEL),
        "parsed": parsed,
        "usage": data.get("usage") or {},
    }, latency_ms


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
        st = ans.get("save_treasury") or {}
        ea = ans.get("enable_expansion_automation") or {}
        cr = ans.get("crisis_level") or {}

        p_choice = str(pa.get("choice") or "hold")
        p_conf = float(pa.get("confidence") or 0.0)
        s_choice = str(sa.get("choice") or "none")
        s_conf = float(sa.get("confidence") or 0.0)
        save_treasury_prob = float(st.get("noul") or 0.0)
        expand_auto_prob = float(ea.get("noul") or 0.0)
        crisis_score = float(cr.get("score") or 0.0)
        cost = float((res.get("usage") or {}).get("cost") or 0.0)

        actions: list[dict[str, Any]] = []
        if p_choice != "hold" and p_conf >= DECISION_THRESHOLD and p_choice in primary_map:
            actions.append(primary_map[p_choice])
        if s_choice != "none" and s_conf >= DECISION_THRESHOLD and s_choice in secondary_map:
            actions.append(secondary_map[s_choice])

        toggles = {
            "save_treasury": save_treasury_prob >= DECISION_THRESHOLD,
            "enable_expansion_automation": expand_auto_prob >= DECISION_THRESHOLD,
        }

        reasoning = (
            f"主決策={p_choice}({p_conf*100:.0f}%) | 輔決策={s_choice}({s_conf*100:.0f}%) "
            f"| 存錢開關={save_treasury_prob*100:.0f}% | 擴張自動化={expand_auto_prob*100:.0f}% "
            f"| 危機分={crisis_score:.2f}"
        )
        rec = {
            "ts": dt.datetime.now(dt.timezone.utc).isoformat(),
            "date": state.get("date"),
            "event": context.get("trigger_event"),
            "model": str(res.get("model") or model),
            "latency_ms": latency_ms,
            "cost": cost,
            "threshold": DECISION_THRESHOLD,
            "primary_choice": p_choice,
            "primary_conf": round(p_conf, 4),
            "secondary_choice": s_choice,
            "secondary_conf": round(s_conf, 4),
            "save_treasury_prob": round(save_treasury_prob, 4),
            "expand_auto_prob": round(expand_auto_prob, 4),
            "crisis_score": round(crisis_score, 4),
            "toggles": toggles,
            "reasoning": reasoning,
            "actions": actions,
        }
    except Exception as dec_err:
        fb, latency_ms = _call_chat_fallback(key, state, primary_map, timeout=20.0)
        ch = str((fb.get("parsed") or {}).get("choice") or "hold")
        rs = str((fb.get("parsed") or {}).get("reasoning") or f"Decisions API fallback: {dec_err}")
        actions = [primary_map[ch]] if ch in primary_map else []
        rec = {
            "ts": dt.datetime.now(dt.timezone.utc).isoformat(),
            "date": state.get("date"),
            "event": context.get("trigger_event"),
            "model": str(fb.get("model") or FALLBACK_CHAT_MODEL),
            "latency_ms": latency_ms,
            "cost": float((fb.get("usage") or {}).get("cost") or 0.0),
            "threshold": DECISION_THRESHOLD,
            "primary_choice": ch,
            "toggles": {},
            "reasoning": f"[fallback] {rs}",
            "actions": actions,
        }

    DECISION_LOG.parent.mkdir(parents=True, exist_ok=True)
    with DECISION_LOG.open("a", encoding="utf-8") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")
    return rec


decide_with_gemini = decide_with_gemini_decision


def _smoke_test(model: str) -> int:
    with urllib.request.urlopen(f"{EU5_API_BASE}/api/v1/live/briefing?limit=10", timeout=15) as r:
        brief = json.loads(r.read().decode("utf-8"))
    ov = brief.get("overview") or {}
    strat = brief.get("strategic") or {}
    locs = (brief.get("top_locations") or {}).get("locations") or []
    ctx = {
        "trigger_event": "smoke_test",
        "directive": {"focus": "aggressive_state_building", "target_country": "GYO"},
        "state_building": {"aristo_pushes": 0, "centr_pushes": 0, "in_confederation": False},
        "overview": {
            "tag": ov.get("tag"),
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
            "cabinet": ov.get("cabinet"),
            "estates": ov.get("estates"),
            "colonial_charters": ov.get("colonial_charters") or [],
            "active_wars": strat.get("wars") or [],
        },
        "owned_locations": [
            {
                "tag": l.get("tag"),
                "pop": l.get("pop"),
                "dev": l.get("dev"),
                "control": l.get("control"),
                "raw_material": l.get("raw_material"),
            }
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
