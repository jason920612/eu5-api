"""Correlate event notifications with attempted automatic selections, offline."""
from collections import Counter, defaultdict
from datetime import datetime
import json
from pathlib import Path
import re


SECOND = 1_000_000_000
MAX_SKEW = 2 * SECOND
EXAMPLES = 3


def _utc_ns(value):
    # Preserve the bridge's nine fractional digits even at the 2 s boundary.
    match = re.fullmatch(r"(.+[T ]\d\d:\d\d:\d\d)(?:\.(\d{1,9}))?(Z|[+-]\d\d:\d\d)", str(value))
    if not match:
        return None
    try:
        stamp = datetime.fromisoformat(match[1] + match[3].replace("Z", "+00:00"))
        return int(stamp.timestamp()) * SECOND + int((match[2] or "").ljust(9, "0"))
    except (ValueError, OSError, OverflowError):
        return None


def _text(value, limit=128):
    return " ".join(str(value or "").replace("\x15", "").split())[:limit]


def _check_overwrites(by_day, stats):
    # A pause can put the two bursts more than 2 s apart. Check the full
    # game day, including notifications which arrived after the attempts.
    def samples(entries):
        return [{"event_key": key, "title": title[:96], "count": len(ids), "ids": ids[:EXAMPLES]}
                for (key, title), ids in entries[:EXAMPLES]]

    for (segment, date, window), (dialogs, attempts) in by_day.items():
        repeated = [(sig, ids) for sig, ids in dialogs.items() if len(ids) >= 2]
        if not repeated:
            continue
        # A different title for the same key is a separate diagnostic.
        opened_keys = {key for key, title in dialogs}
        missing = [(sig, ids) for sig, ids in attempts.items()
                   if len(ids) >= 2 and sig[0] not in opened_keys]
        if not missing:
            continue
        stats["suspected_overwrites"] += 1
        if len(stats["overwrite_examples"]) < EXAMPLES:
            stats["overwrite_examples"].append({
                "segment": segment, "date": date, "window": window,
                "dialogs": samples(repeated), "attempts": samples(missing),
            })


def summarize_dialogs(folder):
    """Match in timestamp order within each segment, allowing either record to arrive first."""
    stats = {
        "event_dialogs": 0, "auto_attempts": 0, "paired": 0,
        "unmatched_dialogs": 0, "unmatched_attempts": 0,
        "missing_timestamp": {"dialogs": 0, "attempts": 0},
        "unmatched_dialog_examples": [], "unmatched_attempt_examples": [],
        "title_conflicts": 0, "title_examples": [], "delayed_key_pairs": 0,
        "suspected_overwrites": 0, "overwrite_examples": [],
        "estimated_repeats_by_window": Counter(), "invalid_rows": 0,
    }
    path = Path(folder) / "events.jsonl"
    if not path.is_file():
        return stats
    groups = defaultdict(lambda: ([], []))
    by_day = defaultdict(lambda: (defaultdict(list), defaultdict(list)))
    seen_ids, signatures = set(), set()
    with path.open("rb") as stream:
        for raw in stream:
            if not raw.strip():
                continue
            try:
                row = json.loads(raw)
            except (ValueError, RecursionError):
                stats["invalid_rows"] += 1
                continue
            if not isinstance(row, dict):
                stats["invalid_rows"] += 1
                continue
            if row.get("event") not in ("dialog_opened", "auto_event_selected"):
                continue
            segment, payload = row.get("segment"), row.get("payload", {})
            if type(segment) is not int or segment < 1 or not isinstance(payload, dict):
                stats["invalid_rows"] += 1
                continue
            if row.get("id") is not None:
                identity = segment, str(row["id"])
                if identity in seen_ids:
                    continue
                seen_ids.add(identity)
            date = _text(row.get("date") or payload.get("date"))
            window = _text(payload.get("window"))
            title, event_key = _text(payload.get("title"), 512), _text(payload.get("event_key"))
            opened = row["event"] == "dialog_opened"
            if opened and date and window and (title or event_key):
                signature = (segment, date, window, title, event_key)
                if signature in signatures:
                    stats["estimated_repeats_by_window"][window] += 1
                signatures.add(signature)
            if window in ("message", "battle", "expedition_message_popup") or payload.get("target") == "message":
                continue
            if opened and payload.get("target") != "event":
                continue
            if date and window and event_key:
                side = by_day[segment, date, window][0 if opened else 1]
                side[event_key, title].append(row.get("id"))
            stats["event_dialogs" if opened else "auto_attempts"] += 1
            stamp = _utc_ns(row.get("ts"))
            if stamp is None:
                stats["missing_timestamp"]["dialogs" if opened else "attempts"] += 1
                continue
            example = {"segment": segment, "date": date, "ts": row["ts"], "id": row.get("id")}
            example.update(window=window, title=title[:96], event_key=event_key)
            groups[segment][0 if opened else 1].append((stamp, example))

    _check_overwrites(by_day, stats)

    def unmatched(kind, sample):
        stats[f"unmatched_{kind}s"] += 1
        examples = stats[f"unmatched_{kind}_examples"]
        if len(examples) < EXAMPLES:
            examples.append(sample)

    def compatible_groups(dialogs, attempts):
        # The older bridge only recorded a date for automatic actions.
        if not any(row["window"] or row["event_key"] for _, row in attempts):
            return [(dialogs, attempts)]
        keyed = defaultdict(lambda: ([], []))
        for side, entries in enumerate((dialogs, attempts)):
            for stamp, row in entries:
                keyed[row["window"], row["event_key"]][side].append((stamp, row))
        return keyed.values()

    for dialogs, attempts in (pair for group in groups.values() for pair in compatible_groups(*group)):
        # Pair the earliest compatible entries. If the gap exceeds the window,
        # the earlier entry cannot pair with any later entry on the other side.
        dialogs.sort(key=lambda item: item[0])
        attempts.sort(key=lambda item: item[0])
        i = j = 0
        while i < len(dialogs) or j < len(attempts):
            if i < len(dialogs) and j < len(attempts):
                t, d = dialogs[i]
                u, a = attempts[j]
                if (a["event_key"] and a["date"] and a["date"] == d["date"] and
                        MAX_SKEW < abs(t - u) <= 15 * SECOND):
                    # A sample can pause the game between opening and selection.
                    # Only explain isolated late matches; never override the 2s counts.
                    if (len(dialogs) == len(attempts) == 1):
                        stats["delayed_key_pairs"] += 1
            if j == len(attempts) or (i < len(dialogs) and dialogs[i][0] < attempts[j][0] - MAX_SKEW):
                unmatched("dialog", dialogs[i][1])
                i += 1
            elif i == len(dialogs) or attempts[j][0] < dialogs[i][0] - MAX_SKEW:
                unmatched("attempt", attempts[j][1])
                j += 1
            else:
                d, a = dialogs[i][1], attempts[j][1]
                if a["event_key"] and a["title"] and d["title"] and a["title"] != d["title"]:
                    stats["title_conflicts"] += 1
                    if len(stats["title_examples"]) < EXAMPLES:
                        stats["title_examples"].append({"segment": a["segment"], "date": d["date"],
                                                        "key": a["event_key"], "dialog": d["title"],
                                                        "attempt": a["title"]})
                stats["paired"] += 1
                i += 1
                j += 1
    return stats


def dialog_lines(stats):
    """Render Traditional Chinese Markdown without inferring action outcomes."""
    if not stats:
        return []
    missing = stats["missing_timestamp"]
    lines = [
        f"- 事件視窗通知 {stats['event_dialogs']} 筆，自動選擇嘗試 {stats['auto_attempts']} 筆。"
        f"同段按 UTC 前後 2 秒配對，共 {stats['paired']} 對。新版另核對視窗和事件代號。時間相近無法確認選擇已生效。",
        f"- 有時間戳但未配對的視窗 {stats['unmatched_dialogs']} 筆、嘗試 {stats['unmatched_attempts']} 筆。"
        f"另有 {missing['dialogs']} 筆視窗和 {missing['attempts']} 筆嘗試缺少有效時間戳。",
    ]
    for kind, label in (("dialog", "未配對視窗"), ("attempt", "未配對嘗試")):
        for sample in stats[f"unmatched_{kind}_examples"]:
            detail = " ".join(sample.get(k, "") for k in ("date", "window", "event_key", "title")).strip()
            detail = detail.replace("<", "&lt;").replace("|", "&#124;")
            lines.append(f"  - {label}，第 {sample['segment']} 段，{sample['ts']}　{detail}".rstrip())
    repeats = stats["estimated_repeats_by_window"]
    if stats["delayed_key_pairs"]:
        lines.append(f"- 上述未配對記錄中，另有 {stats['delayed_key_pairs']} 組同日同代號、"
                     "時間相隔超過 2 秒但在 15 秒內。這類延遲需單獨核對。")
    if stats["title_conflicts"]:
        lines.append(f"- {stats['title_conflicts']} 組同代號的視窗與選擇紀錄標題不同。")
        for sample in stats["title_examples"]:
            detail = f"{sample['date']} {sample['key']}，視窗「{sample['dialog']}」，選擇「{sample['attempt']}」"
            lines.append("  - " + detail.replace("<", "&lt;").replace("|", "&#124;"))
    if repeats:
        counts = "、".join(f"{window} × {n}" for window, n in sorted(repeats.items()))
        lines.append(f"- 疑似重報　{counts}。同段同遊戲日、同視窗、標題與事件代號相同時，"
                     "僅計首筆以外的通知。同名事件也可能多次發生，無法據此推算獨立視窗數。")
    if stats.get("suspected_overwrites"):
        lines.append(f"- 疑似覆寫 {stats['suspected_overwrites']} 組。同段同遊戲日、同視窗中，"
                     "一個事件重複通知，另一事件重複嘗試卻查無該代號的通知。"
                     "此統計不受 2 秒配對限制，仍需核對實際視窗。")
        for sample in stats["overwrite_examples"]:
            detail = f"第 {sample['segment']} 段，{sample['date']} {sample['window']}"
            for field, label in (("dialogs", "通知"), ("attempts", "無通知的嘗試")):
                detail += f"，{label} " + "、".join(
                    f"{item['event_key']} × {item['count']}" for item in sample[field])
            lines.append("  - " + detail.replace("<", "&lt;").replace("|", "&#124;"))
    if stats["invalid_rows"]:
        lines.append(f"- 另略過 {stats['invalid_rows']} 筆資料不完整的紀錄。")
    return lines
