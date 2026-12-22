"""Autonomous EU5 North American Tribal Unification AI Commander (SDK v4.0).

Drives Europa Universalis V strictly through eu5-api v4.0 REST endpoints:
- Pure Speed 5 (~14.5-15.3 months/min, flat error.log; avoids run_months console.cpp:1269 spam)
- Full 4-window auto-event (event_window, expeditions, AgeEventWindow, OmensEventWindow) + messages.gui
- Zero-error typed domain actions (zero custom save_scope_as!)
- Native EU5 automation integration (trade, research, finances, cabinet)
- Raw-material-first build order (RGO + lumber_mill/clay_pit/farming_village BEFORE market_village)
- Strict honest-finance gold affordability guards (zero negative gold, zero forced loans)
- Strict error.log watchdog (auto-pauses and stops if error.log jumps > max_err_delta lines/cycle)
- Live steering via data/agent_directive.json (pause/stop/focus/target_country/save_now/custom_actions)

Usage:
    python scripts/na_unification_agent.py --fresh --cycles 22 --cycle-wait 15 --mode speed5
"""
from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys
import time
import urllib.error
import urllib.request
from typing import Any

sys.stdout.reconfigure(encoding="utf-8", errors="replace")

BASE = "http://127.0.0.1:7555"
REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
LOGS_DIR = pathlib.Path.home() / "Documents" / "Paradox Interactive" / "Europa Universalis V" / "logs"
OUT_LOG = REPO_ROOT / "data" / "ono_campaign_log.jsonl"
DIRECTIVE_PATH = REPO_ROOT / "data" / "agent_directive.json"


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


def parse_ym(date_str: str) -> tuple[int, int]:
    m = re.search(r"(\d+)\s*年\s*(\d+)\s*月", date_str or "")
    if m:
        return int(m.group(1)), int(m.group(2))
    return 0, 0


def error_log_lines() -> int:
    p = LOGS_DIR / "error.log"
    if not p.exists():
        return 0
    return len(p.read_text(encoding="utf-8", errors="replace").splitlines())


def debug_log_bytes() -> int:
    p = LOGS_DIR / "debug.log"
    return p.stat().st_size if p.exists() else 0


def submit_action(domain: str, kind: dict[str, Any], intent: str) -> dict[str, Any]:
    _, res = api("POST", "/api/v1/actions", {
        "domain": domain,
        "kind": kind,
        "intent": intent,
        "dry_run": False,
        "visualize": False,
    })
    return res


def load_directive() -> dict[str, Any]:
    if not DIRECTIVE_PATH.exists():
        return {}
    try:
        data = json.loads(DIRECTIVE_PATH.read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}


def save_directive(d: dict[str, Any]) -> None:
    try:
        DIRECTIVE_PATH.parent.mkdir(parents=True, exist_ok=True)
        DIRECTIVE_PATH.write_text(json.dumps(d, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    except Exception:
        pass


def pause_and_save(snap_name: str, reason: str) -> tuple[dict[str, Any], int]:
    err_before = error_log_lines()
    submit_action("time", {"type": "control_time", "pause": True}, f"Pause before save: {reason}")
    time.sleep(0.6)
    sres = submit_action("script", {"type": "save_snapshot", "name": snap_name}, reason)
    time.sleep(1.0)
    return sres, error_log_lines() - err_before


def pick_rgo_target(locations: list[dict[str, Any]], active_locs: set[str]) -> dict[str, Any] | None:
    priority = {
        "gold": 10, "silver": 9, "iron": 8, "copper": 8, "fur": 7,
        "lumber": 7, "wheat": 6, "fruit": 6, "clay": 5, "wild_game": 5,
        "legumes": 4, "fiber_crops": 4, "fish": 4, "stone": 4, "sand": 3,
    }
    best = None
    best_score = -1.0
    for loc in locations:
        if loc.get("can_upgrade_rgo") != "1":
            continue
        tag = loc.get("tag", "")
        if not tag or tag in active_locs:
            continue
        score = (
            priority.get(loc.get("raw_material", ""), 2)
            + parse_num(loc.get("control")) * 3.0
            + parse_num(loc.get("pop_num")) * 0.6
            + parse_num(loc.get("dev")) * 0.2
        )
        if score > best_score:
            best_score = score
            best = loc
    return best


def run_agent(cycles: int, cycle_wait: float, mode: str, save_every: int, fresh: bool, max_err_delta: int, auto_systems: bool) -> None:
    OUT_LOG.parent.mkdir(parents=True, exist_ok=True)
    if fresh and OUT_LOG.exists():
        OUT_LOG.write_text("", encoding="utf-8")

    orig_pol_code, orig_pol = api("GET", "/api/v1/policy")
    if orig_pol_code != 200:
        raise RuntimeError(f"eu5-api not reachable: {orig_pol}")

    p3 = dict(orig_pol)
    p3["level"] = "l3_full_auto"
    p3["confirm_high_risk"] = False
    api("PUT", "/api/v1/policy", p3)

    ae_res = submit_action("script", {"type": "set_auto_event", "enabled": True}, "Enable 4-window auto-event + MessagePopup auto-accept")
    print(f"[INIT] set_auto_event=True -> {ae_res.get('status')} err={error_log_lines()} dbg={debug_log_bytes()}B", flush=True)

    # Enable EU5 native domestic automation pillars first; defer colonies/exploration/armybuilder
    # until the domestic stability & fiscal positive loop gate passes.
    domestic_systems = [
        "trade",
        "research",
        "finances",
        "credit",
        "cabinet",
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
    expansion_systems = ["colonies", "exploration", "armybuilder"]
    init_directive = load_directive()
    init_focus = str(init_directive.get("focus") or "balanced").lower()
    defer_expansion = init_focus in ("domestic", "domestic_then_expand")
    if auto_systems:
        for sys_name in domestic_systems:
            eb = error_log_lines()
            sr = submit_action("economy", {"type": "set_automated_system", "system": sys_name, "activate": True}, f"Enable native {sys_name} automation")
            ed = error_log_lines() - eb
            print(f"[INIT] auto_system({sys_name}=True) -> {sr.get('status')} err_delta=+{ed}", flush=True)
        for sys_name in expansion_systems:
            want_on = not defer_expansion
            eb = error_log_lines()
            sr = submit_action("economy", {"type": "set_automated_system", "system": sys_name, "activate": want_on}, f"Set native {sys_name} automation={want_on}")
            ed = error_log_lines() - eb
            print(f"[INIT] auto_system({sys_name}={want_on}) -> {sr.get('status')} err_delta=+{ed}", flush=True)

    use_manual_rgo = False
    use_manual_buildings = not auto_systems

    # Raw-material-first build order so market_village never stalls for missing lumber/clay/food inputs!
    building_order = [
        "lumber_mill",
        "clay_pit",
        "farming_village",
        "forest_village",
        "granary",
        "fishing_village",
        "market_village",
        "bailiff",
    ]
    built_buildings: set[tuple[str, str]] = set()
    built_roads: set[tuple[str, str]] = set()
    rgo_cooldown: dict[str, int] = {}
    spy_cooldown: dict[str, int] = {}
    spy_count: dict[str, int] = {}
    cb_targets: set[str] = set()
    tried_charter_provs: set[str] = set()
    war_levy_cooldown = 0
    cab_stab_cooldown = 0
    domestic_unlocked = False
    last_err = error_log_lines()
    t_start = time.time()
    start_ym: tuple[int, int] = (0, 0)
    last_date_str = ""
    stall_cycles = 0
    last_save_year = 0
    actions_taken: list[str] = []

    try:
        for cycle in range(1, cycles + 1):
            directive = load_directive()
            if directive.get("stop"):
                print("[DIRECTIVE] Stop requested via agent_directive.json", flush=True)
                break
            if directive.get("pause"):
                submit_action("time", {"type": "control_time", "pause": True}, "Pause requested via directive")
                print(f"[C{cycle:02d}] [DIRECTIVE] Paused; waiting {cycle_wait}s", flush=True)
                time.sleep(cycle_wait)
                continue

            err_now = error_log_lines()
            err_delta = err_now - last_err
            if err_delta > max_err_delta:
                print(f"[SAFETY STOP] error.log jumped +{err_delta} lines (> {max_err_delta})! Pausing immediately.", flush=True)
                submit_action("time", {"type": "control_time", "pause": True}, "Safety pause on error.log spike")
                break
            last_err = err_now

            directive_dirty = False
            custom_actions = directive.get("custom_actions") or []
            if custom_actions:
                for ca in custom_actions:
                    if isinstance(ca, dict) and ca.get("domain") and ca.get("kind"):
                        cres = submit_action(str(ca["domain"]), ca["kind"], str(ca.get("intent", "Directive custom action")))
                        print(f"[DIRECTIVE] custom_action {ca['kind'].get('type')} -> {cres.get('status')}", flush=True)
                directive["custom_actions"] = []
                directive_dirty = True

            save_now = str(directive.get("save_now") or "").strip()
            if save_now:
                if not save_now.startswith("eu5_ono_"):
                    save_now = f"eu5_ono_{save_now}"
                sres, s_err = pause_and_save(save_now, f"Directive save {save_now}")
                print(f"[DIRECTIVE] save_now({save_now}) -> {sres.get('status')} err_delta=+{s_err}", flush=True)
                if s_err <= 30:
                    last_err = error_log_lines()
                directive["save_now"] = ""
                directive_dirty = True

            if directive_dirty:
                save_directive(directive)

            focus = str(directive.get("focus") or "balanced").lower()
            auto_colonize = bool(directive.get("auto_colonize", True))
            auto_war = bool(directive.get("auto_war", True))
            target_override = str(directive.get("target_country") or "").strip().upper()

            sc, briefing = api("GET", "/api/v1/live/briefing?limit=25")
            if sc != 200:
                print(f"[C{cycle:02d}] briefing HTTP {sc}: {briefing}", flush=True)
                time.sleep(2.0)
                continue

            ov = briefing["overview"]
            locs = briefing.get("top_locations", {}).get("locations", [])
            cap_ctx = briefing.get("capital_context", {})
            strat = briefing.get("strategic", {})

            tag = ov.get("tag", "?")
            date = ov.get("date", "?")
            year = int(ov.get("year", 0) or 0)
            if last_save_year == 0 and year > 0:
                last_save_year = year
            ym = parse_ym(date)
            if start_ym == (0, 0) and ym != (0, 0):
                start_ym = ym
            if date == last_date_str and cycle > 1:
                stall_cycles += 1
            else:
                stall_cycles = 0
            last_date_str = date

            gold = parse_num(ov.get("gold"))
            income = parse_num(ov.get("income"))
            owned = int(parse_num(ov.get("owned_locations")))
            pop = ov.get("pop", "?")
            stab = parse_num(ov.get("stability"))
            cohesion = parse_num(ov.get("tribal_cohesion"))
            diplomats = parse_num(ov.get("diplomats"))
            res_active = str(ov.get("research_active", "0"))
            cap_tag = ov.get("capital_tag", "capital")
            cap_rank = ov.get("capital_rank", "")
            constructions = ov.get("active_constructions", [])
            active_loc_tags = {c.get("location_tag", "") for c in constructions}
            cabinet = ov.get("cabinet", [])
            charters = ov.get("colonial_charters", [])
            wars = strat.get("wars", [])
            nbr_locs = cap_ctx.get("neighbor_locations", [])
            nbr_countries = strat.get("neighbor_countries", [])
            subjects = strat.get("subjects", [])

            cycle_actions: list[str] = []
            # Estate health telemetry (exclude Crown)
            non_crown_estates = [e for e in (ov.get("estates") or []) if str(e.get("name") or "") not in ("王室", "Crown")]
            avg_sat = (sum(parse_num(e.get("satisfaction")) for e in non_crown_estates) / len(non_crown_estates)) if non_crown_estates else 0.0
            avg_target = (sum(parse_num(e.get("target_satisfaction")) for e in non_crown_estates) / len(non_crown_estates)) if non_crown_estates else 0.0
            estate_tax = sum(parse_num(e.get("last_month_tax")) for e in non_crown_estates)
            levy_num = parse_num(ov.get("levy_power"))

            # Domestic Positive-Loop Gate (for focus == "domestic_then_expand" or "domestic")
            in_domestic_phase = (focus == "domestic") or (focus == "domestic_then_expand" and not domestic_unlocked)
            if in_domestic_phase:
                auto_colonize = False
                auto_war = False
                has_stab_cab = any(
                    ("稳定" in str(slot.get("action") or "")) or ("Stabilize" in str(slot.get("action") or ""))
                    for slot in cabinet
                )
                if stab < 55.0 and not has_stab_cab and cab_stab_cooldown < cycle:
                    cres = submit_action("cabinet", {"type": "assign_cabinet", "action_id": "stabilize_country"}, f"Cycle {cycle}: prioritize stability recovery")
                    if cres.get("status") == "executed_acked":
                        cycle_actions.append("cabinet:stabilize_country")
                    cab_stab_cooldown = cycle + 6

                if (
                    focus == "domestic_then_expand"
                    and avg_target >= 0.50
                    and avg_sat >= 0.45
                    and levy_num >= 0.05
                    and stab >= 55.0
                    and income >= 0.20
                    and gold >= 100.0
                ):
                    domestic_unlocked = True
                    in_domestic_phase = False
                    auto_colonize = True
                    auto_war = True
                    print(
                        f"[PHASE SHIFT] Domestic positive loop achieved at {date}! "
                        f"sat={avg_sat*100:.0f}%/{avg_target*100:.0f}% levy={levy_num:.3f} stab={stab:.0f} inc={income:.3f} gold={gold:.2f}. "
                        f"Unlocking expansion (colonies/exploration/armybuilder)...",
                        flush=True,
                    )
                    ms_name = f"eu5_{tag.lower()}_domestic_ok_{year}"
                    sres, s_err = pause_and_save(ms_name, f"Domestic positive loop milestone {year}")
                    cycle_actions.append(f"save:{ms_name}(+{s_err}e)")
                    if s_err <= 30:
                        last_err = error_log_lines()
                    for sys_name in expansion_systems:
                        sr = submit_action("economy", {"type": "set_automated_system", "system": sys_name, "activate": True}, f"Unlock {sys_name} after domestic loop")
                        print(f"[PHASE SHIFT] auto_system({sys_name}=True) -> {sr.get('status')}", flush=True)
                    directive["auto_colonize"] = True
                    directive["auto_war"] = True
                    save_directive(directive)
                    cycle_actions.append("phase:UNLOCK_EXPAND")

            # Honest-finance reserve: never trigger forced loans!
            reserve = max(25.0, income * 2.0)

            # 1. Zero-error cabinet maintenance (typed assign_cabinet using `prev`, ZERO save_scope_as!)
            if any(not slot.get("action") for slot in cabinet):
                cab_action = "stabilize_country" if stab < 55.0 else "develop_province"
                kind_c: dict[str, Any] = {"type": "assign_cabinet", "action_id": cab_action}
                if cab_action == "develop_province":
                    kind_c["target_location"] = cap_tag
                cres = submit_action("cabinet", kind_c, f"Cycle {cycle}: assign cabinet {cab_action}")
                if cres.get("status") == "executed_acked":
                    cycle_actions.append(f"cabinet:{cab_action}")

            # 2. Manual RGO upgrade disabled by default (native rgo + expandrgo avoid construct_rgo_upgrade syntax warning)
            if use_manual_rgo and gold >= reserve + 50.0 and len(constructions) < max(3, owned):
                rgo_t = pick_rgo_target([l for l in locs if rgo_cooldown.get(l.get("tag", ""), 0) < cycle], active_loc_tags)
                if rgo_t:
                    lt = rgo_t["tag"]
                    res = submit_action("economy", {"type": "upgrade_rgo", "location": lt}, f"Cycle {cycle}: upgrade {rgo_t.get('raw_material')} RGO in {lt}")
                    if res.get("status") == "executed_acked":
                        new_gold = parse_num((res.get("ack_payload") or {}).get("gold"))
                        if new_gold < gold - 0.1:
                            cycle_actions.append(f"rgo:{lt}({gold:.1f}->{new_gold:.1f})")
                            gold = new_gold
                        rgo_cooldown[lt] = cycle + 5

            # 3. Manual buildings skipped when native buildings automation is active (prevents idle zero-employment builds)
            if use_manual_buildings and gold >= reserve + 50.0 and len(constructions) < max(3, owned):
                sorted_locs = sorted(
                    locs,
                    key=lambda l: (parse_num(l.get("control")) * 2.0 + parse_num(l.get("pop_num"))),
                    reverse=True,
                )
                built_one = False
                for loc in sorted_locs:
                    lt = loc.get("tag", "")
                    if not lt or lt in active_loc_tags:
                        continue
                    for bt in building_order:
                        if (lt, bt) in built_buildings:
                            continue
                        res = submit_action("buildings", {"type": "construct_building", "location": lt, "building_type": bt}, f"Cycle {cycle}: build {bt} in {lt}")
                        if res.get("status") == "executed_acked":
                            new_gold = parse_num((res.get("ack_payload") or {}).get("gold"))
                            built_buildings.add((lt, bt))
                            if new_gold < gold - 0.1:
                                cycle_actions.append(f"build:{lt}/{bt}({gold:.1f}->{new_gold:.1f})")
                                gold = new_gold
                                built_one = True
                                break
                    if built_one:
                        break

            # 4. Gravel road when comfortably wealthy (actual cost ~165g)
            if gold >= reserve + 175.0:
                for nl in nbr_locs:
                    nt = nl.get("tag", "")
                    if nl.get("owner_tag") == tag and nt and (cap_tag, nt) not in built_roads:
                        res = submit_action("economy", {"type": "construct_road", "road_type": "gravel_road", "from": cap_tag, "to": nt}, f"Cycle {cycle}: road {cap_tag}->{nt}")
                        built_roads.add((cap_tag, nt))
                        if res.get("status") == "executed_acked":
                            new_gold = parse_num((res.get("ack_payload") or {}).get("gold"))
                            if new_gold < gold - 0.1:
                                cycle_actions.append(f"road:{cap_tag}->{nt}({gold:.1f}->{new_gold:.1f})")
                                gold = new_gold
                                break

            # 5. Urbanization (rural -> town) once rich
            if gold >= 380.0 and cap_rank in ("乡村", "Rural Settlement"):
                res = submit_action("economy", {"type": "upgrade_location_rank", "location": cap_tag, "rank": "town"}, f"Cycle {cycle}: upgrade {cap_tag} to town")
                if res.get("status") == "executed_acked":
                    new_gold = parse_num((res.get("ack_payload") or {}).get("gold"))
                    if new_gold < gold - 0.1:
                        cycle_actions.append(f"rank_town:{cap_tag}({gold:.1f}->{new_gold:.1f})")
                        gold = new_gold

            # 6. War defense: immediately raise levies if at war with 0 raised army
            if len(wars) > 0 and parse_num(ov.get("army_size")) == 0 and war_levy_cooldown < cycle:
                lres = submit_action("military", {"type": "raise_all_levies", "unit_type": "army"}, f"Cycle {cycle}: wartime levy raise")
                if lres.get("status") == "executed_acked":
                    cycle_actions.append("levy:raise_army")
                war_levy_cooldown = cycle + 4

            # 7. Proactive colonization of adjacent uncolonized passable provinces
            if (
                auto_colonize
                and (cycle % 5 == 0 or focus == "colonize")
                and len(charters) == 0
                and gold >= reserve + 50.0
                and parse_num(pop) >= 5500
            ):
                owned_provs = {str(l.get("prov_def_tag") or "") for l in locs if l.get("prov_def_tag")}
                water_topos = {"湖泊", "Lake", "海洋", "Ocean", "沿海", "Coastal"}
                candidate_prov = ""
                for loc in locs[:3]:
                    lt = loc.get("tag", "")
                    if not lt:
                        continue
                    lsc, ldet = api("GET", f"/api/v1/live/location/{lt}")
                    if lsc != 200:
                        continue
                    for nl in ldet.get("neighbor_locations", []):
                        pd = str(nl.get("prov_def_tag") or "").strip()
                        if (
                            nl.get("owner_tag", "") == ""
                            and parse_num(nl.get("pop")) > 0
                            and nl.get("topography", "") not in water_topos
                            and pd
                            and pd not in owned_provs
                            and pd not in tried_charter_provs
                        ):
                            candidate_prov = pd
                            break
                    if candidate_prov:
                        break
                if candidate_prov:
                    tried_charter_provs.add(candidate_prov)
                    eb_c = error_log_lines()
                    cres = submit_action(
                        "economy",
                        {"type": "create_colonial_charter", "province_definition": candidate_prov},
                        f"Cycle {cycle}: colonial charter {candidate_prov}",
                    )
                    ed_c = error_log_lines() - eb_c
                    if cres.get("status") == "executed_acked" and ed_c <= 2:
                        cycle_actions.append(f"charter:{candidate_prov}")
                    elif ed_c > 2:
                        print(f"[COLONIZE] charter {candidate_prov} emitted +{ed_c} err lines; skipping", flush=True)

            # 8. Diplomacy / CB / Opportunistic War against weaker neighbor
            target_c = None
            if nbr_countries:
                if target_override:
                    for c in nbr_countries:
                        if str(c.get("tag", "")).upper() == target_override:
                            target_c = c
                            break
                if target_c is None:
                    target_c = min(nbr_countries, key=lambda c: parse_num(c.get("levy_power")) + parse_num(c.get("army_size")))
            if target_c:
                wt = str(target_c.get("tag", "")).upper()
                if diplomats >= 2.0 and wt and spy_cooldown.get(wt, 0) < cycle:
                    sres = submit_action("diplomacy", {"type": "add_spy_network", "target": wt, "value": 10.0}, f"Cycle {cycle}: spy +10 on {wt}")
                    if sres.get("status") == "executed_acked":
                        spy_count[wt] = spy_count.get(wt, 0) + 1
                        cycle_actions.append(f"spy:{wt}+10")
                    spy_cooldown[wt] = cycle + 8
                if wt and spy_count.get(wt, 0) >= 2 and wt not in cb_targets:
                    cbres = submit_action("diplomacy", {"type": "add_casus_belli", "target": wt, "cb": "cb_beaver_wars"}, f"Cycle {cycle}: fabricate cb_beaver_wars on {wt}")
                    if cbres.get("status") == "executed_acked":
                        cb_targets.add(wt)
                        cycle_actions.append(f"cb:{wt}")
                our_pwr = parse_num(ov.get("levy_power")) + parse_num(ov.get("army_size"))
                their_pwr = parse_num(target_c.get("levy_power")) + parse_num(target_c.get("army_size"))
                ratio_needed = 1.15 if focus == "war" else 1.35
                if (
                    auto_war
                    and len(wars) == 0
                    and wt in cb_targets
                    and gold >= 180.0
                    and their_pwr > 0.0
                    and our_pwr >= their_pwr * ratio_needed
                ):
                    wres = submit_action("military", {"type": "declare_war", "target": wt, "cb": "cb_beaver_wars"}, f"Cycle {cycle}: declare war on {wt}")
                    if wres.get("status") == "executed_acked":
                        cycle_actions.append(f"war:{wt}")
                        lres = submit_action("military", {"type": "raise_all_levies", "unit_type": "army"}, f"Cycle {cycle}: raise levies for war vs {wt}")
                        if lres.get("status") == "executed_acked":
                            cycle_actions.append("levy:raise_army")
                        war_levy_cooldown = cycle + 4

            # 9. Periodic checkpoint save (brief pause around save to keep error.log flat)
            if save_every > 0 and year > 0 and year >= last_save_year + save_every:
                snap_name = f"eu5_{tag.lower()}_cp_{year}"
                sres, s_err = pause_and_save(snap_name, f"Checkpoint {year}")
                if sres.get("status") == "executed_acked":
                    last_save_year = year
                    cycle_actions.append(f"save:{snap_name}(+{s_err}e)")
                    if s_err <= 30:
                        last_err = error_log_lines()

            elapsed = time.time() - t_start
            months_elapsed = (ym[0] - start_ym[0]) * 12 + (ym[1] - start_ym[1]) if (ym != (0, 0) and start_ym != (0, 0)) else 0
            mpm = (months_elapsed / (elapsed / 60.0)) if elapsed > 5.0 and months_elapsed > 0 else 0.0

            phase_label = "DOMESTIC" if in_domestic_phase else "EXPAND"
            err_post = error_log_lines()
            rec = {
                "cycle": cycle,
                "elapsed_s": round(elapsed, 1),
                "months_elapsed": months_elapsed,
                "months_per_min": round(mpm, 2),
                "phase": phase_label,
                "tag": tag,
                "date": date,
                "year": year,
                "owned_locations": owned,
                "pop": pop,
                "gold": round(gold, 2),
                "income": round(income, 4),
                "stab": round(stab, 2),
                "tribal_cohesion": round(cohesion, 2),
                "avg_estate_sat": round(avg_sat, 4),
                "avg_estate_target": round(avg_target, 4),
                "estate_tax": round(estate_tax, 4),
                "diplomats": round(diplomats, 2),
                "army": ov.get("army_size"),
                "navy": ov.get("navy_size"),
                "levy_power": ov.get("levy_power"),
                "active_constructions": len(constructions),
                "cabinet_active": sum(1 for c in cabinet if c.get("action")),
                "colonial_charters": len(charters),
                "wars": len(wars),
                "subjects": len(subjects),
                "neighbor_countries": len(nbr_countries),
                "research_active": res_active,
                "research": ov.get("research_name"),
                "error_log_lines": err_post,
                "error_log_delta": err_post - last_err,
                "debug_log_bytes": debug_log_bytes(),
                "stall_cycles": stall_cycles,
                "actions": cycle_actions,
            }
            with OUT_LOG.open("a", encoding="utf-8") as f:
                f.write(json.dumps(rec, ensure_ascii=False) + "\n")
            actions_taken.extend(cycle_actions)
            last_err = err_post

            print(
                f"[C{cycle:02d} | {date}] locs={owned} pop={pop} gold={gold:.2f} inc={income:.3f} "
                f"stab={stab:.0f} sat={avg_sat*100:.0f}%/{avg_target*100:.0f}% tax={estate_tax:.2f} "
                f"phase={phase_label} cab={rec['cabinet_active']}/{len(cabinet)} "
                f"res={res_active} build={len(constructions)} levy={ov.get('levy_power')} "
                f"charters={len(charters)} wars={len(wars)} "
                f"mpm={mpm:.1f} err={err_post}(+{rec['error_log_delta']}) dbg={rec['debug_log_bytes']}B "
                f"acts={cycle_actions}",
                flush=True,
            )

            if stall_cycles >= 3:
                print(f"[STALL WARN] Date stuck at {date} for {stall_cycles} cycles; stopping cleanly for inspection.", flush=True)
                break

            if cycle < cycles:
                if mode == "run_months":
                    rm = submit_action("time", {"type": "run_months", "months": 12}, f"Cycle {cycle}: run_months 12")
                    print(f"  -> run_months(12): {rm.get('status')}", flush=True)
                    time.sleep(cycle_wait)
                else:
                    if str(ov.get("is_paused")) == "1" or str(ov.get("speed")) != "5":
                        submit_action("time", {"type": "control_time", "pause": False, "speed": 5}, f"Cycle {cycle}: speed 5")
                    time.sleep(cycle_wait)
    finally:
        submit_action("time", {"type": "control_time", "pause": True}, "Pause at end of autonomous batch")
        api("PUT", "/api/v1/policy", orig_pol)
        total_elapsed = time.time() - t_start
        print(
            f"[DONE] elapsed={total_elapsed:.1f}s actions={len(actions_taken)} "
            f"err_final={error_log_lines()} dbg_final={debug_log_bytes()}B policy_restored={orig_pol['level']}",
            flush=True,
        )


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--cycles", type=int, default=22)
    ap.add_argument("--cycle-wait", type=float, default=15.0)
    ap.add_argument("--mode", choices=["speed5", "run_months"], default="speed5")
    ap.add_argument("--save-every", type=int, default=0)
    ap.add_argument("--fresh", action="store_true")
    ap.add_argument("--max-err-delta", type=int, default=60)
    ap.add_argument("--no-auto-systems", action="store_true")
    args = ap.parse_args()
    run_agent(args.cycles, args.cycle_wait, args.mode, args.save_every, args.fresh, args.max_err_delta, not args.no_auto_systems)


if __name__ == "__main__":
    main()
