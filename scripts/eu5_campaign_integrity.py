"""Read-only reconciliation of one campaign segment against the bridge journal."""
from __future__ import annotations

import json
from pathlib import Path
import sqlite3


def _rows(folder, segment, start, end):
    for filename in ("events.jsonl", "world.jsonl"):
        path = folder / filename
        if not path.is_file():
            continue
        with path.open("rb") as stream:
            for line in stream:
                try:
                    row = json.loads(line)
                except (ValueError, RecursionError):
                    # A writer may still be appending the last UTF-8 record.
                    # Never assign an undecodable line to an arbitrary segment.
                    continue
                if not isinstance(row, dict) or type(row.get("segment")) is not int or row["segment"] != segment:
                    continue
                eid = row.get("id")
                if type(eid) is int and start < eid <= end:
                    yield eid, filename, row


def audit_segment(folder: Path, db: sqlite3.Connection, segment: int,
                  start_exclusive: int, end_inclusive: int) -> dict:
    """Compare IDs, streams, event types and game dates in (start, end].

    Each expected ID is matched, missing, or mismatched. A conflicting copy
    makes its ID mismatched even when another copy is correct. Duplicates count
    extra rows, including repeats of unexpected IDs. No transaction is closed.
    """
    expected = {}
    invalid = set()
    for eid, event, raw in db.execute(
        "SELECT id, event_type, payload_json FROM live_events "
        "WHERE source='bridge' AND id>? AND id<=?", (start_exclusive, end_inclusive)
    ):
        try:
            payload = json.loads(raw)
        except (ValueError, TypeError, RecursionError):
            payload = None
        if not isinstance(payload, dict):
            invalid.add(eid)
            payload = {}
        expected[eid] = (event, payload.get("date"))

    seen, mismatched = set(), set()
    duplicates = 0
    duplicate_ids = set()
    for eid, filename, row in _rows(Path(folder), segment, start_exclusive, end_inclusive):
        if eid in seen:
            duplicates += 1
            duplicate_ids.add(eid)
        seen.add(eid)
        if eid not in expected:
            continue
        event, date = expected[eid]
        world = filename == "world.jsonl"
        payload = row.get("payload", {})
        if (eid in invalid or world != (event == "bench_country")
                or not isinstance(payload, dict)
                or row.get("event", "bench_country" if world else payload.get("event")) != event
                or row.get("date", payload.get("date")) != date
                or payload.get("event", event) != event or payload.get("date", date) != date):
            mismatched.add(eid)

    missing = expected.keys() - seen
    unexpected = seen - expected.keys()
    return {
        "expected": len(expected),
        "matched": len(expected) - len(missing) - len(mismatched),
        "missing": len(missing),
        "unexpected": len(unexpected),
        "mismatched": len(mismatched),
        "duplicates": duplicates,
        "invalid_payloads": len(invalid),
        "examples": {name: sorted(ids)[:5] for name, ids in (
            ("missing", missing), ("unexpected", unexpected), ("mismatched", mismatched),
            ("duplicates", duplicate_ids), ("invalid_payloads", invalid),
        )},
    }
