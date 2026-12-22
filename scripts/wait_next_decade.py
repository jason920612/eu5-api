"""Lightweight Decade Report Watcher (zero HTTP calls to EU5).

Watches `data/decade_report.json` until `decade_year >= --target-year`, then prints
the report JSON and exits 0 to wake the assistant cleanly on exact 10-year boundaries.

Usage:
    python scripts/wait_next_decade.py --target-year 1360 --timeout-sec 900
"""
from __future__ import annotations

import argparse
import json
import pathlib
import sys
import time

sys.stdout.reconfigure(encoding="utf-8", errors="replace")

DECADE_REPORT_PATH = pathlib.Path(__file__).resolve().parent.parent / "data" / "decade_report.json"


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--target-year", type=int, required=True)
    ap.add_argument("--timeout-sec", type=int, default=900)
    args = ap.parse_args()

    t0 = time.monotonic()
    last_mtime: float = -1.0
    while True:
        if DECADE_REPORT_PATH.exists():
            try:
                st = DECADE_REPORT_PATH.stat()
                if st.st_mtime != last_mtime:
                    last_mtime = st.st_mtime
                    data = json.loads(DECADE_REPORT_PATH.read_text(encoding="utf-8"))
                    if int(data.get("decade_year") or 0) >= args.target_year:
                        print(json.dumps(data, ensure_ascii=False, indent=2), flush=True)
                        return 0
            except Exception:
                pass
        if time.monotonic() - t0 >= args.timeout_sec:
            print(json.dumps({"timeout": True, "target_year": args.target_year}, ensure_ascii=False), flush=True)
            return 2
        time.sleep(2.0)


if __name__ == "__main__":
    raise SystemExit(main())
