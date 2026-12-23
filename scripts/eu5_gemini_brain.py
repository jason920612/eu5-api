"""Two-Stage Dynamic Model Decision Engine for EU5 (OpenRouter).

- ZERO hardcoded strategy menus or candidate thresholds.
- Stage 1 (Dynamic Candidate Proposer: `google/gemini-4-hydrogen` via chat completions):
  Reads live EU5 state + real reflected EU5 entity catalogs from `eu5-api` and dynamically
  proposes concrete `primary_candidates` (4-7) and `secondary_candidates` (2-5) tailored
  to the current moment (always paired with `hold` / `none`).
- Stage 2 (Probability Arbiter: `google/gemini-decision-2` via `/api/v1/decisions`):
  Scores the dynamic candidates and binary automation toggles.
  * Multi-option `choice` (`primary_action`, `secondary_action`): ARGMAX (highest probability wins,
    no 50% cutoff; executes nothing only if winner is `hold` / `none`).
  * Binary `noul` toggles (`save_treasury`, `enable_expansion_automation`): >= 0.50.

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
PROPOSER_MODEL = "google/gemini-4-hydrogen"
DECISIONS_URL = "https://openrouter.ai/api/v1/decisions"
CHAT_URL = "https://openrouter.ai/api/v1/chat/completions"
BINARY_THRESHOLD = 0.50

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
LOCAL_KEY_POINTER = REPO_ROOT / "data" / "local_key_path.txt"
DEFAULT_KEY_FILE = REPO_ROOT / "openrouter_key.txt"
DECISION_LOG = pathlib.Path(os.getenv("EU5_AGENT_DATA_DIR", REPO_ROOT / "data")) / "ono_brain_decisions.jsonl"
EU5_API_BASE = os.environ.get("EU5_API_BASE", "http://127.0.0.1:7555")

_CATALOG_CACHE: dict[str, Any] | None = None

SUPPORTED_ACTION_SCHEMAS = {
    "assign_cabinet": {"action_id": "id from cabinet_actions", "target_location": "optional location tag"},
    "construct_building": {"location": "owned location tag", "building_type": "id from building_types"},
    "construct_road": {"from": "owned location tag", "to": "owned neighbor tag", "road_type": "id from road_types"},
    "upgrade_location_rank": {"location": "owned location tag", "rank": "id from location_ranks"},
    "create_colonial_charter": {"province_definition": "tag from uncolonized_neighbor_provinces"},
    "take_estate_loan": {"amount": "optional number (e.g. 80)", "interest": "optional (e.g. 0.05)", "months": "optional int (e.g. 60)"},
    "declare_war": {"target": "neighbor country tag", "cb": "id from casus_belli"},
    "raise_all_levies": {"unit_type": "'army' or 'navy'"},
    "white_peace": {"target": "country tag at war"},
    "add_spy_network": {"target": "country tag", "value": "optional number (e.g. 10)"},
    "add_casus_belli": {"target": "country tag", "cb": "id from casus_belli"},
    "add_rival": {"target": "country tag"},
    "create_relation": {"target": "country tag", "relation_type": "id from scripted_relations (e.g. alliance, guarantee, military_access, trade_access)"},
    "arrange_royal_marriage": {"target": "optional neighbor country tag (omit or 'domestic' for domestic ruler/heir marriage)"},
    "change_societal_value": {"value_type": "id from societal_values", "delta": "number in [-100, 100]"},
    "add_reform": {"reform_id": "id from government_reforms"},
    "grant_estate_privilege": {"privilege_id": "id from estate_privileges"},
    "enact_policy": {"policy_id": "policy id"},
    "create_market": {"location": "owned location tag"},
    "reform_to_monarchy": {},
    "form_country": {"formable": "id from formable_countries"},
}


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


def _fetch_json(url: str, timeout: float = 8.0) -> Any:
    with urllib.request.urlopen(url, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def _load_dynamic_eu5_catalog(force_refresh: bool = False) -> dict[str, Any]:
    """Fetch real reflected EU5 entity IDs from live `eu5-api` knowledge endpoints."""
    global _CATALOG_CACHE
    if _CATALOG_CACHE is not None and not force_refresh:
        return _CATALOG_CACHE

    cat: dict[str, Any] = {}
    try:
        cab_raw = _fetch_json(f"{EU5_API_BASE}/api/v1/knowledge/actions-catalog?kind=cabinet_actions&limit=120")
        if isinstance(cab_raw, list):
            cabs = [
                {"id": x["id"], "name": x.get("name_en") or x["id"], "triggers": int(x.get("select_trigger_count") or 0)}
                for x in cab_raw
                if isinstance(x, dict) and x.get("id") and ((not x.get("has_potential")) or int(x.get("select_trigger_count") or 0) <= 1)
            ]
            cat["cabinet_actions"] = cabs[:35]
    except Exception:
        cat["cabinet_actions"] = []

    try:
        bld_raw = _fetch_json(f"{EU5_API_BASE}/api/v1/knowledge/actions-catalog?kind=building_types&limit=200")
        if isinstance(bld_raw, list):
            blds = [
                {"id": x["id"], "name": x.get("name_en") or x["id"]}
                for x in bld_raw
                if isinstance(x, dict)
                and x.get("id")
                and str(x.get("source_file") or "") not in (
                    "in_game/common/building_types/event_only_buildings.txt",
                    "in_game/common/building_types/unique_buildings.txt",
                )
            ]
            cat["building_types"] = blds[:45]
    except Exception:
        cat["building_types"] = []

    for category, limit in (
        ("road_types", 10),
        ("location_ranks", 10),
        ("societal_values", 25),
        ("casus_belli", 40),
        ("government_reforms", 30),
        ("estate_privileges", 30),
        ("scripted_relations", 40),
        ("formable_countries", 40),
    ):
        try:
            raw = _fetch_json(f"{EU5_API_BASE}/api/v1/knowledge/search?category={category}&limit={limit}")
            if isinstance(raw, list):
                cat[category] = [
                    {"id": x["id"], "name": x.get("name_en") or x["id"]}
                    for x in raw
                    if isinstance(x, dict) and x.get("id")
                ]
        except Exception:
            cat[category] = []

    # Supplement formable countries search so regional tags like IRO_f are visible to the proposer
    seen_f = {x["id"] for x in cat.get("formable_countries") or []}
    for q in ("IRO", "hauden", "amer"):
        try:
            extra = _fetch_json(f"{EU5_API_BASE}/api/v1/knowledge/search?category=formable_countries&q={q}&limit=10")
            if isinstance(extra, list):
                for x in extra:
                    if isinstance(x, dict) and x.get("id") and x["id"] not in seen_f:
                        seen_f.add(x["id"])
                        cat.setdefault("formable_countries", []).append(
                            {"id": x["id"], "name": x.get("name_en") or x["id"]}
                        )
        except Exception:
            pass

    _CATALOG_CACHE = cat
    return cat


def _sanitize_ident(s: Any) -> str:
    return re.sub(r"[^A-Za-z0-9_]", "", str(s or "").strip())


def _sanitize_key(s: Any, fallback: str) -> str:
    k = re.sub(r"[^A-Za-z0-9_:\->]", "_", str(s or "").strip()).strip("_")
    return k[:48] if k else fallback


def _validate_proposed_action(act: Any) -> dict[str, Any] | None:
    """Pure structural validation of a model-proposed ActionKind dict."""
    if not isinstance(act, dict):
        return None
    t = str(act.get("type") or "").strip()
    if t not in SUPPORTED_ACTION_SCHEMAS:
        return None

    if t == "assign_cabinet":
        aid = _sanitize_ident(act.get("action_id"))
        if not aid:
            return None
        out: dict[str, Any] = {"type": t, "action_id": aid}
        tl = _sanitize_ident(act.get("target_location"))
        if tl:
            out["target_location"] = tl
        return out

    if t == "construct_building":
        loc = _sanitize_ident(act.get("location"))
        bt = _sanitize_ident(act.get("building_type"))
        return {"type": t, "location": loc, "building_type": bt} if (loc and bt) else None

    if t == "construct_road":
        f = _sanitize_ident(act.get("from"))
        to = _sanitize_ident(act.get("to"))
        rt = _sanitize_ident(act.get("road_type") or "gravel_road")
        return {"type": t, "from": f, "to": to, "road_type": rt} if (f and to and rt) else None

    if t == "upgrade_location_rank":
        loc = _sanitize_ident(act.get("location"))
        rk = _sanitize_ident(act.get("rank"))
        return {"type": t, "location": loc, "rank": rk} if (loc and rk) else None

    if t == "create_colonial_charter":
        pd = _sanitize_ident(act.get("province_definition"))
        return {"type": t, "province_definition": pd} if pd else None

    if t == "take_estate_loan":
        out = {"type": t}
        if act.get("amount") is not None:
            out["amount"] = max(10.0, min(500.0, _parse_num(act.get("amount"))))
        if act.get("interest") is not None:
            out["interest"] = max(0.01, min(0.25, _parse_num(act.get("interest"))))
        if act.get("months") is not None:
            out["months"] = max(12, min(240, int(_parse_num(act.get("months")))))
        return out

    if t == "declare_war":
        tgt = _sanitize_ident(act.get("target")).upper()
        cb = _sanitize_ident(act.get("cb") or "cb_conquest")
        return {"type": t, "target": tgt, "cb": cb} if (tgt and cb) else None

    if t == "raise_all_levies":
        ut = "navy" if str(act.get("unit_type") or "").lower() == "navy" else "army"
        return {"type": t, "unit_type": ut}

    if t == "reform_to_monarchy":
        return {"type": t}

    if t == "white_peace":
        tgt = _sanitize_ident(act.get("target")).upper()
        return {"type": t, "target": tgt} if tgt else None

    if t == "add_spy_network":
        tgt = _sanitize_ident(act.get("target")).upper()
        val = max(1.0, min(50.0, _parse_num(act.get("value") or 10.0)))
        return {"type": t, "target": tgt, "value": val} if tgt else None

    if t == "add_casus_belli":
        tgt = _sanitize_ident(act.get("target")).upper()
        cb = _sanitize_ident(act.get("cb") or "cb_conquest")
        return {"type": t, "target": tgt, "cb": cb} if (tgt and cb) else None

    if t == "add_rival":
        tgt = _sanitize_ident(act.get("target")).upper()
        return {"type": t, "target": tgt} if tgt else None

    if t == "create_relation":
        tgt = _sanitize_ident(act.get("target")).upper()
        rel = _sanitize_ident(act.get("relation_type"))
        if not (tgt and rel):
            return None
        if _CATALOG_CACHE is not None:
            valid_rels = {str(x.get("id")) for x in (_CATALOG_CACHE.get("scripted_relations") or []) if isinstance(x, dict) and x.get("id")}
            if valid_rels and rel not in valid_rels:
                return None
        return {"type": t, "target": tgt, "relation_type": rel}

    if t == "arrange_royal_marriage":
        raw_tgt = _sanitize_ident(act.get("target")).upper()
        if raw_tgt and raw_tgt != "DOMESTIC":
            return {"type": t, "target": raw_tgt}
        return {"type": t}

    if t == "change_societal_value":
        vt = _sanitize_ident(act.get("value_type"))
        delta = max(-100.0, min(100.0, _parse_num(act.get("delta") or 0.0)))
        return {"type": t, "value_type": vt, "delta": delta} if (vt and delta != 0.0) else None

    if t == "add_reform":
        rf = _sanitize_ident(act.get("reform_id") or act.get("reform"))
        return {"type": t, "reform_id": rf} if rf else None

    if t == "grant_estate_privilege":
        pr = _sanitize_ident(act.get("privilege_id") or act.get("privilege"))
        return {"type": t, "privilege_id": pr} if pr else None

    if t == "enact_policy":
        po = _sanitize_ident(act.get("policy_id") or act.get("policy"))
        return {"type": t, "policy_id": po} if po else None

    if t == "create_market":
        loc = _sanitize_ident(act.get("location"))
        return {"type": t, "location": loc} if loc else None

    if t == "form_country":
        fid = _sanitize_ident(act.get("formable"))
        return {"type": t, "formable": fid} if fid else None

    return None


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
    iro_tags = {"ONO", "MOH", "ONE", "CAY", "SEN", "TUS", "GYO", "ONY"}
    active_tag = str(ov.get("tag") or "").upper()
    is_iro_tag = active_tag in iro_tags
    gov_str = str(ov.get("gov_type") or "").strip().lower()
    is_tribe = gov_str in ("部落", "tribe")
    my_levy_sz = _parse_num(ov.get("my_army_levy_size"))
    state_rules: dict[str, str] = {
        "location_rank_upgrades": (
            "Vanilla EU5 costs/prerequisites: town requires >=5,000 pop, 500 gold (365d), "
            "market goods (glass 1, masonry 2, lumber 1); city requires town, >=30,000 pop, "
            "2,000 gold (730d), goods (glass 2, masonry 4, lumber 2); megalopolis requires "
            "city, >=400,000 pop, capital & market center."
        ),
    }
    if is_tribe:
        state_rules["tribe_to_monarchy"] = (
            "Requires government_type=tribe, at_war=no, legitimacy>80, stability>0, "
            "centralization_vs_decentralization<0, aristocracy_vs_plutocracy<-25 "
            "(negative delta moves left toward centralization/aristocracy); "
            "once can_reform_monarchy==1, reform_to_monarchy succeeds."
        )
    if is_iro_tag:
        state_rules["form_iroquois_IRO_f"] = (
            "Requires >=80% of locations across onondowaga_province, gayogohono_province, "
            "onondagega_province, onyotaaka_province, kanienkehaka_province; "
            "once can_form_iro==1, form_country with formable='IRO_f' succeeds."
        )
    enriched_neighbors: list[dict[str, Any]] = []
    for nb in (context.get("neighbor_countries") or []):
        if not isinstance(nb, dict):
            continue
        item = dict(nb)
        nb_levy_sz = _parse_num(item.get("army_levy_size"))
        if my_levy_sz > 0 and nb_levy_sz > 0:
            item["strength_ratio_vs_us"] = round(nb_levy_sz / my_levy_sz, 2)
        enriched_neighbors.append(item)
    out = {
        "trigger_event": context.get("trigger_event"),
        "recent_events": (context.get("recent_events") or [])[-12:],
        "dialog": context.get("dialog"),
        "pending_events": context.get("pending_events") or [],
        "available_actions": context.get("available_actions") or [],
        **{k: ov.get(k) for k in (
            "is_showing_dialog", "is_paused", "is_paused_by_game", "is_paused_by_player",
            "manpower", "max_manpower", "navy_size", "war_exhaustion", "inflation",
            "prestige", "active_constructions", "active_disasters",
        )},
        "directive": context.get("directive") or {},
        "context_summary": context.get("context_summary") or {},
        "previous_decisions_context": (context.get("previous_decisions_context") or [])[-6:],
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
        "my_army_levy_size": ov.get("my_army_levy_size"),
        "my_defensive_alliance_strength": ov.get("my_defensive_alliance_strength"),
        "diplomats": ov.get("diplomats"),
        "capital_tag": ov.get("capital_tag"),
        "capital_rank": ov.get("capital_rank"),
        "gov_type": ov.get("gov_type"),
        "legitimacy": ov.get("legitimacy"),
        "societal_values": ov.get("societal_values") or {},
        "eu5_state_building_rules": state_rules,
        "engine_capabilities_note": (
            "API can raise levies and enable adjacent-combat assist, and negotiate white_peace; "
            "offensive tactical army marching/sieging is NOT automated by API. "
            "Declaring war while has_truce==1 incurs a ~-50 stability truce-break penalty."
        ),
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
        "neighbor_countries": enriched_neighbors,
        "recent_actions": (context.get("recent_actions") or [])[-10:],
    }
    if is_tribe:
        out["can_reform_monarchy"] = ov.get("can_reform_monarchy")
    if is_iro_tag:
        out["can_form_iro"] = ov.get("can_form_iro")
    return out


def _extract_json_obj(raw_text: str) -> dict[str, Any]:
    s = raw_text.strip()
    if s.startswith("```"):
        s = re.sub(r"^```(?:json)?\s*", "", s)
        s = re.sub(r"\s*```$", "", s)
    start = s.find("{")
    end = s.rfind("}")
    if start != -1 and end != -1 and end > start:
        s = s[start : end + 1]
    return json.loads(s)


def _emergency_catalog_candidates(
    state: dict[str, Any],
    catalog: dict[str, Any],
) -> tuple[dict[str, str], dict[str, dict[str, Any]], dict[str, str], dict[str, dict[str, Any]]]:
    """Tiny catalog-derived fallback only if Stage 1 HTTP proposer fails transiently."""
    p_crit = {"hold": "Take no manual primary action this cycle."}
    p_map: dict[str, dict[str, Any]] = {}
    s_crit = {"none": "No secondary action needed right now."}
    s_map: dict[str, dict[str, Any]] = {}

    cabs = catalog.get("cabinet_actions") or []
    for c in cabs[:3]:
        cid = _sanitize_ident(c.get("id"))
        if cid:
            k = f"cabinet:{cid}"
            p_crit[k] = f"Assign cabinet action {cid} ({c.get('name')})."
            p_map[k] = {"type": "assign_cabinet", "action_id": cid}

    nbrs = state.get("neighbor_countries") or []
    cbs = catalog.get("casus_belli") or []
    default_cb = _sanitize_ident(cbs[0]["id"]) if cbs else "cb_beaver_wars"
    for n in nbrs[:2]:
        tag = _sanitize_ident(n.get("tag")).upper()
        if tag:
            s_crit[f"spy:{tag}"] = f"Build +10 spy network on {tag}."
            s_map[f"spy:{tag}"] = {"type": "add_spy_network", "target": tag, "value": 10.0}
            s_crit[f"cb:{tag}"] = f"Fabricate {default_cb} against {tag}."
            s_map[f"cb:{tag}"] = {"type": "add_casus_belli", "target": tag, "cb": default_cb}
    return p_crit, p_map, s_crit, s_map


def _propose_dynamic_candidates(
    key: str,
    state: dict[str, Any],
    catalog: dict[str, Any],
    proposer_model: str,
    timeout: float,
) -> tuple[dict[str, str], dict[str, dict[str, Any]], dict[str, str], dict[str, dict[str, Any]], dict[str, Any]]:
    """Stage 1: Ask the model to dynamically generate legal candidate actions from live state + catalog."""
    system_prompt = (
        "You are Stage 1 (Dynamic Action Proposer & Memory Summarizer) for a grand-strategy AI playing Europa Universalis V (EU5). "
        "Given the live game state, context_summary, previous_decisions_context (with observed_delta outcomes), user directive, "
        "supported engine action schemas, and reflected EU5 entity catalog IDs, "
        "dynamically propose the most relevant concrete candidate actions for THIS exact moment AND update the rolling context summary.\n"
        "Return ONLY valid JSON with this exact shape:\n"
        "{\n"
        '  "updated_context_summary": "concise <=450-char rolling summary integrating prior summary, recent action outcomes, active truces/wars, relative neighbor strengths, and current trajectory",\n'
        '  "primary_candidates": [{"key": "short_unique_key", "description": "concise reason/cost", "action": {"type": "...", ...}}],\n'
        '  "secondary_candidates": [{"key": "short_unique_key", "description": "concise reason", "action": {"type": "...", ...}}]\n'
        "}\n"
        "Rules:\n"
        "- Review context_summary and previous_decisions_context before proposing so you avoid repeating failed loops, "
        "respect active truces (has_truce==1 incurs ~-50 stability penalty), and weigh strength_ratio_vs_us / defensive_alliance_strength.\n"
        "- Propose 4 to 7 diverse primary_candidates and 2 to 5 secondary_candidates.\n"
        "- Use ONLY real IDs from the provided state (location tags, province_definition tags, neighbor tags) "
        "and the provided reflected EU5 catalog (cabinet_actions, building_types, road_types, location_ranks, "
        "societal_values, casus_belli, government_reforms, estate_privileges, formable_countries).\n"
        "- Do NOT include 'hold' or 'none' (those are added automatically).\n"
        "- Every action object must match one key in action_schemas exactly."
    )
    user_payload = {
        "state": state,
        "action_schemas": SUPPORTED_ACTION_SCHEMAS,
        "eu5_catalog": catalog,
    }
    body = {
        "model": proposer_model,
        "temperature": 0.2,
        "max_tokens": 2200,
        "reasoning": {"effort": "low"},
        "response_format": {"type": "json_object"},
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": json.dumps(user_payload, ensure_ascii=False)},
        ],
    }
    req = urllib.request.Request(
        CHAT_URL,
        data=json.dumps(body).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {key}",
            "Content-Type": "application/json",
            "HTTP-Referer": "https://localhost/eu5-api",
            "X-Title": "eu5-api-dynamic-proposer",
        },
        method="POST",
    )
    t0 = time.time()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            data = json.loads(resp.read().decode("utf-8"))
        latency_ms = int((time.time() - t0) * 1000)
        txt = (((data.get("choices") or [{}])[0]).get("message") or {}).get("content") or "{}"
        parsed = _extract_json_obj(txt)
        cost = float((data.get("usage") or {}).get("cost") or 0.0)
        used_model = str(data.get("model") or proposer_model)

        p_crit: dict[str, str] = {"hold": "Take no manual primary action this cycle."}
        p_map: dict[str, dict[str, Any]] = {}
        for idx, item in enumerate(parsed.get("primary_candidates") or []):
            if not isinstance(item, dict):
                continue
            valid_act = _validate_proposed_action(item.get("action"))
            if valid_act is None:
                continue
            k = _sanitize_key(item.get("key"), f"p_{idx}")
            if k in ("hold", "none") or k in p_crit:
                k = f"{k}_{idx}"
            p_crit[k] = str(item.get("description") or f"Execute {valid_act['type']}")[:220]
            p_map[k] = valid_act

        s_crit: dict[str, str] = {"none": "No secondary diplomatic or military action needed right now."}
        s_map: dict[str, dict[str, Any]] = {}
        for idx, item in enumerate(parsed.get("secondary_candidates") or []):
            if not isinstance(item, dict):
                continue
            valid_act = _validate_proposed_action(item.get("action"))
            if valid_act is None:
                continue
            k = _sanitize_key(item.get("key"), f"s_{idx}")
            if k in ("hold", "none") or k in s_crit:
                k = f"{k}_{idx}"
            s_crit[k] = str(item.get("description") or f"Execute {valid_act['type']}")[:220]
            s_map[k] = valid_act

        if len(p_map) == 0:
            fb_p, fb_pm, fb_s, fb_sm = _emergency_catalog_candidates(state, catalog)
            p_crit, p_map = fb_p, fb_pm
            if len(s_map) == 0:
                s_crit, s_map = fb_s, fb_sm
            fallback_used = True
        else:
            fallback_used = False

        prev_summary = str((state.get("context_summary") or {}).get("rolling_summary") or "").strip()
        raw_upd_summary = str(parsed.get("updated_context_summary") or "").strip()
        updated_summary = raw_upd_summary[:480] if raw_upd_summary else prev_summary

        meta = {
            "proposer_model": used_model,
            "proposer_latency_ms": latency_ms,
            "proposer_cost": cost,
            "proposer_fallback": fallback_used,
            "proposed_primary": list(p_map.keys()),
            "proposed_secondary": list(s_map.keys()),
            "updated_context_summary": updated_summary,
        }
        return p_crit, p_map, s_crit, s_map, meta
    except Exception as err:
        latency_ms = int((time.time() - t0) * 1000)
        p_crit, p_map, s_crit, s_map = _emergency_catalog_candidates(state, catalog)
        prev_summary = str((state.get("context_summary") or {}).get("rolling_summary") or "").strip()
        meta = {
            "proposer_model": f"fallback:{type(err).__name__}",
            "proposer_latency_ms": latency_ms,
            "proposer_cost": 0.0,
            "proposer_fallback": True,
            "proposer_error": str(err)[:200],
            "proposed_primary": list(p_map.keys()),
            "proposed_secondary": list(s_map.keys()),
            "updated_context_summary": prev_summary,
        }
        return p_crit, p_map, s_crit, s_map, meta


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


def decide_with_gemini_decision(
    context: dict[str, Any],
    model: str = DEFAULT_MODEL,
    timeout: float = 15.0,
    proposer_model: str = PROPOSER_MODEL,
) -> dict[str, Any]:
    key = load_openrouter_key()
    state = _compact_state(context)
    catalog = _load_dynamic_eu5_catalog()
    my_tag = str(state.get("tag") or "EU5").upper()
    directive = state.get("directive") or {}
    focus = str(directive.get("focus") or "balanced")
    target_country = str(directive.get("target_country") or "").strip().upper()

    # Stage 1: Dynamic candidate generation from live state + reflected EU5 catalog
    p_crit, p_map, s_crit, s_map, p_meta = _propose_dynamic_candidates(
        key, state, catalog, proposer_model=proposer_model, timeout=max(20.0, timeout)
    )

    target_clause = f" Preferred target from directive: {target_country}." if target_country else ""
    questions: dict[str, Any] = {
        "primary_action": {
            "type": "choice",
            "instructions": (
                f"You are commanding {my_tag} in EU5 (user focus={focus}).{target_clause} "
                "Review context_summary and previous_decisions_context (outcomes of recent actions, active truces, "
                "and relative military strength vs neighbors) before scoring. "
                "Pick the single best primary action from these dynamically proposed candidates. "
                "The highest-probability choice (argmax) will ALWAYS execute directly."
            ),
            "criteria": p_crit,
        },
        "secondary_action": {
            "type": "choice",
            "instructions": (
                "Review context_summary, previous_decisions_context, active truces, and relative military strength. "
                "Pick the single best optional secondary action (or 'none'). "
                "The highest-probability choice (argmax) will ALWAYS execute directly."
            ),
            "criteria": s_crit,
        },
        "save_treasury": {
            "type": "noul",
            "instructions": (
                "Should automated building/RGO/subsidy spending be paused right now to accumulate treasury gold "
                "for expansion, roads, urbanization, or war? (Binary: true iff >= 50%.)"
            ),
        },
        "enable_expansion_automation": {
            "type": "noul",
            "instructions": (
                "Should EU5 native expansion automation (colonies, exploration, army/navy builder, cabinet actions) "
                "be enabled right now? (Binary: true iff >= 50%.)"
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

    # Stage 2: Probability arbitration (argmax for choices, >= 50% for binary noul toggles)
    res, dec_latency_ms = _call_decisions_api(key, model, state, questions, timeout)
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
    dec_cost = float((res.get("usage") or {}).get("cost") or 0.0)
    total_cost = dec_cost + float(p_meta.get("proposer_cost") or 0.0)
    total_latency_ms = dec_latency_ms + int(p_meta.get("proposer_latency_ms") or 0)

    # ARGMAX selection for multi-option choices (no 50% cutoff!)
    actions: list[dict[str, Any]] = []
    if p_choice != "hold" and p_choice in p_map:
        actions.append(p_map[p_choice])
    if s_choice != "none" and s_choice in s_map:
        actions.append(s_map[s_choice])

    # Binary >= 50% rule for 2-outcome noul toggles
    toggles = {
        "save_treasury": save_treasury_prob >= BINARY_THRESHOLD,
        "enable_expansion_automation": expand_auto_prob >= BINARY_THRESHOLD,
    }

    reasoning = (
        f"主決策(argmax)={p_choice}({p_conf*100:.0f}%) | 輔決策(argmax)={s_choice}({s_conf*100:.0f}%) "
        f"| 存錢開關={save_treasury_prob*100:.0f}% | 擴張自動化={expand_auto_prob*100:.0f}% "
        f"| 危機分={crisis_score:.2f} | 動態候選={len(p_map)}+{len(s_map)}"
    )
    rec = {
        "ts": dt.datetime.now(dt.timezone.utc).isoformat(),
        "date": state.get("date"),
        "tag": state.get("tag"),
        "event": context.get("trigger_event"),
        "model": str(res.get("model") or model),
        "proposer_model": p_meta.get("proposer_model"),
        "latency_ms": total_latency_ms,
        "proposer_latency_ms": p_meta.get("proposer_latency_ms"),
        "decision_latency_ms": dec_latency_ms,
        "cost": round(total_cost, 7),
        "selection_mode": "argmax_choice+50pct_noul",
        "proposed_primary": p_meta.get("proposed_primary"),
        "proposed_secondary": p_meta.get("proposed_secondary"),
        "proposer_fallback": p_meta.get("proposer_fallback", False),
        "primary_choice": p_choice,
        "primary_conf": round(p_conf, 4),
        "secondary_choice": s_choice,
        "secondary_conf": round(s_conf, 4),
        "save_treasury_prob": round(save_treasury_prob, 4),
        "expand_auto_prob": round(expand_auto_prob, 4),
        "crisis_score": round(crisis_score, 4),
        "toggles": toggles,
        "reasoning": reasoning,
        "updated_context_summary": p_meta.get("updated_context_summary", ""),
        "actions": actions,
    }

    DECISION_LOG.parent.mkdir(parents=True, exist_ok=True)
    with DECISION_LOG.open("a", encoding="utf-8") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")
    return rec


decide_with_gemini = decide_with_gemini_decision


def _smoke_test(model: str, proposer_model: str) -> int:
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
    res = decide_with_gemini_decision(ctx, model=model, proposer_model=proposer_model)
    print(json.dumps(res, ensure_ascii=False, indent=2))
    return 0


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--smoke-test", action="store_true")
    ap.add_argument("--model", default=DEFAULT_MODEL)
    ap.add_argument("--proposer-model", default=PROPOSER_MODEL)
    args = ap.parse_args()
    if args.smoke_test:
        raise SystemExit(_smoke_test(args.model, args.proposer_model))


if __name__ == "__main__":
    main()
