"""Compare EU5 push events with bridge and reactor records without contacting the game."""
from __future__ import annotations

import argparse
import codecs
import gzip
import io
import json
import re
import sqlite3
import zlib
from collections import Counter, defaultdict
from contextlib import closing
from pathlib import Path


MARKER = re.compile(r"@@EU5API_EVT:\s*")
DECODER = json.JSONDecoder(strict=False)


def encoding(sample: bytes) -> str:
    if sample.startswith((codecs.BOM_UTF32_LE, codecs.BOM_UTF32_BE)):
        return "utf-32"
    if sample.startswith((codecs.BOM_UTF16_LE, codecs.BOM_UTF16_BE)):
        return "utf-16"
    if sample and sample[1::2].count(0) > len(sample) // 4:
        return "utf-16-le"
    if sample and sample[::2].count(0) > len(sample) // 4:
        return "utf-16-be"
    try:
        codecs.getincrementaldecoder("utf-8")(errors="strict").decode(sample)
        return "utf-8-sig"
    except UnicodeDecodeError:
        # Traditional / simplified Chinese game-date markers help distinguish legacy logs.
        def score(codec: str) -> int:
            text = sample.decode(codec, errors="replace")
            return sum(text.count(c) for c in "年月日") - text.count("\ufffd")
        return max(("gb18030", "cp950", "cp1252"), key=score)


def count_record(counts: Counter, obj: object, event_type: str | None = None) -> None:
    if not isinstance(obj, dict):
        raise ValueError
    name = event_type or obj.get("event")
    if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z][A-Za-z0-9_]{0,79}", name):
        raise ValueError
    date = str(obj.get("date") or "").strip()
    counts[name, date] += 1


def read_logs(folder: Path, source: str, stats: Counter) -> Counter:
    # Accept both .log.1 and _1.log rotation conventions, including gzip archives.
    patterns = {
        "sdk": r"eu5_api_sdk(?:[._-][\w.-]+)?\.log(?:\.[\w.-]+)?",
        "reactor": r"ono_event_log(?:[._-][\w.-]+)?\.jsonl(?:\.[\w.-]+)?",
        "pending": r"pending_dialog\.json",
    }
    counts = Counter()
    try:
        files = [p for p in folder.iterdir() if re.fullmatch(patterns[source], p.name, re.I)
                 and not p.is_symlink() and p.is_file()]
    except OSError:
        stats["read_errors"] += 1
        return counts
    stats["files"] = len(files)
    for path in files:
        opener = gzip.open if path.suffix.lower() == ".gz" else open
        try:
            with opener(path, "rb") as raw:
                codec = encoding(raw.peek(8192)[:8192])
                with io.TextIOWrapper(raw, encoding=codec, errors="replace") as stream:
                    if source == "pending":
                        pending = json.load(stream)
                        records = pending.get("dialogs") if isinstance(pending, dict) else None
                        for record in records or [pending]:
                            count_record(counts, record)
                        continue
                    for line in stream:
                        if not line.strip():
                            continue
                        if source == "sdk":
                            # Raw localized titles may contain quotes or another marker.
                            # Only the preceding JSON contributes to the audit.
                            line = line.partition("@@EU5_TITLE:")[0]
                        starts = (m.end() for m in MARKER.finditer(line)) if source == "sdk" else (0,)
                        for pos in starts:
                            try:
                                # The game appends ][DATE][...] after each JSON object.
                                obj = DECODER.raw_decode(line, pos)[0] if source == "sdk" else json.loads(line)
                                count_record(counts, obj)
                            except (ValueError, RecursionError):
                                stats["invalid_records"] += 1
        except (OSError, EOFError, zlib.error):
            stats["read_errors"] += 1
        except (ValueError, RecursionError):
            stats["invalid_records"] += 1
    return counts


def read_bridge(path: Path, stats: Counter) -> Counter:
    counts = Counter()
    try:
        path = path.resolve()
        uri = path.as_uri() + "?mode=ro"
        # Keep offline copies free of SQLite sidecars. Include committed WAL
        # changes when an active server already has the shared index open.
        if not Path(str(path) + "-wal").exists():
            uri += "&immutable=1"
        elif not Path(str(path) + "-shm").exists():
            # SQLite may otherwise create a shared index beside a copied WAL.
            stats["missing_wal_index"] += 1
            stats["read_errors"] += 1
            return counts
        with closing(sqlite3.connect(uri, uri=True)) as db:
            db.execute("PRAGMA query_only=ON")
            rows = db.execute("SELECT event_type, payload_json FROM live_events WHERE source='bridge'")
            for name, payload in rows:
                try:
                    count_record(counts, json.loads(payload), name)
                except (TypeError, ValueError, RecursionError):
                    stats["invalid_records"] += 1
    except (OSError, sqlite3.Error):
        stats["read_errors"] += 1
    return counts


def audit(logs: Path, db: Path, agent_data: Path) -> dict:
    stats = {source: Counter() for source in ("sdk", "api", "reactor", "pending")}
    sdk = read_logs(logs, "sdk", stats["sdk"])
    api = read_bridge(db, stats["api"])
    logged = read_logs(agent_data, "reactor", stats["reactor"])
    pending = read_logs(agent_data, "pending", stats["pending"])
    # A pending dialog can also have been logged before the reactor stopped.
    observed = logged | pending
    events = defaultdict(Counter)
    totals = Counter(sdk=0, api=0, reactor_log=0, pending=0, reactor_observed=0,
                     sdk_in_api=0, all_three=0, sdk_without_api=0,
                     sdk_without_reactor=0, api_without_reactor=0)
    for key in sdk.keys() | api.keys() | observed.keys():
        s, a, r = sdk[key], api[key], observed[key]
        row = dict(sdk=s, api=a, reactor_log=logged[key], pending=pending[key],
                   reactor_observed=r, sdk_in_api=min(s, a), all_three=min(s, a, r),
                   sdk_without_api=max(0, s - a), sdk_without_reactor=max(0, s - r),
                   api_without_reactor=max(0, a - r))
        totals.update(row)
        events[key[0]].update(row)
    return {
        "sources": stats,
        "totals": totals,
        "by_event": dict(sorted(events.items())),
        "notes": [
            "Counts match by event and in-game date, including repeated occurrences. Sessions can overlap.",
            "Rotation, retained copies, offline periods and inactive subscriptions can change counts.",
            "A missing record does not prove delivery failed. Some events are not persisted by the reactor.",
            "A pending dialog counts only if absent from the log on that date. Detection alone is not a choice.",
        ],
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--logs", type=Path, required=True, help="EU5 logs directory")
    parser.add_argument("--db", type=Path, required=True, help="Path to eu5_state.db")
    parser.add_argument("--agent-data", type=Path, required=True, help="Reactor data directory")
    args = parser.parse_args()
    report = audit(args.logs, args.db, args.agent_data)
    print(json.dumps(report, indent=2))
    if any(stat["read_errors"] for stat in report["sources"].values()):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
