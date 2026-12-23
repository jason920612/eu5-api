"""Independent evidence from EU5's logs. Never turn a world event into a player event."""
from __future__ import annotations

from collections import Counter
import json
import re

if __package__:
    from .audit_eu5_events import DECODER, MARKER
else:
    from audit_eu5_events import DECODER, MARKER


NATIVE = re.compile(r"\]: (SITUATION|DISASTER|COLONISATION|WAR|CIVIL WAR|REVOLT): (.*)")
SKIP = {"handshake", "gui_boot"}


def read_source(path, start, sdk=False):
    """Commit only complete lines. Byte offsets also identify repeated native messages."""
    if not path.is_file():
        return start, []
    records = []
    with path.open("rb") as stream:
        if path.stat().st_size < start:
            raise ValueError(f"{path.name} rotated during a live session")
        stream.seek(start)
        for line in stream:
            if not line.endswith(b"\n"):
                break
            offset, start = start, start + len(line)
            if sdk and b"@@EU5API_EVT:" not in line:
                continue
            raw = line.decode("utf-8", errors="replace").rstrip("\r\n")
            if sdk:
                data = raw.partition("@@EU5_TITLE:")[0]
                for marker in MARKER.finditer(data):
                    try:
                        obj = DECODER.raw_decode(data, marker.end())[0]
                        if not isinstance(obj, dict) or not isinstance(obj.get("event"), str):
                            raise ValueError
                    except (ValueError, RecursionError):
                        records.append(dict(offset=offset, event="invalid_sdk", raw=raw[:300]))
                        continue
                    if obj["event"] not in SKIP:
                        records.append(dict(offset=offset, event=obj["event"], date=obj.get("date"),
                                            requested=obj.get("requested"), window=obj.get("window")))
            elif match := NATIVE.search(raw):
                records.append(dict(offset=offset, event=match[1].lower().replace(" ", "_"), raw=raw))
    return start, records


def pending_files(path, previous, start):
    """Drain older files before reading the replacement, even if it is larger."""
    if not path.is_file():
        return []
    current = path.stat().st_ino
    if previous is None or previous == current:
        return [(path, start, current)]
    older = sorted(((int(file.stem.rsplit(".", 1)[1]), file)
                    for file in path.parent.glob(path.stem + ".*.log")
                    if file.stem.rsplit(".", 1)[1].isdigit()), reverse=True)
    pending = []
    for index, file in older:
        ident = file.stat().st_ino
        if pending or ident == previous:
            pending.append((file, 0 if pending else start, ident))
    if not pending:
        # The oldest retained log is already newer than the previous file.
        raise ValueError(f"{path.name} previous file is no longer available")
    return pending + [(path, 0, current)]


def harvest(campaign):
    """Sessions follow game processes. Same-process resume must keep its byte cursors."""
    state = campaign.state
    for filename, channel in (("game.log", "native"), ("eu5_api_sdk.log", "sdk")):
        key = channel + "_offset"
        inode = channel + "_inode"
        path = campaign.root / "profile" / "logs" / filename
        try:
            files = pending_files(path, state.get(inode), state.get(key, 0))
        except ValueError as exc:
            campaign.issue("source_rotated", exc)
            files = [(path, 0, path.stat().st_ino)]
        for file, start, file_id in files:
            if file.stat().st_size < start:
                campaign.issue("source_truncated", f"{filename} became shorter at {start}")
                start = 0
            offset, records = read_source(file, start, channel == "sdk")
            for record in records:
                campaign.row(channel, session=state["session"], file_id=file_id, **record)
            state[key], state[inode] = offset, file_id


def identity(source, name, obj):
    if source == "game.log":
        return source, name, obj.get("raw")
    return source, name, obj.get("date"), obj.get("requested"), obj.get("window")


def audit_sources(campaign, through_id=None):
    """Compare raw signals against persisted events only within this game launch."""
    state = campaign.state
    expected, actual = Counter(), Counter()
    invalid = 0
    examples = []
    for channel, source in (("native", "game.log"), ("sdk", "bridge")):
        path = campaign.folder / (channel + ".jsonl")
        if not path.exists():
            continue
        with path.open(encoding="utf-8") as stream:
            for line in stream:
                try:
                    item = json.loads(line)
                    if item["session"] != state["session"]:
                        continue
                    if item["event"] == "invalid_sdk":
                        invalid += 1
                        continue
                    expected[identity(source, item["event"], item)] += 1
                except (ValueError, TypeError, KeyError):
                    invalid += 1
    last = through_id if through_id is not None else campaign.db.execute(
        "SELECT coalesce(max(id),0) FROM live_events").fetchone()[0]
    records = campaign.db.execute(
        "SELECT source,event_type,payload_json FROM live_events WHERE id>? AND id<=? "
        "AND source IN ('bridge','game.log')", (state["session_start"], last))
    for source, name, raw in records:
        if name not in SKIP:
            try:
                actual[identity(source, name, json.loads(raw))] += 1
            except (ValueError, TypeError, AttributeError):
                invalid += 1
    counts = {}
    for label, counter in (("seen", expected), ("matched", expected & actual),
                           ("unmatched", expected - actual), ("extra", actual - expected)):
        by_type = Counter()
        for key, count in counter.items():
            by_type[f"{key[0]}/{key[1]}"] += count
            if label == "unmatched" and len(examples) < 8:
                examples.append(list(key))
        counts[label] = by_type
    return dict(**counts, examples=examples, invalid=invalid, through_id=last, session=state["session"])


def source_lines(audit):
    if not audit:
        return []
    raw = audit["sources"]
    check = audit["journal"]
    lines = ["", "### 資料傳遞核對", "",
             f"第 {audit['segment']} 段，核對至 {audit['date']}。世界訊息按本次遊戲啟動累計，"
             "含其他國家。SDK 依事件類別、日期及視窗或取樣國比對筆數，世界日誌按原文比對。"
             "未配對可能源於尚未寫入或目前版本未支援。", "",
             "| 來源與事件 | 日誌筆數 | 資料庫配對 | 未配對 | 資料庫多出 |",
             "|---|---:|---:|---:|---:|"]
    for key in sorted(set(raw["seen"]) | set(raw["extra"])):
        counts = [str(raw[k].get(key, 0)) for k in ("seen", "matched", "unmatched", "extra")]
        lines.append("| " + " | ".join([key, *counts]) + " |")
    lines += ["", f"本段 API 事件到採集檔案逐筆比對，符合 {check['matched']} / {check['expected']}，"
              f"缺失 {check['missing']}，內容不符 {check['mismatched']}，重複 {check['duplicates']}，"
              f"額外 {check['unexpected']}。來源解析錯誤 {raw['invalid']}。"]
    return lines
