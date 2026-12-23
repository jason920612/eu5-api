"""Compare the recorded event commands with static EU5 option names, offline."""
from __future__ import annotations

from functools import lru_cache
import json
from pathlib import Path
import re


_TOKEN = re.compile(r'#[^\n]*|"(?:\\.|[^"\\])*"|[{}=]|[^\s#{}="]+')
_KEY = re.compile(r"[A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)*")
_GATES = {"trigger", "allow", "potential", "visible", "available", "is_shown",
          "is_valid", "is_enabled", "show_if", "show_as_unavailable", "condition"}
_EXAMPLES = 4


def _definitions(text):
    """Read direct event/option fields. Nested effect limits do not gate a choice."""
    depth, line, offset = 0, 1, 0
    previous = before = key = ""
    option = None
    for token in _TOKEN.finditer(text):
        word = token[0]
        if word.startswith("#"):
            continue
        field = before if previous == "=" else ""
        value = word.strip('"')
        if depth == 0 and word == "{":
            line += text.count("\n", offset, token.start())
            offset = token.start()
            key, hidden, names = field, False, set()
        elif depth in (1, 2) and field in ("hidden", "is_hidden") and value != "no":
            if depth == 1:
                hidden = True
            elif option is not None:
                option["gated"] = True
        elif depth == 1 and word == "{" and field == "option":
            option = {}
        elif depth == 2 and option is not None:
            if field in _GATES:
                option["gated"] = True
            elif field == "name":
                option["name"] = value

        if word == "{":
            depth += 1
        elif word == "}" and depth:
            depth -= 1
            if depth == 1 and option is not None:
                name = option.get("name", "")
                if not option.get("gated") and _KEY.fullmatch(name):
                    # Age events use ages_of_eu.adm rather than ages_of_eu.1.adm.
                    names.add(name.rsplit(".", 1)[-1])
                option = None
            if depth == 0 and _KEY.fullmatch(key) and not hidden:
                yield key, line, tuple(sorted(names))
        before, previous = previous, value


@lru_cache(maxsize=2)
def _index(root):
    # Keep only a small name index, never the text of the game scripts.
    index, errors = {}, 0
    for path in root.rglob("*.txt"):
        try:
            content = path.read_text(encoding="utf-8-sig")
        except (OSError, UnicodeError):
            errors += 1
            continue
        source = path.relative_to(root).as_posix()
        for key, line, names in _definitions(content):
            # Ambiguous definitions need manual resolution of the playset order.
            index[key] = None if key in index else (f"{source}:{line}", names)
    return index, errors


def _commands(payload):
    options = payload.get("options")
    if options is None and isinstance(payload.get("choices"), list):
        options = [item.get("key") for item in payload["choices"] if isinstance(item, dict)]
    if isinstance(options, str):
        options = options.split(",")
    if not isinstance(options, list):
        return set()
    return {k.strip().rsplit(".", 1)[-1] for k in options if isinstance(k, str)
            and _KEY.fullmatch(k.strip())} - {"first", "default"}


def _read(path, result):
    seen = set()
    with path.open("rb") as file:
        for line in file:
            if not line.strip():
                continue
            try:
                row = json.loads(line)
            except (ValueError, RecursionError):
                result["invalid_rows"] += 1
                continue
            if not isinstance(row, dict):
                result["invalid_rows"] += 1
                continue
            if row.get("event") not in ("dialog_opened", "auto_event_selected"):
                continue
            segment, payload = row.get("segment"), row.get("payload")
            if type(segment) is not int or segment < 1 or not isinstance(payload, dict):
                result["invalid_rows"] += 1
                continue
            opened = row["event"] == "dialog_opened"
            if payload.get("target", "" if opened else "event") != "event":
                continue
            key = payload.get("event_key")
            date = row.get("date") or payload.get("date")
            if not isinstance(key, str) or not _KEY.fullmatch(key) or len(key) > 128:
                result["unkeyed"] += 1
                continue
            if not isinstance(date, str) or not date.strip():
                result["invalid_rows"] += 1
                continue
            if row.get("id") is not None:
                identity = segment, str(row["id"])
                if identity in seen:
                    continue
                seen.add(identity)
            yield (segment, date.strip(), key), opened, payload


def audit_options(folder: Path, events_root: Path) -> dict:
    """Count window records and distinct (segment, game date, key) attempt gaps."""
    result = dict(event_dialogs=0, audited_dialogs=0, dialogs_missing_options=0, missing_options=0,
                  attempts_without_dialog=0, unresolved_keys=0, invalid_rows=0, unkeyed=0,
                  script_errors=0, log_errors=0, missing_examples=[], attempt_examples=[])
    dialogs, attempts, unresolved = set(), set(), set()
    index = None
    try:
        for identity, opened, payload in _read(Path(folder) / "events.jsonl", result):
            segment, date, key = identity
            if index is None:
                try:
                    root = Path(events_root).resolve()
                    index, result["script_errors"] = _index(root) if root.is_dir() else ({}, 1)
                except (OSError, RuntimeError, ValueError, TypeError):
                    index, result["script_errors"] = {}, 1
            definition = index.get(key)
            if not definition:
                unresolved.add(key)
            if not opened:
                attempts.add(identity)
                continue
            dialogs.add(identity)
            result["event_dialogs"] += 1
            if not definition or not definition[1]:
                continue
            source, expected = definition
            actual = _commands(payload)
            missing = sorted(set(expected) - actual)
            result["audited_dialogs"] += 1
            if missing:
                result["dialogs_missing_options"] += 1
                result["missing_options"] += len(missing)
                if len(result["missing_examples"]) < _EXAMPLES:
                    result["missing_examples"].append(dict(
                        segment=segment, date=date, event_key=key, source=source,
                        expected=list(expected), reported=sorted(actual), missing=missing))
    except (OSError, ValueError, TypeError):
        result["log_errors"] += 1

    gaps = attempts - dialogs
    result["attempts_without_dialog"] = len(gaps)
    result["unresolved_keys"] = len(unresolved)
    for segment, date, key in sorted(gaps)[:_EXAMPLES]:
        source, names = index.get(key) or ("", ())
        result["attempt_examples"].append(dict(segment=segment, date=date, event_key=key,
                                               source=source, expected=list(names)))
    return result


def option_lines(result) -> list[str]:
    """Traditional Chinese, with static discrepancies explicitly marked for review."""
    if not result:
        return []
    lines = [
        f"- 選項比對　有代號的事件視窗 {result['event_dialogs']} 筆，"
        f"其中 {result['audited_dialogs']} 筆可比對，{result['dialogs_missing_options']} 筆"
        f"缺少共 {result['missing_options']} 個可指定的選項代號。"
        "只比較腳本中靜態可辨識且未設條件的選項。預設選擇不代表可指定各選項。",
        f"- 有自動選擇嘗試但同段同日未見同代號視窗 {result['attempts_without_dialog']} 組。"
        "日期邊界、重掃和記錄缺口均可能影響比對，仍需核對遊戲實際狀態。",
    ]
    for field, note in (("missing_examples", "視窗未報"), ("attempt_examples", "僅見嘗試，腳本列出")):
        for row in result[field]:
            date = " ".join(row["date"].split())[:48].replace("<", "&lt;").replace("|", "&#124;")
            names = "、".join(row.get("missing", row["expected"])) or "無可核對代號"
            lines.append(f"  - 第 {row['segment']} 段 {date}，{row['event_key']}，{note} {names}。")
    if any(result[name] for name in ("script_errors", "log_errors", "invalid_rows", "unkeyed", "unresolved_keys")):
        lines.append(f"- 選項稽核限制　缺事件代號 {result['unkeyed']} 筆，未能對應腳本 {result['unresolved_keys']} 種，"
                     f"不完整紀錄 {result['invalid_rows']} 筆，讀取腳本或日誌失敗 "
                     f"{result['script_errors'] + result['log_errors']} 次。")
    return lines
