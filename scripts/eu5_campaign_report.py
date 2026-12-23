"""Build a batch report from the campaign logs without querying EU5."""
from __future__ import annotations

import argparse
from bisect import bisect_right
from collections import Counter, defaultdict, deque
from datetime import datetime, timezone
from itertools import chain
import json
from pathlib import Path
import re
import tempfile

if __package__:
    from .eu5_event_reactor import DECISION_EVENTS, dialog_record
    from .eu5_campaign_sources import source_lines
    from .eu5_campaign_dialogs import dialog_lines, summarize_dialogs
    from .eu5_campaign_options import audit_options, option_lines
else:
    from eu5_event_reactor import DECISION_EVENTS, dialog_record
    from eu5_campaign_sources import source_lines
    from eu5_campaign_dialogs import dialog_lines, summarize_dialogs
    from eu5_campaign_options import audit_options, option_lines


STATUS = {"pending": "未開始", "running": "進行中", "complete": "已完成",
          "eliminated": "零領地，提前結束", "paused": "暫停", "blocked": "受阻"}
HOOKS = {
    "國家代號改變": ("country_formed",),
    "領地數量改變": ("location_owner_changed",),
    "統治者改變": ("ruler_death",),
    "新增戰爭": ("war_declared", "civil_war_start"),
    "離開戰爭": ("war_ended", "civil_war_won"),
    "殖民特許移除": ("charter_finished", "colonial_charter_failed"),
    "總覽新增彈窗": ("dialog_opened",),
    "政體改變": (),
    "首都改變": (),
    "災難改變": (),
    "研究項目改變": (),
    "內閣人選改變": (),
    "已知制度改變": (),
}
INDEXED = {name for names in HOOKS.values() for name in names}
WORLD_FIELDS = ("owned_locations", "pop", "gold", "income", "stability",
                "army_size", "levy_power", "war_exhaustion")


def text(value, limit=96):
    clean = str(value if value is not None else "").replace("\x15", "")
    return " ".join(clean.split())[:limit]


def game_date(value):
    parts = re.fullmatch(r"(\d{3,4})\s*[年./-]\s*(\d{1,2})\s*[月./-]\s*(\d{1,2})日?", text(value))
    if parts:
        year, month, day = map(int, parts.groups())
        if 1 <= month <= 12 and 1 <= day <= 31:
            return (year * 12 + month - 1, day)
    return None


def rows(path, issues):
    """A report may run while the collector is appending its next line."""
    if not path.is_file():
        return
    with path.open("rb") as stream:
        for line in stream:
            if not line.strip():
                continue
            try:
                row = json.loads(line)
                if not isinstance(row, dict) or type(row.get("segment")) is not int or row["segment"] < 1:
                    raise ValueError
            except (ValueError, RecursionError):
                issues[path.name] += 1
                continue
            yield row


def changes(old, new):
    for field, label in (("tag", "國家代號改變"), ("owned_locations", "領地數量改變"),
                         ("ruler", "統治者改變"), ("gov_type", "政體改變"), ("capital_tag", "首都改變")):
        before, after = text(old.get(field)), text(new.get(field))
        if field == "owned_locations":
            before, after = before.replace(",", ""), after.replace(",", "")
        if before and after and before != after:
            yield label, f"{before} → {after}"

    if str(old.get("is_showing_dialog")).lower() in ("0", "false", "no") and (
            str(new.get("is_showing_dialog")).lower() in ("1", "true", "yes")):
        yield "總覽新增彈窗", "0 → 1"

    if all(str(r.get("research_active")) in ("0", "1") and "research_name" in r for r in (old, new)):
        names = [text(r["research_name"]) if str(r["research_active"]) == "1" else "未研究"
                 for r in (old, new)]
        if all(names) and names[0] != names[1]:
            yield "研究項目改變", " → ".join(names)

    for field, key in (("active_wars", "name"), ("active_disasters", "name"),
                       ("cabinet", "character"), ("known_institutions", "name"),
                       ("colonial_charters", "destination")):
        # A missing list is not evidence of peace or the absence of disasters.
        if not all(isinstance(state.get(field), list) for state in (old, new)):
            continue
        if any(not isinstance(r, dict) or not text(r.get(key))
               for state in (old, new) for r in state[field]):
            continue
        before, after = ({text(r[key]) for r in state[field]} for state in (old, new))
        if field == "active_wars":
            if after - before:
                yield "新增戰爭", ", ".join(sorted(after - before))[:120]
            if before - after:
                yield "離開戰爭", ", ".join(sorted(before - after))[:120]
        elif field == "colonial_charters" and before - after:
            yield "殖民特許移除", ", ".join(sorted(before - after))[:120]
        elif field == "active_disasters" and before != after:
            yield "災難改變", ", ".join(sorted(after ^ before))[:120]
        elif field in ("cabinet", "known_institutions") and before != after:
            label = "內閣人選改變" if field == "cabinet" else "已知制度改變"
            yield label, " → ".join("、".join(sorted(s)) or "無" for s in (before - after, after - before))[:120]


def world_summary(folder, plan, issues):
    """Count each country once per segment/day. Do not fill gaps from earlier dates."""
    canonical = {code: c["tag"] for c in plan for code in [c["tag"], *c.get("aliases", [])]}
    batches = defaultdict(set)
    counts = Counter()
    latest = {}
    current = None
    recovered = 0
    for row in chain(rows(folder / "world.jsonl", issues), rows(folder / "world_recovered.jsonl", issues)):
        day = game_date(row.get("date"))
        actual = text(row.get("tag"))
        requested = canonical.get(text(row.get("requested") or actual))
        if not day or not requested or row.get("event") != "bench_country":
            issues["world.jsonl"] += 1
            continue
        key = row["segment"], day
        # Preserve append order when a later segment resumes an earlier save.
        if key not in batches and (current is None or key > current):
            current = key
            date = text(row["date"])
            player = text(row.get("player"))
            latest = {}
        present = batches[key]
        if not actual:
            issues["world_missing_tag"] += 1
            continue
        if requested not in present:
            counts[requested] += 1
            present.add(requested)
            if row.get("source") == "sdk_recovery":
                recovered += 1
        if key == current:
            latest[requested] = {"tag": actual, **{f: text(row.get(f)) for f in WORLD_FIELDS}}
    if current is None:
        return {}
    countries = {}
    for c in plan:
        tag = c["tag"]
        countries[tag] = {
            "name": c["name"], "samples": counts[tag], "missing_samples": len(batches) - counts[tag],
            "latest": latest.get(tag),
        }
    return {
        "segment": current[0], "date": date, "player": player, "batches": len(batches),
        "samples": sum(counts.values()), "recovered": recovered,
        "missing_latest": [c for c in countries if c not in latest],
        "countries": countries,
    }


def summarize(folder: Path, country: dict, plan: list[dict]) -> dict:
    issues = Counter()
    state = {}
    status_path = folder / "status.json"
    if status_path.is_file():
        try:
            state = json.loads(status_path.read_bytes())
            if not isinstance(state, dict) or not isinstance(state.get("status"), str):
                raise ValueError
        except (ValueError, RecursionError):
            state = {}
            issues["status.json"] += 1

    by_event, windows, dialog_issues = Counter(), Counter(), Counter()
    event_dates = defaultdict(list)
    examples, month_gaps, seen = {}, [], set()
    missing_months = 0
    last_month = None
    for row in rows(folder / "events.jsonl", issues):
        segment = row["segment"]
        payload = row.get("payload") or {}
        name = row.get("event")
        if not isinstance(payload, dict) or not isinstance(name, str) or not name:
            issues["events.jsonl"] += 1
            continue
        if row.get("id") is not None:
            identity = segment, str(row["id"])
            if identity in seen:
                issues["duplicate_id"] += 1
                continue
            seen.add(identity)
        by_event[name] += 1
        date = text(row.get("date") or payload.get("date"))
        day = game_date(date)
        if name == "monthly_pulse":
            if day and last_month and last_month[0] == segment:
                gap = day[0] - last_month[1] - 1
                if gap > 0:
                    missing_months += gap
                    if len(month_gaps) < 5:
                        month_gaps.append({"segment": segment, "from": last_month[2], "to": date, "months": gap})
            last_month = (segment, day[0], date) if day else None
        if name in INDEXED and day:
            event_dates[segment, name].append(day)
        if not day and (name in INDEXED or name == "monthly_pulse"):
            issues["event_date"] += 1
        if name != "dialog_opened":
            continue
        if "choices" in payload and not isinstance(payload["choices"], list):
            issues["invalid_choices"] += 1
            payload = dict(payload, choices=[])
        dialog = dialog_record({}, payload)
        windows[dialog["window"]] += 1
        unidentified = [text(choice["text"], 48) for choice in dialog["choices"] if not choice["key"]]
        problems = []
        if not dialog["available_actions"]:
            problems.append("無可用指令")
        if unidentified:
            problems.append("選項無可指定代號")
        if dialog["target"] == "event" and dialog["options"] == ["default"]:
            problems.append("僅有預設指令")
        if not dialog["title"]:
            problems.append("缺少標題")
        for problem in problems:
            dialog_issues[problem] += 1
            examples.setdefault(problem, {
                "date": date, "segment": segment, "window": dialog["window"],
                "event_key": text(dialog["event_key"]), "detail": text(dialog["title"]),
                "unidentified_choices": unidentified[:3],
            })
    for dates in event_dates.values():
        dates.sort()

    def observed(hook, segment, start, end):
        dates = event_dates.get((segment, hook), ())
        return bisect_right(dates, start) < bisect_right(dates, end)

    facts, paired, unpaired, no_hook = Counter(), Counter(), Counter(), Counter()
    observations = decisions = 0
    last, latest = None, {}
    for row in rows(folder / "observations.jsonl", issues):
        ov, segment = row.get("overview"), row["segment"]
        day = game_date(ov.get("date")) if isinstance(ov, dict) else None
        if not day:
            issues["observations.jsonl"] += 1
            last = None
            continue
        observations += 1
        if isinstance(row.get("decision"), dict) and row["decision"]:
            decisions += 1
        latest = {key: text(ov[key]) for key in ("tag", "date", "gov_type", "owned_locations", "pop",
                                                 "gold", "income", "stability") if key in ov}
        if last and last[0] == segment and day > last[1]:
            for label, detail in changes(last[2], ov):
                facts[label] += 1
                if not HOOKS[label]:
                    no_hook[label] += 1
                elif any(observed(hook, segment, last[1], day) for hook in HOOKS[label]):
                    paired[label] += 1
                    continue
                else:
                    unpaired[label] += 1
                examples.setdefault(label, {"segment": segment, "from": last[2]["date"],
                                            "date": ov["date"], "detail": detail})
        elif last and last[0] == segment and day < last[1]:
            issues["observation_rewind"] += 1
        last = segment, day, ov

    incidents = Counter()
    audit = None
    for record in rows(folder / "audits.jsonl", issues):
        if isinstance(record.get("journal"), dict) and isinstance(record.get("sources"), dict):
            audit = record
    recent = deque(maxlen=3)
    for row in rows(folder / "incidents.jsonl", issues):
        kind = text(row.get("kind")) or "unknown"
        incidents[kind] += 1
        recent.append({"kind": kind, "date": text(row.get("date")), "detail": text(row.get("detail"), 240)})

    return {
        **country, "status": state.get("status", "pending"), "date": state.get("date") or latest.get("date"),
        "current_tag": state.get("tag") or latest.get("tag"), "note": text(state.get("note"), 240),
        **{k: state.get(k) for k in ("start_year", "target_year", "updated_at", "checkpoint")},
        "observations": observations, "latest": latest, "decisions": decisions,
        "events": sum(by_event.values()), "event_counts": by_event,
        "unseen_hooks": sorted((DECISION_EVENTS | {"monthly_pulse"}) - by_event.keys()),
        "missing_months": missing_months, "month_gap_examples": month_gaps,
        "changes": facts, "matching_hook": paired, "without_matching_hook": unpaired, "no_hook": no_hook,
        "windows": windows, "dialog_issues": dialog_issues, "examples": examples,
        "dialog_pairs": summarize_dialogs(folder), "latest_audit": audit,
        "incidents": sum(incidents.values()), "incident_counts": incidents, "recent_incidents": list(recent),
        "world": world_summary(folder, plan, issues),
        "data_issues": issues,
    }


def cell(value):
    return (text(value, 240) or "—").replace("&", "&amp;").replace("<", "&lt;").replace("|", "&#124;")


def world_table(world):
    missing = "、".join(map(cell, world["missing_latest"]))
    sample_status = f"最近一批缺少 {missing}" if missing else "最近一批已取得所有計畫國家的數值"
    lines = [
        "", "### 同一世界的跨國取樣", "",
        f"第 {world['segment']} 段，最近一次取樣在 {cell(world['date'])}。"
        f"焦點國為 {cell(world['player'])}，只有焦點國能收到玩家專屬通知。"
        "其他國家僅觀察數值，未計入獨立戰役進度。", "",
        f"本局累計 {world['batches']} 批，共 {world['samples']} 筆國家樣本。"
        f"{sample_status}。缺次按批次計算，缺項無法單獨證明滅國。"
        + (f"其中 {world['recovered']} 筆由原始日誌補回，未算作 API 收到。" if world["recovered"] else ""), "",
        "| 國家 | 實際代號 | 樣本 | 缺次 | 領地 | 人口 | 國庫 | 收入 | 穩定度 | 陸軍 | 徵召能力 | 厭戰 |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for tag, entry in world["countries"].items():
        latest = entry["latest"] or {}
        fields = [f"{tag} {entry['name']}", latest.get("tag"), entry["samples"], entry["missing_samples"],
                  *(latest.get(field) for field in WORLD_FIELDS)]
        lines.append("| " + " | ".join(map(cell, fields)) + " |")
    return lines


def markdown(report):
    def counts(data):
        return "、".join(f"{cell(k)} × {v}" for k, v in sorted(data.items())) or "無"

    totals = report["totals"]
    lines = ["# EU5 多國長跑紀錄", "",
             f"更新於 {report['generated_at']}。每國目標 {report['years']} 年，"
             f"已完成 {totals['complete']} / {totals['planned']} 局。", "",
             "| 國家 | 組別 | 狀態 | 遊戲日期 | 目標年份 | 總覽 | 模型建議 | 月報 | 缺月 | 視窗通知 | 異常紀錄 |",
             "|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|"]
    for run in report["countries"]:
        events = run["event_counts"]
        fields = [f"{run['tag']} {run['name']}", run.get("group"), STATUS.get(run["status"], run["status"]),
                  run["date"], run["target_year"] or 1337 + report["years"], run["observations"], run["decisions"],
                  events.get("monthly_pulse", 0), run["missing_months"], events.get("dialog_opened", 0),
                  run["incidents"]]
        lines.append("| " + " | ".join(map(cell, fields)) + " |")
    lines += ["", "## 如何判讀", "",
              "- 缺月只計同一段內兩筆相鄰月報之間的空缺。換段或日期倒退時重新起算。",
              "- 比較同段相鄰總覽。只要前次取樣日之後到本次取樣日之間有相關通知，便記為同段有通知。"
              "一個區間內同類變化只計一次，無法證明因果。統治者更換也可能出於退位，參戰也可能來自盟約。",
              "- 視窗重掃會重複計數。自動選擇僅為嘗試，這些日誌沒有逐窗生效證明。",
              "- 未出現的通知可能源於局勢或資料缺口。無法從這些資料估算所有遊戲事件的涵蓋率。"]
    for run in report["countries"]:
        if run["status"] == "pending" and not any(run[key] for key in (
                "events", "observations", "data_issues", "incidents", "note", "world")):
            continue
        lines += ["", f"## {cell(run['tag'])} {cell(run['name'])}", ""]
        if run["note"]:
            lines.append(f"- 進度說明　{cell(run['note'])}")
        if run["latest"]:
            ov = run["latest"]
            lines.append(f"- 最近總覽　{cell(ov.get('date'))}，{cell(ov.get('tag'))}，"
                         f"領地 {cell(ov.get('owned_locations'))}，人口 {cell(ov.get('pop'))}，"
                         f"國庫 {cell(ov.get('gold'))}，穩定度 {cell(ov.get('stability'))}")
        lines += [f"- 收到通知　{counts(run['event_counts'])}",
                  f"- 尚未觀察到的原生通知　{'、'.join(run['unseen_hooks']) or '無'}",
                  f"- 變化區間內有相關通知　{counts(run['matching_hook'])}",
                  f"- 變化區間內未見相關通知，待核對　{counts(run['without_matching_hook'])}",
                  f"- 由總覽觀察到，現有橋接未提供專屬通知　{counts(run['no_hook'])}",
                  f"- 視窗類別　{counts(run['windows'])}",
                  f"- 視窗資訊或操作限制　{counts(run['dialog_issues'])}"]
        lines.extend(dialog_lines(run["dialog_pairs"]))
        if "option_audit" in run:
            lines.extend(option_lines(run["option_audit"]))
        if run["examples"]:
            lines += ["", "### 待核對案例", ""]
        for label, entry in run["examples"].items():
            start = f"{entry['from']} 至 " if "from" in entry else ""
            identifier = entry.get("event_key") or entry.get("window")
            detail = f"{cell(identifier)} {cell(entry['detail'])}" if identifier else cell(entry["detail"])
            if entry.get("unidentified_choices"):
                detail += "，未能指定「" + "」「".join(map(cell, entry["unidentified_choices"])) + "」"
            lines.append(f"- 第 {entry['segment']} 段 {cell(start + entry['date'])}，{label}，{detail}")
        for gap in run["month_gap_examples"]:
            lines.append(f"- 第 {gap['segment']} 段 {cell(gap['from'])} 至 {cell(gap['to'])} 缺 {gap['months']} 筆月報。")
        for row in run["recent_incidents"]:
            lines.append(f"- 異常　{cell(row['date'])} {cell(row['kind'])} {cell(row['detail'])}")
        if run["data_issues"]:
            lines.append(f"- 資料警示　{counts(run['data_issues'])}")
        lines.extend(source_lines(run["latest_audit"]))
        if run["world"]:
            lines.extend(world_table(run["world"]))
    return "\n".join(lines) + "\n"


def write_report(root: Path) -> dict:
    root = Path(root)
    plan = json.loads((root / "plan.json").read_bytes())
    countries = []
    for country in plan["countries"]:
        if not re.fullmatch(r"[A-Za-z0-9_-]+", country["tag"]):
            raise ValueError("Unexpected country tag")
        folder = root / "runs" / country["tag"]
        summary = summarize(folder, country, plan["countries"])
        if plan.get("events_root") and summary["events"]:
            summary["option_audit"] = audit_options(folder, Path(plan["events_root"]))
        countries.append(summary)
    totals = {k: sum(c[k] for c in countries)
              for k in ("events", "observations", "decisions", "missing_months", "incidents")}
    totals.update(planned=len(countries), complete=sum(c["status"] == "complete" for c in countries))
    totals["world_samples"] = sum(c["world"].get("samples", 0) for c in countries)
    report = {"generated_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
              "years": plan["years"], "totals": totals, "countries": countries}
    for name, content in (("report.json", json.dumps(report, ensure_ascii=False, indent=2) + "\n"),
                          ("report.md", markdown(report))):
        with tempfile.NamedTemporaryFile("w", dir=root, delete=False, encoding="utf-8") as tmp:
            tmp.write(content)
        path = Path(tmp.name)
        try:
            path.replace(root / name)
        finally:
            path.unlink(missing_ok=True)
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    print(json.dumps(write_report(parser.parse_args().root)["totals"]))
