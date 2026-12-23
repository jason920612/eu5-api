"""Small supervised EU5 policy. Inference needs only Python's standard library."""
from __future__ import annotations

import datetime as dt
import functools
import json
import math
import os
from pathlib import Path
import re
import time

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_WEIGHTS = ROOT / "models" / "eu5_policy.json"
FAMILIES = ("hold", "cabinet", "society", "review")
CABINET = ("stabilize_country", "alleviate_concerns", "encourage_migration",
           "develop_province", "increase_control_province", "appease_estate")
VALUES = ("centralization_vs_decentralization", "aristocracy_vs_plutocracy",
          "traditionalist_vs_innovative", "mercantilism_vs_free_trade",
          "serfdom_vs_free_subjects")
SHIFTS = tuple(f"{name}:{delta}" for name, delta in zip(VALUES, (-10, -5, 10, 10, 10)))
HEADS = (FAMILIES, CABINET, SHIFTS, ("save_treasury", "enable_expansion_automation"))
VERSION = "eu5-policy-v1"


def number(value):
    try:
        text = str(value).replace(",", "").strip().rstrip("%")
        scale = {"K": 1000, "M": 1000000}.get(text[-1:].upper(), 1)
        v = float(text[:-1] if scale > 1 else text) * scale
        return v if math.isfinite(v) else 0.0
    except (ValueError, TypeError):
        return 0.0


def financial_features(ov):
    """Features common to monthly telemetry and current live observations."""
    gold = number(ov.get("gold"))
    return [
        math.copysign(math.log1p(abs(gold)), gold),
        number(ov.get("income", ov.get("inc"))),
        number(ov.get("stab", ov.get("stability"))) / 100,
        number(ov.get("levy_power", ov.get("levy"))),
        math.log1p(max(0, number(ov.get("pop")))),
        number(ov.get("locs", ov.get("owned_locations"))),
    ]


def reserve_risk(model, ov):
    forecast = model.get("reserve")
    if not forecast or any(ov.get(k) in (None, "") for k in ("gold", "pop")):
        return None
    scaled = [max(-4, min(4, (v - mean) / scale)) for v, mean, scale in
              zip(financial_features(ov), forecast["mean"], forecast["scale"])]
    z = forecast["bias"] + sum(w * v for w, v in zip(forecast["weights"], scaled))
    return 1 / (1 + math.exp(-z))


def features(ov, event):
    """Shared by training and inference. Never use the proposed action or its outcome."""
    estates = [e for e in ov.get("estates", []) if number(e.get("power")) > 0]
    cabinet = ov.get("cabinet") or []
    sat = [number(e.get("satisfaction")) for e in estates]
    sv = ov.get("societal_values") or {}
    gold = number(ov.get("gold"))
    return {
        "treasury": math.copysign(math.log1p(abs(gold)), gold),
        "income": number(ov.get("income")),
        "stability": number(ov.get("stab", ov.get("stability"))),
        "cohesion": number(ov.get("coh", ov.get("tribal_cohesion"))),
        "legitimacy": number(ov.get("legitimacy")),
        "prestige": number(ov.get("prestige")),
        "population": math.log1p(max(0, number(ov.get("pop")))),
        "locations": number(ov.get("locs", ov.get("owned_locations"))),
        "levy": number(ov.get("levy_power")),
        "army": math.log1p(max(0, number(ov.get("army_size")))),
        "exhaustion": number(ov.get("war_exhaustion")),
        "diplomats": number(ov.get("diplomats")),
        "tribal": float(str(ov.get("gov_type")).lower() in ("tribe", "部落")),
        "wars": float(bool(ov.get("active_wars"))),
        "charters": len(ov.get("colonial_charters") or []),
        "min_sat": min(sat, default=0),
        "avg_sat": sum(sat) / max(1, len(sat)),
        "cabinet": len(cabinet),
        "busy": sum(bool(c.get("action")) for c in cabinet),
        "periodic": float(event.startswith("periodic") or event == "monthly_pulse"),
        "parliament": float(event.startswith("parliament")),
        "conflict": float("war" in event or "revolt" in event),
        "has_values": float(bool(sv)),
        **{name: number(sv.get(name)) for name in VALUES},
    }


@functools.lru_cache(maxsize=2)
def load_model(path):
    model = json.loads(Path(path).read_text(encoding="utf-8"))
    if (model["version"] != VERSION or model["heads"] != [list(h) for h in HEADS]
            or model["features"] != list(features({}, ""))):
        raise ValueError("EU5 policy schema mismatch. Retrain before use.")
    return model


def predict(model, inputs):
    x = [max(-4, min(4, (inputs[k] - mean) / std))
         for k, mean, std in zip(model["features"], model["mean"], model["scale"])]
    for i, (weights, bias) in enumerate(model["layers"]):
        x = [sum(v * w for v, w in zip(x, row)) + b for row, b in zip(weights, bias)]
        if i == 0:
            x = list(map(math.tanh, x))
    heads = []
    for head in HEADS[:-1]:
        z, x = x[:len(head)], x[len(head):]
        probs = [math.exp(s - max(z)) for s in z]
        heads.append({k: v / sum(probs) for k, v in zip(head, probs)})
    heads.append({k: 1 / (1 + math.exp(-v)) for k, v in zip(HEADS[-1], x)})
    return heads


def plan(ctx, model):
    ov = ctx.get("overview") or {}
    event = str(ctx.get("trigger_event") or "")
    family, cabinet, shift, toggles = predict(model, features(ov, event))
    choice = max(family, key=family.get)
    actions = []
    reason = ""
    directive = ctx.get("directive") or {}
    if directive.get("stop") or directive.get("pause"):
        reason = "player_stop"
    elif not ov.get("tag") or not ov.get("date") or number(ov.get("locs", ov.get("owned_locations"))) <= 0:
        reason = "incomplete_or_game_over"
    elif (number(ov.get("is_showing_dialog")) or str(ov.get("is_showing_dialog")).lower() in ("true", "yes")
          or ctx.get("dialog") or ctx.get("pending_events")):
        reason = "dialog"
    elif ov.get("active_wars") or ov.get("active_disasters") or event in (
            "revolt_start", "war_declared", "civil_war_start", "bankruptcy"):
        reason = "crisis"
    elif choice == "review" or family[choice] < model["threshold"]:
        reason = "unfamiliar_or_uncertain"
    if reason:
        return choice, family, [], {}, reason
    if choice == "cabinet":
        aid = max(cabinet, key=cabinet.get)
        slots = ov.get("cabinet") or []
        if cabinet[aid] < 0.45 or not any(not slot.get("action") for slot in slots):
            reason = "no_confident_vacant_assignment"
        else:
            act = {"type": "assign_cabinet", "action_id": aid}
            if aid in ("encourage_migration", "develop_province", "increase_control_province"):
                location = str(ov.get("capital_tag") or "")
                if not re.fullmatch(r"[A-Za-z0-9_]+", location):
                    reason = "missing_target"
                act["target_location"] = location
            if not reason:
                actions.append(act)
    if choice == "society":
        label = max(shift, key=shift.get)
        name, delta = label.split(":")
        value = (ov.get("societal_values") or {}).get(name)
        previous = ctx.get("previous_decisions_context") or []
        last = previous[-1].get("chosen_actions", []) if previous else []
        if (shift[label] < 0.45 or value in (None, "")
                or abs(number(value) + int(delta)) > 100
                or any(a.startswith("sv:" + name + "(") for a in last)):
            reason = "uncertain_missing_saturated_or_repeated_shift"
        else:
            actions.append({"type": "change_societal_value", "value_type": name, "delta": int(delta)})
    switches = {name: p >= .5 for name, p in toggles.items() if p >= .65 or p <= .35}
    if not directive.get("auto_colonize", True) or not directive.get("auto_war", True):
        switches.pop("enable_expansion_automation", None)
    return choice, family, actions, switches, reason


def decide_local(ctx):
    start = time.perf_counter()
    model = load_model(os.environ.get("EU5_LOCAL_MODEL", DEFAULT_WEIGHTS))
    choice, probs, actions, toggles, reason = plan(ctx, model)
    ov = ctx.get("overview") or {}
    risk = reserve_risk(model, ov)
    # The teacher often attempted impossible or ineffective actions. Keep its
    # proposals visible while only applying the local reserve safeguard by default.
    experimental = (ctx.get("directive") or {}).get("experimental_actions") is True
    suggested = actions
    suggested_toggles = toggles
    if not experimental:
        actions = []
        toggles = {}
    if risk is not None and reason not in ("dialog", "incomplete_or_game_over", "player_stop"):
        if risk >= .65:
            toggles = {**toggles, "save_treasury": True}
        elif risk <= .25 and (ctx.get("state_building") or {}).get("cash_saver_on") is True:
            toggles = {**toggles, "save_treasury": False}
    rec = {
        "ts": dt.datetime.now(dt.timezone.utc).isoformat(),
        "date": ov.get("date"), "tag": ov.get("tag"), "event": ctx.get("trigger_event"),
        "model": VERSION, "cost": 0.0, "remote_tokens": 0,
        "primary_choice": choice, "primary_conf": round(probs[choice], 4),
        "reserve_risk": None if risk is None else round(risk, 4),
        "suggested_actions": suggested, "suggested_toggles": suggested_toggles,
        "experimental_actions": experimental,
        "actions": actions, "toggles": toggles, "abstention": reason,
        "reasoning": f"EU5 local {choice} ({probs[choice]:.0%}) {reason}".strip(),
        "latency_ms": round((time.perf_counter() - start) * 1000, 3),
    }
    data = Path(os.getenv("EU5_AGENT_DATA_DIR", ROOT / "data"))
    path = Path(os.getenv("EU5_LOCAL_DECISION_LOG", data / "ono_brain_decisions.jsonl"))
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")
    return rec
