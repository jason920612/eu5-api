"""Compare equal, contiguous spans of monthly pulses from a single campaign."""
from __future__ import annotations
import argparse
from collections import Counter
from datetime import datetime
import json
from pathlib import Path
import statistics

if __package__:
    from .eu5_campaign_report import game_date, rows
else:
    from eu5_campaign_report import game_date, rows


def span(folder, segment, start, months):
    issues = Counter()
    first = game_date(start)
    if first is None or first[1] != 1 or months <= 0:
        raise ValueError("Expected the first of a month and a positive interval")
    pulses = []
    for row in rows(folder / "events.jsonl", issues):
        if row["segment"] != segment or row.get("event") != "monthly_pulse":
            continue
        key = game_date(row["date"])
        if not key or not first[0] <= key[0] <= first[0]+months:
            continue
        if key != (first[0]+len(pulses), 1):
            raise ValueError(f"Repeated, missing, or out-of-order pulse at {row['date']}")
        pulses.append((row["date"], datetime.fromisoformat(row["ts"])))
    if len(pulses) != months + 1:
        raise ValueError(f"Need {months+1} consecutive pulses, found {len(pulses)}")
    seconds = [(b[1] - a[1]).total_seconds() for a, b in zip(pulses, pulses[1:])]
    if min(seconds) <= 0:
        raise ValueError("Non-monotonic arrival times")
    elapsed = sum(seconds)
    stalls = sum(row.get("kind") == "quiet_stream" and row["segment"] == segment and
                 pulses[0][1] <= datetime.fromisoformat(row["ts"]) < pulses[-1][1]
                 for row in rows(folder / "incidents.jsonl", issues))
    return dict(segment=segment, start=pulses[0][0], end=pulses[-1][0], months=months,
                elapsed_seconds=round(elapsed, 3), median_month_seconds=round(statistics.median(seconds), 3),
                average_year_seconds=round(elapsed * 12 / months, 3),
                observed_quiet_streams=stalls, parse_errors=issues)


def compare(before, after):
    if before["months"] != after["months"]:
        raise ValueError("Sample lengths must agree")
    def ratio(field):
        return round(before[field] / after[field], 3)
    return dict(before=before, after=after, throughput_ratio=ratio("elapsed_seconds"),
                median_month_ratio=ratio("median_month_seconds"))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path)
    p.add_argument("--before", nargs=2, required=True, metavar=("SEGMENT", "START"))
    p.add_argument("--after", nargs=2, required=True, metavar=("SEGMENT", "START"))
    p.add_argument("--months", type=int, default=36)
    opts = p.parse_args()
    print(json.dumps(compare(*(span(opts.folder, int(segment), start, opts.months)
                               for segment, start in (opts.before, opts.after))), ensure_ascii=False, indent=2))
