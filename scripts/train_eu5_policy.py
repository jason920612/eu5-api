"""Train a compact multi-head policy on historical EU5 telemetry and decisions."""
import argparse
from bisect import bisect_right
from collections import Counter, defaultdict
import datetime as dt
import json
from pathlib import Path
import re
import sqlite3

import numpy as np

from eu5_local_brain import (CABINET, DEFAULT_WEIGHTS, FAMILIES, HEADS, SHIFTS, VERSION,
                             features, financial_features, number, plan, predict)


def timestamp(value):
    return dt.datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()


def overview(raw):
    ov = dict(raw)
    groups = {"estate": "estates", "cabinet": "cabinet", "active_war": "active_wars",
              "active_disaster": "active_disasters", "colonial_charter": "colonial_charters"}
    for row in ov.pop("rows", []) or []:
        if row.get("kind") == "overview_meta":
            ov.update(row)
        elif row.get("kind") in groups:
            ov.setdefault(groups[row["kind"]], []).append(row)
    return ov


def targets(record):
    action = (record.get("actions") or [{}])[0]
    kind = action.get("type")
    family, cabinet, shift = ("review" if kind else "hold"), -1, -1
    if kind == "assign_cabinet" and action.get("action_id") in CABINET:
        family, cabinet = "cabinet", CABINET.index(action["action_id"])
    if kind == "change_societal_value":
        key, delta = action.get("value_type"), number(action.get("delta"))
        for i, label in enumerate(SHIFTS):
            name, step = label.split(":")
            if key == name and delta * int(step) > 0:
                family, shift = "society", i
    t = record.get("toggles") or {}
    return [FAMILIES.index(family), cabinet, shift, *(int(t.get(k, -1)) for k in HEADS[-1])]


def feasible_targets(ov, y):
    # The local controller never replaces a serving minister or pushes an axis past its limit.
    # Keep unsupported actions as "review", and distinguish rejected proposals from successes.
    if y[1] >= 0 and not any(not slot.get("action") for slot in ov.get("cabinet", [])):
        return [FAMILIES.index("hold"), -1, -1, *y[3:]]
    if y[2] >= 0:
        name, step = SHIFTS[y[2]].split(":")
        value = (ov.get("societal_values") or {}).get(name)
        if value not in (None, "") and abs(number(value) + int(step)) > 100:
            return [FAMILIES.index("hold"), -1, -1, *y[3:]]
    return y


def examples(data, max_age=90):
    # Read-only. Match the latest completed pre-decision overview, never later results.
    db = (data / "eu5_state.db").resolve()
    by_date = defaultdict(list)
    con = sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)
    try:
        for stamp, raw in con.execute(
                "SELECT updated_at, result_json FROM action_log WHERE kind='live_query' "
                "AND status='executed_acked' AND result_json IS NOT NULL ORDER BY updated_at"):
            obj = json.loads(raw)
            if obj.get("query") == "overview" and obj.get("date") and obj.get("tag"):
                by_date[obj["date"]].append((timestamp(stamp), overview(obj)))
    finally:
        con.close()
    rows, skipped = [], Counter()
    seen = set()
    for line in (data / "ono_brain_decisions.jsonl").read_text(encoding="utf-8-sig").splitlines():
        if not line.strip():
            continue
        d = json.loads(line)
        event = str(d.get("event") or "")
        if (not event or "smoke" in event or str(d.get("model", "")).startswith("eu5-policy")
                or d.get("proposer_fallback") or not isinstance(d.get("actions"), list)):
            skipped["ineligible"] += 1
            continue
        ts = timestamp(d["ts"])
        bucket = by_date.get(d.get("date"), [])
        index = bisect_right(bucket, ts, key=lambda pair: pair[0]) - 1
        if index < 0 or ts - bucket[index][0] > max_age:
            skipped["no_recent_same_date"] += 1
            continue
        _, ov = bucket[index]
        if (d.get("tag") and d["tag"] != ov["tag"]) or number(ov.get("owned_locations")) <= 0:
            skipped["tag_or_game_over"] += 1
            continue
        key = (ov["tag"], ov["date"])
        if key in seen:
            skipped["duplicate_state"] += 1
            continue
        seen.add(key)
        rows.append((ts, ov, event, targets(d)))
    rows.sort(key=lambda r: r[0])
    return rows, dict(skipped)


def fit(x, y, epochs=150, seed=42):
    rng = np.random.default_rng(seed)
    mean, scale = x.mean(axis=0), x.std(axis=0).clip(min=1e-4)
    x = ((x - mean) / scale).clip(-4, 4)
    n, inputs = x.shape
    hidden, outputs = 20, sum(map(len, HEADS))
    params = [rng.normal(0, inputs ** -.5, (inputs, hidden)), np.zeros(hidden),
              rng.normal(0, hidden ** -.5, (hidden, outputs)), np.zeros(outputs)]
    # Adam on masked categorical and binary cross-entropies. Missing labels do not vote.
    m, v = [np.zeros_like(w) for w in params], [np.zeros_like(w) for w in params]
    w, b, u, c = params
    for step in range(1, epochs + 1):
        h = np.tanh(x @ w + b)
        scores = h @ u + c
        grad = np.zeros_like(scores)
        start = 0
        for i, labels in enumerate(HEADS[:-1]):
            span = slice(start, start + len(labels))
            valid = np.flatnonzero(y[:, i] >= 0)
            if valid.size:
                logits = scores[valid, span]
                z = np.exp(logits - logits.max(axis=1, keepdims=True))
                sm = z / z.sum(axis=1, keepdims=True)
                sm[np.arange(len(valid)), y[valid, i]] -= 1
                grad[valid, span] = sm * (1.0 if i == 0 else .55) / len(valid)
            start += len(labels)
        binary = y[:, 3:]
        grad[:, start:] = np.where(binary >= 0, 1 / (1 + np.exp(-scores[:, start:])) - binary, 0) * .25 / n
        dh = (grad @ u.T) * (1 - h * h)
        grads = [x.T @ dh + .004*w, dh.sum(axis=0), h.T @ grad + .004*u, grad.sum(axis=0)]
        for a, g, first, second in zip(params, grads, m, v):
            first[:] = .9 * first + .1 * g
            second[:] = .999 * second + .001 * g * g
            a -= .018 * (first / (1 - .9**step)) / (np.sqrt(second / (1 - .999**step)) + 1e-8)
    return {
        "version": VERSION, "features": list(features({}, "")), "heads": list(map(list, HEADS)),
        "threshold": .5, "parameters": sum(p.size for p in params),
        "mean": mean.round(8).tolist(), "scale": scale.round(8).tolist(),
        "layers": [[a.T.round(7).tolist(), bias.round(7).tolist()] for a, bias in ((w, b), (u, c))],
    }


def evaluate(model, rows, majority):
    scores = defaultdict(list)
    distribution = Counter()
    for _, ov, event, y in rows:
        heads = predict(model, features(ov, event))
        expected = FAMILIES[y[0]]
        choice = max(heads[0], key=heads[0].get)
        distribution[expected] += 1
        scores["majority_baseline"].append(expected == majority)
        scores["always_hold"].append(expected == "hold")
        scores["family"].append(choice == expected)
        ctx = {"overview": ov, "trigger_event": event}
        _, _, acts, _, _ = plan(ctx, model)
        scores["action_emitted"].append(bool(acts))
        if acts:
            scores["emitted_family_match"].append(choice == expected)
        for j, name in enumerate(("cabinet", "society"), 1):
            if y[j] >= 0:
                scores[name + "_given_family"].append(max(heads[j], key=heads[j].get) == HEADS[j][y[j]])
        for j, name in enumerate(HEADS[-1], 3):
            if y[j] >= 0:
                scores[name].append((heads[-1][name] >= .5) == y[j])
                scores[name + "_always_on"].append(y[j] == 1)
    return {"distribution": dict(distribution),
            **{k: {"n": len(v), "rate": round(sum(v)/len(v), 4)} for k, v in scores.items()}}


def fit_rows(rows):
    return fit(np.asarray([list(features(ov, event).values()) for _, ov, event, _ in rows]),
               np.asarray([row[-1] for row in rows]))


def walk_forward(rows, split, block=12):
    """Simulate retraining on new reference demonstrations, never on the model's own actions."""
    correct, persistence, matched = 0, 0, 0
    for i in range(split, len(rows), block):
        model = fit_rows(rows[:i])
        for _, ov, event, y in rows[i:i + block]:
            family = predict(model, features(ov, event))[0]
            expected = FAMILIES[y[0]]
            correct += int(max(family, key=family.get) == expected)
            persistence += int(rows[i-1][-1][0] == y[0])
            matched += 1
    return {"block": block, "n": matched, "family": round(correct / matched, 4),
            "repeat_last_known_label": round(persistence / matched, 4)}


def reserve_examples(path):
    """A positive label means gold fell below one unit in the next six consecutive reports."""
    window, result = [], []
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        if not line.strip():
            continue
        d = json.loads(line)
        if d.get("event") != "monthly_pulse":
            continue
        parts = re.findall(r"\d+", str(d.get("date")))
        if len(parts) < 2 or any(d.get(k) is None for k in ("month_idx", "gold", "inc", "stab", "pop", "locs", "levy")):
            window.clear()
            continue
        month = int(parts[0])*12 + int(parts[1])
        if window and (month != window[-1][0] + 1 or d["month_idx"] != window[-1][1]["month_idx"] + 1):
            window.clear()
        window.append((month, d))
        if len(window) == 7:
            _, state = window.pop(0)
            result.append((financial_features(state), int(any(number(f["gold"]) < 1 for _, f in window)),
                           int(number(state["gold"]) < 1)))
    return result


def train_reserve(path):
    examples = reserve_examples(path)
    if len(examples) < 100:
        return None
    x = np.asarray([r[0] for r in examples])
    y = np.asarray([r[1] for r in examples])
    split = int(.8 * len(y))
    # Leave a full forecast horizon out of training to avoid overlapping test labels.
    n = split - 6
    if len(set(y[:n])) < 2:
        return None
    mean, scale = x[:n].mean(axis=0), x[:n].std(axis=0).clip(min=1e-4)
    X = np.column_stack((((x - mean) / scale).clip(-4, 4), np.ones(len(x))))
    weights = np.zeros(X.shape[1])
    for _ in range(600):
        probs = 1 / (1 + np.exp(-X[:n] @ weights))
        grad = X[:n].T @ (probs - y[:n]) / n
        grad[:-1] += .002 * weights[:-1]
        weights -= .25 * grad
    preds = 1 / (1 + np.exp(-X[split:] @ weights))
    baseline = np.asarray([r[2] for r in examples[split:]])
    truth = y[split:]
    def metrics(p):
        flagged = p >= .65
        return {"brier": round(float(np.mean((p - truth)**2)), 4),
                "alerts": int(flagged.sum()), "correct_alerts": int(truth[flagged].sum()),
                "missed": int(truth[~flagged].sum())}
    return {"weights": weights[:-1].tolist(), "bias": float(weights[-1]), "mean": mean.tolist(),
            "scale": scale.tolist(), "train": n, "gap": 6, "test": len(truth),
            "forecast": metrics(preds), "current_gold_under_one": metrics(baseline)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", type=Path, required=True, help="Directory with decisions JSONL and eu5_state.db")
    parser.add_argument("--output", type=Path, default=DEFAULT_WEIGHTS)
    args = parser.parse_args()
    rows, skipped = examples(args.data)
    if len(rows) < 50:
        parser.error(f"Only {len(rows)} matched examples. Need at least 50.")
    split = int(.8 * len(rows))
    adjusted = [(ts, ov, ev, feasible_targets(ov, y)) for ts, ov, ev, y in rows]
    train, test = adjusted[:split], adjusted[split:]
    x = np.asarray([list(features(ov, event).values()) for _, ov, event, _ in train])
    y = np.asarray([row[-1] for row in train])
    if any(not (y[:, j] >= 0).any() for j in range(y.shape[1])):
        parser.error("Training data missing labels for one or more heads.")
    raw_y = np.asarray([r[-1] for r in rows[:split]])
    raw_model = fit(x, raw_y)
    model = fit(x, y)
    majority = FAMILIES[Counter(y[:, 0]).most_common(1)[0][0]]
    report = {
        "split": "chronological 80/20 by decision timestamp, unique (tag, game date)",
        "seed": 42, "epochs": 150, "train": len(train), "test": len(test), "skipped": skipped,
        "countries_train": dict(Counter(r[1]["tag"] for r in train)),
        "countries_test": dict(Counter(r[1]["tag"] for r in test)),
        "raw_imitation": evaluate(raw_model, rows[split:], FAMILIES[Counter(raw_y[:, 0]).most_common(1)[0][0]]),
        "policy_filtered": {
            "relabelled_train": int((y[:, 0] != raw_y[:, 0]).sum()),
            "relabelled_test": sum(a[-1] != b[-1] for a,b in zip(rows[split:], test)),
            "training_majority": majority, "test_metrics": evaluate(model, test, majority),
        },
    }
    report["walk_forward_filtered"] = walk_forward(adjusted, split)
    report["deployment_examples"] = len(adjusted)
    model = fit_rows(adjusted)
    history = args.data / "ono_event_log.jsonl"
    if history.exists() and (reserve := train_reserve(history)):
        model["reserve"] = reserve
        model["parameters"] += len(reserve["weights"]) + 1
        report["reserve"] = {k: v for k,v in reserve.items() if k not in ("bias", "weights", "mean", "scale")}
    model["training"] = report
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(model, separators=(",", ":"), allow_nan=False) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    print(f"Saved {model['parameters']} parameters, {args.output.stat().st_size} bytes")


if __name__ == "__main__":
    main()
