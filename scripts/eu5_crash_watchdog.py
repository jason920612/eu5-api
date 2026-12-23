#!/usr/bin/env python3
"""EU5 Crash Watchdog: auto-detect crashes, archive forensics, clean CrashReporter,
relaunch EU5 via Steam, zero-click Continue latest autosave, and supervise eu5_event_reactor.py.
"""

from __future__ import annotations

import argparse
import collections
import datetime as dt
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

if __package__:
    from .eu5_event_reactor import (
        BASE, DATA_DIR, EU5_USER_DIR, EXIT_HALTED, ReactorHalt,
        add_brain_options, is_game_over_overview, load_directive,
    )
else:
    from eu5_event_reactor import (
        BASE, DATA_DIR, EU5_USER_DIR, EXIT_HALTED, ReactorHalt,
        add_brain_options, is_game_over_overview, load_directive,
    )

REPO_ROOT = Path(__file__).resolve().parent.parent
INCIDENTS_LOG = DATA_DIR / "crash_incidents.jsonl"
REACTOR_LOG = DATA_DIR / "reactor_live.log"
BRAIN_LOG = Path(os.environ.get("EU5_LOCAL_DECISION_LOG") or DATA_DIR / "ono_brain_decisions.jsonl")
SERVER_EXE = REPO_ROOT / "target" / "release" / "eu5-api.exe"
REACTOR_SCRIPT = REPO_ROOT / "scripts" / "eu5_event_reactor.py"
EU5_LOGS_DIR = EU5_USER_DIR / "logs"
EU5_CRASHES_DIR = EU5_USER_DIR / "crashes"
EU5_SAVES_DIR = EU5_USER_DIR / "save games"


def automation_paused(proc_holder: dict[str, subprocess.Popen[Any] | None] | None = None) -> bool:
    directive = load_directive()
    if directive.get("stop"):
        raise ReactorHalt("DIRECTIVE_STOP")
    proc = (proc_holder or {}).get("reactor")
    if proc is not None and proc.poll() == EXIT_HALTED:
        raise ReactorHalt("Reactor requested a safety stop. See reactor_live.log.")
    return bool(directive.get("pause"))


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat()


def log(msg: str) -> None:
    print(f"[WATCHDOG {dt.datetime.now().strftime('%H:%M:%S')}] {msg}", flush=True)


def http_json(
    api_base: str,
    method: str,
    path: str,
    body: dict[str, Any] | None = None,
    timeout: float = 12.0,
) -> tuple[int, dict[str, Any]]:
    if method == "POST" and automation_paused():
        return 0, {"error": "Paused by directive"}
    url = f"{api_base.rstrip('/')}{path}"
    data = json.dumps(body).encode("utf-8") if body is not None else None
    headers = {"Content-Type": "application/json"} if body is not None else {}
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            try:
                return resp.status, json.loads(raw)
            except Exception:
                return resp.status, {"raw": raw[:400]}
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", errors="replace")
        try:
            return e.code, json.loads(raw)
        except Exception:
            return e.code, {"error": raw[:400]}
    except Exception as e:
        return 0, {"error": str(e)}


def kill_crash_reporter() -> bool:
    if os.name != "nt":
        return False
    try:
        res = subprocess.run(
            ["taskkill", "/F", "/IM", "CrashReporter.exe"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        return res.returncode == 0
    except Exception:
        return False


def tail_lines(path: Path, n: int) -> list[str]:
    if not path.exists():
        return []
    try:
        with path.open("r", encoding="utf-8", errors="replace") as f:
            return [ln.rstrip("\r\n") for ln in collections.deque(f, maxlen=n)]
    except Exception:
        return []


def collect_forensics() -> dict[str, Any]:
    crash_info: dict[str, Any] = {}
    if EU5_CRASHES_DIR.exists():
        dirs = sorted(
            (p for p in EU5_CRASHES_DIR.iterdir() if p.is_dir()),
            key=lambda p: p.stat().st_mtime,
            reverse=True,
        )
        if dirs:
            latest = dirs[0]
            ex = latest / "exception.txt"
            ex_lines: list[str] = []
            if ex.exists():
                try:
                    with ex.open("r", encoding="utf-8", errors="replace") as f:
                        ex_lines = [next(f, "").rstrip("\r\n") for _ in range(25)]
                        ex_lines = [ln for ln in ex_lines if ln]
                except Exception:
                    pass
            crash_info = {
                "folder": latest.name,
                "mtime": dt.datetime.fromtimestamp(latest.stat().st_mtime, dt.timezone.utc).isoformat(),
                "exception_head": ex_lines,
            }

    latest_save: dict[str, Any] = {}
    if EU5_SAVES_DIR.exists():
        saves = sorted(
            EU5_SAVES_DIR.glob("*.eu5"),
            key=lambda p: p.stat().st_mtime,
            reverse=True,
        )
        if saves:
            s = saves[0]
            latest_save = {
                "filename": s.name,
                "size_bytes": s.stat().st_size,
                "mtime": dt.datetime.fromtimestamp(s.stat().st_mtime, dt.timezone.utc).isoformat(),
            }

    last_decision: Any = None
    dec_tail = tail_lines(BRAIN_LOG, 1)
    if dec_tail:
        try:
            last_decision = json.loads(dec_tail[0])
        except Exception:
            last_decision = dec_tail[0][:300]

    return {
        "ts": utc_now(),
        "crash": crash_info,
        "error_log_tail": tail_lines(EU5_LOGS_DIR / "error.log", 15),
        "last_decision": last_decision,
        "latest_save": latest_save,
    }


def append_incident(record: dict[str, Any]) -> None:
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    with INCIDENTS_LOG.open("a", encoding="utf-8") as f:
        f.write(json.dumps(record, ensure_ascii=False) + "\n")


def ensure_api_server(api_base: str, proc_holder: dict[str, subprocess.Popen[Any] | None]) -> bool:
    sc, _ = http_json(api_base, "GET", "/api/v1/health", timeout=4.0)
    if sc == 200:
        return True
    endpoint = urllib.parse.urlsplit(api_base)
    if endpoint.scheme != "http" or endpoint.hostname not in ("127.0.0.1", "localhost", "::1"):
        log("API unavailable. Automatic server startup only supports local HTTP.")
        return False
    host = "[::1]" if endpoint.hostname == "::1" else "127.0.0.1"
    bind = f"{host}:{endpoint.port or 80}"
    if not SERVER_EXE.exists():
        log(f"API unreachable and binary missing: {SERVER_EXE}")
        return False
    cur = proc_holder.get("server")
    if cur is None or cur.poll() is not None:
        log(f"API unreachable -> starting {SERVER_EXE.name}")
        proc_holder["server"] = subprocess.Popen(
            [str(SERVER_EXE), "serve", "--bind", bind],
            cwd=str(REPO_ROOT),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    deadline = time.monotonic() + 20.0
    while time.monotonic() < deadline:
        sc, _ = http_json(api_base, "GET", "/api/v1/health", timeout=3.0)
        if sc == 200:
            log("API server healthy")
            return True
        time.sleep(0.75)
    log("API server failed to become healthy within 20s")
    return False


def stop_reactor(proc_holder: dict[str, subprocess.Popen[Any] | None]) -> None:
    p = proc_holder.get("reactor")
    if p is not None and p.poll() is None:
        log(f"Stopping managed reactor pid={p.pid}")
        try:
            # Closing the parent pipe allows cleanup (including policy restoration)
            # on Windows, where terminate() otherwise bypasses Python finally blocks.
            if p.stdin is not None:
                p.stdin.close()
            p.wait(timeout=60)
        except subprocess.TimeoutExpired:
            log("Reactor did not exit cleanly. Check the API policy before restarting.")
            p.terminate()
            p.wait(timeout=5)
            raise ReactorHalt("Forced shutdown")
    proc_holder["reactor"] = None


def ensure_reactor(
    args: argparse.Namespace,
    proc_holder: dict[str, subprocess.Popen[Any] | None],
) -> None:
    if args.no_manage_reactor or automation_paused(proc_holder):
        return
    p = proc_holder.get("reactor")
    if p is not None:
        code = p.poll()
        if code is None:
            return
        if code == EXIT_HALTED:
            raise ReactorHalt("Managed reactor halted")
        if p.stdin is not None:
            p.stdin.close()
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    cmd = [
        sys.executable,
        str(REACTOR_SCRIPT),
        "--mode",
        "daemon",
        "--brain",
        args.brain,
        "--gemini-model",
        args.gemini_model,
        "--brain-every-months",
        str(args.brain_every_months),
        "--heartbeat-sec",
        str(args.reactor_heartbeat),
        "--save-every",
        str(args.save_every),
        "--max-err-delta",
        str(args.max_err_delta),
    ]
    env = dict(os.environ, EU5_API_BASE=args.api_base.rstrip("/"), EU5_MANAGED_REACTOR="1",
               EU5_AGENT_DATA_DIR=str(DATA_DIR), EU5_USER_DATA_DIR=str(EU5_USER_DIR))
    with REACTOR_LOG.open("a", encoding="utf-8", errors="replace") as log_file:
        log_file.write(f"\n=== WATCHDOG SPAWN REACTOR {utc_now()} ===\n")
        log_file.flush()
        proc = subprocess.Popen(
            cmd, cwd=str(REPO_ROOT), env=env, stdin=subprocess.PIPE,
            stdout=log_file, stderr=subprocess.STDOUT,
        )
    proc_holder["reactor"] = proc
    log(f"Spawned managed eu5_event_reactor.py pid={proc.pid} -> {REACTOR_LOG}")


def wait_for_main_menu(api_base: str, launch_ts: float, timeout_sec: float = 180.0) -> bool:
    err_path = EU5_LOGS_DIR / "error.log"
    eu5_seen_at: float | None = None
    deadline = time.monotonic() + timeout_sec
    while time.monotonic() < deadline:
        if automation_paused():
            return False
        sc, st = http_json(api_base, "GET", "/api/v1/game/status", timeout=8.0)
        if sc == 200 and st.get("eu5_running"):
            if st.get("phase") == "in_game":
                return True
            if eu5_seen_at is None:
                eu5_seen_at = time.monotonic()
                log("eu5.exe process detected; waiting for Main Menu initialization...")
            elapsed_seen = time.monotonic() - eu5_seen_at
            err_fresh = False
            at_start = False
            if err_path.exists():
                try:
                    err_fresh = err_path.stat().st_mtime >= launch_ts
                    if err_fresh and elapsed_seen >= 15.0:
                        txt = err_path.read_text(encoding="utf-8", errors="replace")
                        at_start = "at game start" in txt or "MainMenu" in txt or "Loading finished" in txt
                except Exception:
                    pass
            if (err_fresh and at_start) or elapsed_seen >= 38.0:
                log(f"Main Menu ready candidate (elapsed={elapsed_seen:.1f}s, at_start={at_start}); settling 6s")
                time.sleep(6.0)
                return True
        time.sleep(3.0)
    return False


def resolve_load_match(expected_tag: str, explicit_match: str) -> str:
    if explicit_match:
        return explicit_match.strip()
    tag_l = expected_tag.lower().strip()
    if EU5_SAVES_DIR.exists():
        saves = sorted(
            EU5_SAVES_DIR.glob("*.eu5"),
            key=lambda p: p.stat().st_mtime,
            reverse=True,
        )
        for s in saves:
            name_l = s.name.lower()
            if name_l in ("eu5_api_load_slot.eu5", "eu5_api_snapshot.eu5"):
                continue
            if name_l.startswith("autosave_"):
                return s.stem
            if tag_l:
                if name_l.startswith(f"eu5_{tag_l}_"):
                    return s.stem
            elif name_l.startswith("eu5_"):
                return s.stem
    return ""


def continue_matches(load_match: str) -> bool:
    if not load_match:
        return True
    cg = EU5_USER_DIR / "continue_game.json"
    if not cg.exists():
        return False
    try:
        data = json.loads(cg.read_text(encoding="utf-8", errors="replace"))
        return load_match.lower() in str(data.get("title") or "").lower()
    except Exception:
        return False


def attempt_resume_from_menu(
    api_base: str,
    expected_tag: str = "",
    load_match: str = "",
    max_attempts: int = 10,
) -> tuple[bool, str | None]:
    in_game = False
    resumed_date = None
    want_tag = expected_tag.strip().upper()
    use_continue = continue_matches(load_match)
    for attempt in range(1, max_attempts + 1):
        if automation_paused():
            return False, "DIRECTIVE_PAUSE"
        sc_s, st = http_json(api_base, "GET", "/api/v1/game/status", timeout=10.0)
        if sc_s == 200 and st.get("phase") == "in_game":
            ov = st.get("overview") or {}
            got_tag = str(ov.get("tag") or "").upper()
            if want_tag and got_tag and got_tag != want_tag:
                log(f"SAFETY ABORT: loaded tag={got_tag} != expected_tag={want_tag}; refusing to unpause/run reactor!")
                return False, f"WRONG_TAG:{got_tag}"
            if is_game_over_overview(ov):
                log(f"GAME_OVER_DETECTED: tag={got_tag} date={ov.get('date')} owned_locations=0; refusing to unpause/run reactor!")
                return False, f"GAME_OVER:{got_tag}:{ov.get('date')}"
            in_game = True
            resumed_date = ov.get("date")
            break
        if sc_s == 200 and not st.get("eu5_running"):
            log(f"eu5.exe exited again during resume attempt {attempt}")
            break
        if attempt <= 2 and use_continue:
            sc_c, cres = http_json(api_base, "POST", "/api/v1/menu/continue", {}, timeout=12.0)
            log(f"Auto-Continue attempt {attempt}/{max_attempts} -> HTTP {sc_c} {cres.get('ok', cres)}")
        else:
            body = {"match": load_match} if load_match else {}
            sc_c, cres = http_json(api_base, "POST", "/api/v1/menu/load_latest", body, timeout=12.0)
            log(f"Auto-LoadLatest(match={load_match!r}) attempt {attempt}/{max_attempts} -> HTTP {sc_c} {cres.get('ok', cres)}")
        time.sleep(10.0)
    return in_game, resumed_date


def resume_session(args: argparse.Namespace, proc_holder: dict[str, subprocess.Popen[Any] | None]) -> None:
    if automation_paused(proc_holder):
        return
    # Local sessions inspect the dialog and report it before requesting speed 5.
    if args.brain != "local":
        http_json(args.api_base, "POST", "/api/v1/dialog/select", {"target": "message", "option": "accept"}, timeout=8.0)
        http_json(args.api_base, "POST", "/api/v1/dialog/select", {"target": "event", "option": "default"}, timeout=8.0)
        http_json(
            args.api_base, "POST", "/api/v1/actions",
            {"domain": "time", "kind": {"type": "control_time", "pause": False, "speed": 5}, "intent": "Watchdog unpause"},
            timeout=12.0,
        )
    ensure_reactor(args, proc_holder)


def recover_from_crash(
    api_base: str,
    args: argparse.Namespace,
    proc_holder: dict[str, subprocess.Popen[Any] | None],
    expected_tag: str = "",
) -> tuple[bool, dict[str, Any]]:
    t0 = time.monotonic()
    if automation_paused(proc_holder):
        return False, {"recovery": "paused"}
    stop_reactor(proc_holder)
    killed_cr = kill_crash_reporter()
    if killed_cr:
        log("Terminated lingering CrashReporter.exe")

    incident = collect_forensics()
    incident["event"] = "crash_detected"
    incident["crash_reporter_killed"] = killed_cr
    log(
        f"Crash detected! latest_crash={incident.get('crash', {}).get('folder', 'none')} "
        f"latest_save={incident.get('latest_save', {}).get('filename', 'none')}"
    )

    launch_ts = time.time()
    launched = False
    for launch_try in range(1, 4):
        if automation_paused():
            return False, {"recovery": "paused"}
        sc, lres = http_json(api_base, "POST", "/api/v1/game/launch", {}, timeout=15.0)
        log(f"Launch attempt {launch_try}/3 -> HTTP {sc} {lres}")
        if sc != 200 or not lres.get("ok"):
            if launch_try == 3:
                incident["recovery"] = "launch_failed"
                incident["launch_response"] = lres
                append_incident(incident)
                return False, incident
        time.sleep(15.0)
        sc_chk, st_chk = http_json(api_base, "GET", "/api/v1/game/status", timeout=8.0)
        running_now = bool(st_chk.get("eu5_running")) if sc_chk == 200 else False
        log(f"Launch check (15s, try {launch_try}/3): eu5_running={running_now}")
        if running_now:
            launched = True
            break
        kill_crash_reporter()

    if not launched:
        incident["recovery"] = "launch_not_running_after_3x15s"
        append_incident(incident)
        return False, incident

    if not wait_for_main_menu(api_base, launch_ts, timeout_sec=180.0):
        incident["recovery"] = "wait_main_menu_timeout"
        append_incident(incident)
        return False, incident

    load_match = resolve_load_match(expected_tag, args.load_match)
    in_game, resumed_date = attempt_resume_from_menu(
        api_base,
        expected_tag=expected_tag,
        load_match=load_match,
        max_attempts=10,
    )

    if not in_game:
        incident["recovery"] = "wrong_tag_abort" if (resumed_date or "").startswith("WRONG_TAG:") else "continue_failed"
        if resumed_date:
            incident["detail"] = resumed_date
        incident["elapsed_s"] = round(time.monotonic() - t0, 1)
        append_incident(incident)
        return False, incident

    resume_session(args, proc_holder)

    elapsed = round(time.monotonic() - t0, 1)
    incident["recovery"] = "recovered_in_game"
    incident["resumed_date"] = resumed_date
    incident["elapsed_s"] = elapsed
    append_incident(incident)
    log(f"RECOVERED into in_game! date={resumed_date} elapsed={elapsed}s")
    return True, incident


def main() -> int:
    ap = argparse.ArgumentParser(description="EU5 Crash Watchdog & zero-click autosave recovery")
    ap.add_argument("--api-base", default=BASE)
    ap.add_argument("--check-interval", type=float, default=5.0)
    ap.add_argument("--max-restarts", type=int, default=3)
    ap.add_argument("--window-sec", type=float, default=900.0)
    ap.add_argument("--no-manage-reactor", action="store_true")
    add_brain_options(ap)
    ap.add_argument("--reactor-heartbeat", type=int, default=10)
    ap.add_argument("--brain-every-months", type=int, default=6)
    ap.add_argument("--save-every", type=int, default=10)
    ap.add_argument("--max-err-delta", type=int, default=250)
    ap.add_argument("--expected-tag", default="", help="Optional country tag guard; empty = auto-latch onto active in-game tag")
    ap.add_argument("--load-match", default="")
    args = ap.parse_args()

    proc_holder: dict[str, subprocess.Popen[Any] | None] = {"server": None, "reactor": None}
    recent_recoveries: collections.deque[float] = collections.deque()
    menu_stuck_since: float | None = None
    active_expected_tag = args.expected_tag.strip().upper()
    was_in_game = False

    log(
        f"STARTED api={args.api_base} interval={args.check_interval}s "
        f"expected_tag={active_expected_tag or 'auto'} load_match={args.load_match or 'auto'} "
        f"breaker={args.max_restarts}/{int(args.window_sec)}s manage_reactor={not args.no_manage_reactor}"
    )

    try:
        while True:
            if automation_paused(proc_holder):
                time.sleep(args.check_interval)
                continue
            if not ensure_api_server(args.api_base, proc_holder):
                time.sleep(5.0)
                continue

            sc, st = http_json(args.api_base, "GET", "/api/v1/game/status", timeout=10.0)
            if sc != 200:
                log(f"game/status HTTP {sc}, retrying...")
                time.sleep(args.check_interval)
                continue

            if st.get("eu5_running"):
                if st.get("phase") == "in_game":
                    menu_stuck_since = None
                    ov = st.get("overview") or {}
                    got_tag = str(ov.get("tag") or "").upper()
                    if not active_expected_tag and got_tag:
                        active_expected_tag = got_tag
                        log(f"Auto-latched expected_tag={active_expected_tag}")
                    want_tag = active_expected_tag
                    if want_tag and got_tag and got_tag != want_tag:
                        if was_in_game:
                            log(
                                f"IN_GAME_TAG_CHANGE: {want_tag} -> {got_tag}; "
                                f"updating expected_tag and keeping reactor running."
                            )
                            append_incident({
                                "ts": utc_now(),
                                "event": "in_game_tag_change",
                                "old_tag": want_tag,
                                "new_tag": got_tag,
                                "date": ov.get("date"),
                            })
                            active_expected_tag = got_tag
                            ensure_reactor(args, proc_holder)
                        else:
                            log(f"SAFETY ABORT: active tag={got_tag} != expected_tag={want_tag}; refusing to run reactor!")
                            stop_reactor(proc_holder)
                    elif is_game_over_overview(ov):
                        log(
                            f"GAME_OVER_DETECTED: tag={got_tag} date={ov.get('date')} owned_locations=0; "
                            f"stopping reactor and exiting watchdog cleanly."
                        )
                        stop_reactor(proc_holder)
                        append_incident({
                            "ts": utc_now(),
                            "event": "game_over_detected",
                            "tag": got_tag,
                            "date": ov.get("date"),
                            "owned_locations": ov.get("owned_locations"),
                            "pop": ov.get("pop"),
                        })
                        return 0
                    else:
                        was_in_game = True
                        ensure_reactor(args, proc_holder)
                else:
                    was_in_game = False
                    if menu_stuck_since is None:
                        menu_stuck_since = time.monotonic()
                    elif (time.monotonic() - menu_stuck_since) >= 45.0:
                        load_match = resolve_load_match(active_expected_tag, args.load_match)
                        log(
                            f"EU5 stuck in frontend_or_loading >= 45s -> attempting auto-resume "
                            f"(expected_tag={active_expected_tag or 'auto'}, match={load_match!r})"
                        )
                        ok_r, rdate = attempt_resume_from_menu(
                            args.api_base,
                            expected_tag=active_expected_tag,
                            load_match=load_match,
                            max_attempts=6,
                        )
                        if ok_r:
                            menu_stuck_since = None
                            resume_session(args, proc_holder)
                            log(f"Menu auto-resume succeeded! date={rdate}")
                        else:
                            menu_stuck_since = time.monotonic()
                time.sleep(args.check_interval)
                continue
            menu_stuck_since = None
            was_in_game = False

            now = time.monotonic()
            while recent_recoveries and (now - recent_recoveries[0]) > args.window_sec:
                recent_recoveries.popleft()

            if len(recent_recoveries) >= args.max_restarts:
                msg = (
                    f"CRASH_LOOP_BREAKER_TRIPPED ({len(recent_recoveries)} recoveries "
                    f"within {int(args.window_sec)}s); pausing auto-relaunch for 60s"
                )
                log(msg)
                append_incident({"ts": utc_now(), "event": "crash_loop_breaker", "count": len(recent_recoveries)})
                time.sleep(60.0)
                continue

            recent_recoveries.append(now)
            ok, _ = recover_from_crash(args.api_base, args, proc_holder, expected_tag=active_expected_tag)
            if not ok:
                log("Recovery attempt failed; waiting 15s before retry")
                time.sleep(15.0)
    except ReactorHalt as exc:
        log(f"Automation stopped: {exc}")
    except KeyboardInterrupt:
        log("Shutting down watchdog...")
    finally:
        stop_reactor(proc_holder)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
