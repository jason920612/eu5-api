"""Longitudinal single-player EU5 tests on isolated, disposable copies only."""
from __future__ import annotations

import datetime as dt
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import time
import uuid

if __package__:
    from . import eu5_campaign_host as host, eu5_campaign_report as reports
    from . import eu5_campaign_sources as sources
    from .eu5_campaign_integrity import audit_segment
    from . import eu5_event_reactor as reactor, eu5_local_brain as brain
else:
    import eu5_campaign_host as host, eu5_campaign_report as reports
    import eu5_campaign_sources as sources
    from eu5_campaign_integrity import audit_segment
    import eu5_event_reactor as reactor, eu5_local_brain as brain

ROOT = Path(__file__).resolve().parents[1] / "scratch" / "campaigns"
PORT = 17655
DATE_ZERO = (1337 * 12 + 3, 1)
TERMINAL = {"complete", "eliminated"}
STALL_SECONDS = 25


def now():
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds")


def log(msg):
    print(now(), msg, flush=True)


def read(path, fallback=None):
    if not path.exists():
        return fallback
    return json.loads(path.read_text(encoding="utf-8-sig"))


def write(path, data):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    # Windows can deny rename while a status viewer has the target open.
    # Retry only the atomic publication, never replay a game action.
    for attempt in range(24):
        try:
            tmp.replace(path)
            return
        except PermissionError:
            if attempt == 23:
                raise
            time.sleep(min(0.02 * 2**attempt, 0.4))


def append(path, row):
    with path.open("a", encoding="utf-8") as output:
        output.write(json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n")


def day(date):
    parsed = reports.game_date(date)
    if not parsed:
        raise ValueError(f"Invalid game date {date!r}")
    return parsed


def request(method, path, body=None):
    conn = http.client.HTTPConnection("127.0.0.1", PORT, timeout=35)
    try:
        data = json.dumps(body).encode() if body is not None else None
        conn.request(method, "/api/v1/" + path, data, {"Content-Type": "application/json"})
        resp = conn.getresponse()
        raw = resp.read()
        if resp.status != 200:
            raise RuntimeError(f"{path} HTTP {resp.status}: {raw[:250]!r}")
        return json.loads(raw)
    finally:
        conn.close()


def command(kind, domain="script"):
    result = request("POST", "actions", {"domain": domain, "intent": "Isolated EU5 longitudinal test",
                                        "kind": kind, "visualize": False, "dry_run": False})
    # Only approve the exact action submitted by this client. Leave global L1 unchanged.
    if result.get("status") == "pending_approval":
        result = request("POST", f"actions/{result['id']}/approve", {})
    ack = result.get("ack_payload") or {}
    if result.get("status") != "executed_acked" or ack.get("ok") is not True:
        raise RuntimeError(f"{kind['type']} {result.get('status')}: {result.get('message')}")
    return ack


def overview():
    state = request("GET", "live/overview")
    if not state.get("tag") or state.get("owned_locations") in (None, ""):
        raise RuntimeError("Incomplete live overview")
    day(state.get("date"))
    return state


def auto(value):
    command(dict(type="set_auto_event", enabled=value))


def clock(paused):
    result = command(dict(type="control_time", pause=paused, speed=5), "time")
    return str(result.get("is_paused")) == str(int(paused))


def pause():
    auto(False)
    if not clock(True):
        raise RuntimeError("Failed to confirm pause")


def resume():
    auto(True)
    clock(False)



def world_script(countries, *, scopes=None):
    """A simultaneous cross-section is observational and separate from the seven player runs."""
    fields = {
        "event": "bench_country", "date": "[GetDateString]", "tag": "[THIS.GetCountry.GetTag]",
        "owned_locations": "[THIS.GetCountry.GetOwnedLocationCount]",
        "gold": "[THIS.GetCountry.GetCurrencyValue('gold')]",
        "stability": "[THIS.GetCountry.GetCurrencyValue('stability')]",
        "income": "[THIS.GetCountry.GetIncomeValue]", "pop": "[THIS.GetCountry.GetTotalPopulationNoLink]",
        "army_size": "[THIS.GetCountry.GetArmySize]", "levy_power": "[THIS.GetCountry.GetArmyLevyPowerValue]",
        "war_exhaustion": "[THIS.GetCountry.GetCurrencyValue('war_exhaustion')]",
    }
    parts = []
    for country in countries:
        tag = country["tag"]
        scope = (scopes or {}).get(tag, tag)
        for code in (tag, scope):
            if not re.fullmatch("[A-Z0-9]{3}", code):
                raise ValueError(code)
        record = json.dumps(dict(fields, requested=tag, scope=scope), separators=(",", ":")).replace('"', '\\"')
        emit = 'test_log = { name = eu5_api text = "@@EU5API_EVT:' + record + '" }'
        # Several countries can form Great Britain, and a revolt can share
        # England's tag history. Require both the named scope and its history.
        if scope in country.get("successors", []):
            emit = "if = { limit = { has_or_had_tag = " + tag + " } " + emit + " }"
        parts.append("c:" + scope + " ?= { " + emit + " }")
    return "\n".join(parts)

def source_db(root):
    path = (root / "data" / "eu5_state.db").resolve()
    return sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=5)


def check_player(ov, country, required_date=None):
    if ov["tag"] not in (country["tag"], *country.get("aliases", [])):
        raise RuntimeError(f"Expected {country['tag']}, got {ov['tag']}")
    date = day(ov["date"])
    if required_date and date != required_date:
        raise RuntimeError(f"Unexpected load date: {ov['date']}")
    if date == DATE_ZERO and ov.get("capital_tag") != country.get("capital"):
        raise RuntimeError(f"Unexpected initial capital: {ov.get('capital_tag')}")


def last_id(db):
    return db.execute("SELECT coalesce(max(id),0) FROM live_events").fetchone()[0]



def make_seeds(root, plan):
    """One paused world, without advancing time or editing territorial or financial state."""
    folder = root / "seeds"
    folder.mkdir(exist_ok=True)
    manifest = read(folder / "index.json", {})
    pid = host.game_pid(root)
    if not pid:
        raise RuntimeError("A paused test world is required")
    for country in plan["countries"][1:] + plan["countries"][:1]:
        tag = country["tag"]
        if not re.fullmatch("[A-Z0-9]{3}", tag):
            raise ValueError(tag)
        if tag in manifest:
            continue
        if host.game_pid(root) != pid:
            raise RuntimeError("Process changed while collecting starts")
        ov = overview()
        if day(ov["date"]) != DATE_ZERO or ov["is_paused"] != "1":
            raise RuntimeError("Initial world is not paused on 1337-04-01")
        if ov["tag"] != tag:
            request("POST", "gui/exec", {"expression": f"ExecuteConsoleCommand('tag {tag}')"})
            time.sleep(1.8)
            ov = overview()
        check_player(ov, country, DATE_ZERO)
        if ov["is_paused"] != "1":
            raise RuntimeError("Country switch advanced time")
        name = f"bench_start_{tag.lower()}"
        ack = command({"type": "save_snapshot", "name": name})
        filename = ack["name"]
        if not re.fullmatch(name + r"(?:_[a-z0-9]+)?\.eu5", filename):
            raise RuntimeError(f"Unexpected save name: {filename}")
        src = root / "profile" / "save games" / filename
        dest = folder / filename
        if not dest.exists():
            os.link(src, dest)
        if not os.path.samefile(src, dest):
            raise FileExistsError(dest)
        manifest[tag] = {"save": filename, "created": now(), "overview": ov}
        write(folder / "index.json", manifest)
        log(f"Validated {tag} -> {ov['tag']}, {ov['date']}, capital {ov['capital_tag']}, locations {ov['owned_locations']}, {filename}")


class Interrupted(Exception):
    pass


class Campaign:
    def __init__(self, root, plan, country):
        self.root, self.plan, self.country = root, plan, country
        self.tag = country["tag"]
        self.folder = root / "runs" / self.tag
        self.folder.mkdir(parents=True, exist_ok=True)
        self.path = self.folder / "status.json"
        self.state = read(self.path, {"tag": self.tag, "date": "", "segment": 0, "start_year": 1337,
                                      "target_year": 1337 + plan["years"], "status": "pending"})
        self.target = DATE_ZERO[0] + 12 * plan["years"]
        self.db = source_db(root)
        self.cursor = self.state.get("cursor", last_id(self.db))
        self.last_sample = None
        self.last_tick = time.monotonic()
        self.interesting = set()
        self.message_at = None
        self.pid = None

    def save(self, **fields):
        self.state.update(fields, updated_at=now(), cursor=self.cursor)
        write(self.path, self.state)

    def row(self, stream, **fields):
        append(self.folder / f"{stream}.jsonl", {"ts": now(), "segment": self.state["segment"], **fields})

    def issue(self, kind, detail):
        self.row("incidents", date=self.state.get("date"), kind=kind, detail=str(detail)[:750])
        log(f"{self.tag} {kind}: {detail}")

    def report(self):
        try:
            reports.write_report(self.root)
        except (OSError, ValueError) as exc:
            log(f"Report unavailable, retry on next sample: {exc}")

    def audit(self):
        if "session_start" not in self.state:
            return
        try:
            self.events()
            sources.harvest(self)
            self.save()
            journal = audit_segment(self.folder, self.db, self.state["segment"],
                                    self.state["segment_start"], self.cursor)
            self.row("audits", date=self.state["date"], journal=journal,
                     sources=sources.audit_sources(self))
        except (OSError, ValueError, sqlite3.Error) as exc:
            self.issue("audit_failed", exc)

    def check(self):
        control = read(self.root / "control.json", {})
        if control.get("stop") or control.get("pause"):
            raise Interrupted("Local stop requested")
        if shutil.disk_usage(self.root).free < 8 * 1024**3:
            raise Interrupted("Less than 8 GiB available")

    def guard(self):
        if not self.pid or host.game_pid(self.root) != self.pid:
            raise RuntimeError("Isolated game process unavailable or changed")
        host.ensure_server(self.root, PORT)

    def events(self):
        rows = self.db.execute(
            "SELECT id,timestamp,event_type,payload_json FROM live_events "
            "WHERE source='bridge' AND id>? ORDER BY id", (self.cursor,)).fetchall()
        for eid, ts, event, raw in rows:
            payload = json.loads(raw)
            date = payload.get("date")
            if event == "bench_country":
                self.row("world", id=eid, ts=ts, player=self.state["tag"], **payload)
                if hasattr(self, "_world") and payload.get("date") == self._world_date:
                    self._world.add(payload.get("requested"))
                self.cursor = eid
                continue
            self.row("events", id=eid, ts=ts, event=event, date=date, payload=payload)
            self.cursor = eid
            if event == "monthly_pulse" and date:
                month = day(date)[0]
                prev = self.state.get("last_month")
                if prev is not None and month > prev + 1:
                    self.issue("pulse_gap", f"{month-prev-1} missing monthly notifications before {date}")
                if prev is not None and month < prev:
                    raise RuntimeError(f"Game clock moved backwards: {date}")
                if prev != month:
                    self.last_tick = time.monotonic()
                    self.message_at = None
                self.state.update(last_month=month, date=date)
            if (event == "auto_event_selected"
                    or (event == "dialog_opened" and payload.get("target") == "message")):
                self.message_at = time.monotonic()
            if event in reactor.DECISION_EVENTS:
                self.interesting.add(event)
        if rows:
            self.save()

    def resume_after_message(self):
        """An accepted notification can leave EU5 paused with no dialog to click."""
        self.message_at = None
        self.guard()
        ov = overview()
        if (str(ov.get("is_paused")) != "1" or str(ov.get("is_showing_dialog")) != "0"
                or ov["tag"] != self.state["tag"] or reactor.is_game_over_overview(ov)):
            return
        self.check()
        self.events()
        confirmed = clock(False)
        self.row("actions", date=ov["date"], kind="resume_after_message",
                 confirmed=confirmed, player_pause=ov.get("is_paused_by_player"),
                 game_pause=ov.get("is_paused_by_game"))
        log(f"{self.tag} {ov['date']} resume after message, confirmed={confirmed}")

    def cross_section(self, date):
        # A display alias may become the only resolvable country scope mid-game.
        # Query fallbacks only while paused on the same day, never carry values forward.
        self._world_date, self._world = date, set()
        countries = self.plan["countries"]
        expected = {country["tag"] for country in countries}
        candidates = {c["tag"]: [c["tag"], *c.get("aliases", []), *c.get("successors", [])]
                      for c in countries}
        for attempt in range(max(map(len, candidates.values()), default=0)):
            scopes = {tag: names[attempt] for tag, names in candidates.items()
                      if tag not in self._world and attempt < len(names)}
            pending = [c for c in countries if c["tag"] in scopes]
            if not pending:
                break
            command({"type": "run_effect", "script": world_script(pending, scopes=scopes)})
            for _ in range(5):
                self.events()
                if all(c["tag"] in self._world for c in pending):
                    break
                time.sleep(.12)
        self.events()
        missing = sorted(expected - self._world)
        if missing != self.state.get("missing_scopes", []):
            if missing:
                self.issue("world_unavailable", f"{date}: no response for {', '.join(missing)}")
            self.state["missing_scopes"] = missing

    def sample(self, reason):
        ov = overview()
        if str(ov.get("is_paused")) != "1":
            raise RuntimeError("Cannot collect a stable sample while time is advancing")
        self.events()
        if ov["tag"] != self.state["tag"]:
            self.issue("tag_changed", f"{self.state['tag']} -> {ov['tag']}, {ov['date']}")
        ctx = {"overview": ov, "trigger_event": reason, "directive": {"experimental_actions": False}}
        dec = brain.decide_local(ctx)
        self.row("observations", overview=ov, reason=reason, decision=dec, mode="shadow")
        year_month = day(ov["date"])[0]
        self.interesting.clear()
        if year_month - self.state.get("last_world", 0) >= 12:
            self.cross_section(ov["date"])
            self.state["last_world"] = year_month
        self.last_sample = day(ov["date"])[0]
        self.save(date=ov["date"], tag=ov["tag"], last_observation=ov["date"])
        if year_month - self.state.get("last_audit", 0) >= 12:
            self.audit()
            self.save(last_audit=year_month)
        log(f"{self.tag} {ov['date']} {ov['tag']} {reason} loc={ov['owned_locations']} "
            f"gold={ov.get('gold')} risk={dec['reserve_risk']}")
        return ov

    def checkpoint(self, ov):
        self.guard()
        name = f"bench_{self.tag.lower()}_{day(ov['date'])[0]//12}_{self.state['segment']}"
        result = command({"type": "save_snapshot", "name": name})
        filename = result.get("name", "")
        path = self.root / "profile" / "save games" / filename
        if not re.fullmatch(re.escape(name) + r"(?:_[a-zA-Z0-9]+)?\.eu5", filename) or not path.is_file():
            raise RuntimeError(f"Unconfirmed save {filename}")
        self.save(date=ov["date"], checkpoint=filename, checkpoint_date=ov["date"],
                  checkpoint_tag=ov["tag"], retries=0)
        self.row("checkpoints", date=ov["date"], tag=ov["tag"], name=filename, bytes=path.stat().st_size)
        self.audit()
        self.report()

    def begin(self, pid, expected, *, attached=False):
        self.pid = pid
        self.guard()
        self.check()
        ov = overview()
        if attached:
            if ov["tag"] != self.state["tag"] or day(ov["date"]) < day(self.state["checkpoint_date"]):
                raise RuntimeError("Live session differs from checkpoint")
            self.events()
            self.audit()
        elif expected:
            check_player(ov, {"tag": self.state["checkpoint_tag"], "capital": self.country["capital"]},
                         day(self.state["checkpoint_date"]))
        else:
            check_player(ov, self.country, DATE_ZERO)
        if not attached:
            self.cursor = last_id(self.db)
            self.state.pop("last_world", None)
            self.state.pop("last_audit", None)
            self.state.update(session_start=self.cursor, session=self.state["segment"]+1,
                              native_offset=0, sdk_offset=0, native_inode=None, sdk_inode=None)
        elif "session_start" not in self.state:
            self.state.update(session_start=self.cursor, session=self.state["segment"]+1)
        self.save(status="running", tag=ov["tag"], date=ov["date"], segment=self.state["segment"]+1,
                  segment_start=self.cursor, last_month=None, note="", pid=pid)
        pause()
        settings = read(self.root / "profile" / "pdx_settings.json", {})
        self.row("actions", date=ov["date"], kind="simulation_settings", speed=5,
                 maximize_tick_speed=settings.get("Graphics", {}).get("maximize_tick_speed", False))
        os.environ["EU5_LOCAL_DECISION_LOG"] = str(self.folder / "decisions.jsonl")
        ov = self.sample("resume" if expected else "start")
        if not expected:
            enabled = list(dict.fromkeys(reactor.CORE_SYSTEMS + reactor.SAFE_SURPLUS_SYSTEMS + reactor.EXPANSION_SYSTEMS))
            script = "\n".join("set_automated_system = { system = " + name + " activate = yes }" for name in enabled)
            command({"type": "run_effect", "script": script})
            self.row("actions", date=ov["date"], kind="native_automation", requested=enabled,
                     status="script_acknowledged")
            self.checkpoint(ov)
        self.report()
        self.check()
        resume()
        self.last_tick = time.monotonic()

    def monitor(self):
        """Capture annual and event-driven samples while native automation runs."""
        last_report = self.last_sample
        failures = 0
        stalled_month = None
        while True:
            time.sleep(1.5)
            self.check()
            self.events()
            month = self.state.get("last_month") or self.last_sample
            check_at = day(self.state["checkpoint_date"])[0] + 120
            milestone = month >= min(self.target, check_at)
            elapsed = time.monotonic() - self.last_tick
            since_world = month - self.state.get("last_world", self.last_sample)
            if not milestone and since_world < 12 and not self.interesting and elapsed < STALL_SECONDS:
                if self.message_at is not None and elapsed > 7 and time.monotonic() - self.message_at > 4:
                    self.resume_after_message()
                continue
            self.guard()
            pause()
            reason = (",".join(sorted(self.interesting)) or ("checkpoint" if milestone else
                      "stall" if elapsed >= STALL_SECONDS else "monthly_pulse"))
            ov = self.sample(reason)
            if reactor.is_game_over_overview(ov):
                time.sleep(1)
                again = overview()
                if reactor.is_game_over_overview(again) and ov["tag"] == again["tag"]:
                    self.save(status="eliminated", note="連續兩次查詢顯示領地為零，待核對滅國原因")
                    return
            if self.last_sample >= self.target or milestone:
                self.checkpoint(ov)
                if self.last_sample >= self.target:
                    self.save(status="complete", note="已達目標月份，結束快照已保存")
                    return
            elif elapsed >= STALL_SECONDS:
                failures = failures + 1 if stalled_month == self.last_sample else 1
                stalled_month = self.last_sample
                self.issue("quiet_stream", f"{int(elapsed)}s since pulse, dialog={ov.get('is_showing_dialog')}")
                if failures >= 3:
                    raise RuntimeError("No confirmed progress after repeated recovery attempts")
                request("POST", "dialog/rescan")
                self.events()
            else:
                failures = 0
            self.check()
            resume()
            self.last_tick = time.monotonic()
            if self.last_sample - last_report >= 12 or milestone or since_world >= 12 or reason != "monthly_pulse":
                self.report()
                last_report = self.last_sample


def stage_save(root, source, label):
    # The game's "latest" menu ignores filters. Keep exactly one file visible
    # during startup and retain all previous files outside the active directory.
    root = root.resolve()
    saves = root / "profile" / "save games"
    source = source.resolve(strict=True)
    if (saves.resolve() != saves or not source.is_relative_to(root) or
            source.suffix.lower() != ".eu5" or source.stat().st_size < 32 or
            not re.fullmatch(r"[A-Z0-9]{3}", label)):
        raise RuntimeError("Unexpected save or directory")
    with source.open("rb") as f:
        if not f.read(8).startswith(b"SAV03"):
            raise ValueError(f"Unexpected save header: {source}")
    archive = root / "archive" / uuid.uuid4().hex
    if archive.resolve() != archive:
        raise RuntimeError("Unexpected archive path")
    archive.mkdir(parents=True)
    # Validate all paths and finish copying before changing the visible list.
    visible = list(saves.glob("*.eu5"))
    if any(not p.is_file() or p.resolve() != p for p in visible):
        raise RuntimeError("Unexpected link in isolated save folder")
    staged = archive / "staged.tmp"
    shutil.copyfile(source, staged)
    if source.stat().st_size != staged.stat().st_size:
        raise RuntimeError("Incomplete campaign copy")
    for path in visible:
        path.rename(archive / path.name)
    staged.rename(saves / f"batch_{label}.eu5")


def find_source(campaign):
    root = campaign.root
    filename = campaign.state.get("checkpoint")
    if not filename:
        entry = read(root / "seeds" / "index.json")[campaign.tag]
        return root / "seeds" / entry["save"]
    if not re.fullmatch(r"bench_[a-z0-9_]+\.eu5", filename):
        raise RuntimeError("Invalid checkpoint name")
    path = root / "profile" / "save games" / filename
    if path.exists():
        return path
    return next((root / "archive").glob("*/" + filename))


def start_world(campaign):
    root = campaign.root
    if host.game_pid(root) is not None:
        raise RuntimeError("Refusing to stage files while EU5 is running")
    src = find_source(campaign)
    log(f"Staging {src.name} for {campaign.tag}")
    stage_save(root, src, campaign.tag)
    campaign.check()
    before = last_id(campaign.db)
    pid = host.launch(root)
    campaign.pid = pid
    campaign.save(status="running", pid=pid, note="等待獨立存檔載入")
    campaign.report()
    logfile = root / "profile" / "logs" / "error.log"
    start = time.monotonic()
    ready, attempts, retry = None, 0, 0
    while time.monotonic() - start < 490:
        campaign.check()
        time.sleep(3)
        elapsed = time.monotonic() - start
        if campaign.db.execute("SELECT 1 FROM live_events WHERE source='bridge' AND id>? "
                               "AND event_type='gui_boot' LIMIT 1", (before,)).fetchone():
            time.sleep(4)
            campaign.guard()
            return pid
        if ready is None and elapsed >= 40:
            if elapsed > 210 or (logfile.exists() and "CGenericAction" in logfile.read_text(
                    encoding="utf-8", errors="ignore")):
                ready = elapsed
                retry = elapsed + 42
        if ready is not None and attempts < 4 and elapsed >= retry:
            campaign.guard()
            request("POST", "menu/load_latest", {})
            attempts += 1
            retry = elapsed + 64
            log(f"Loading {campaign.tag}, attempt {attempts}")
    raise RuntimeError("No in-game bridge after launch")


def exit_world(campaign):
    # A graceful in-game exit, never taskkill. Restrict it to our own PID.
    campaign.guard()
    request("POST", "gui/exec", {"expression": "Application.Quit"})
    for _ in range(22):
        time.sleep(2)
        try:
            remaining = host.game_pid(campaign.root)
        except RuntimeError:
            # Windows may drop CommandLine just before removing a terminated
            # process. Only observe again. No commands while identity is unclear.
            time.sleep(2)
            remaining = host.game_pid(campaign.root)
        if remaining is None:
            time.sleep(6)
            return
    raise RuntimeError("Game still open after exit request")


def run_batch(root):
    host.ensure_server(root, PORT)
    plan = read(root / "plan.json")
    if request("GET", "policy").get("level") != "l1_approve":
        raise RuntimeError("Use an isolated API with default L1 approval")
    for country in plan["countries"]:
        c = Campaign(root, plan, country)
        try:
            if c.state["status"] in TERMINAL:
                continue
            c.check()
            c.report()
            pid = host.game_pid(root)
            attached = pid is not None and bool(c.state.get("checkpoint"))
            if pid:
                if pid != c.state.get("pid"):
                    raise RuntimeError("Unrecognized live session, refusing to attach")
                if not attached:
                    ov = overview()
                    check_player(ov, c.country, DATE_ZERO)
                    if str(ov.get("is_paused")) != "1":
                        raise RuntimeError("Initial game is not paused")
            else:
                pid = start_world(c)
            c.begin(pid, bool(c.state.get("checkpoint")), attached=attached)
            c.monitor()
            c.audit()
            c.report()
            exit_world(c)
            # Some game.log messages only flush on a graceful exit.
            c.audit()
            c.report()
        except (Exception, KeyboardInterrupt) as exc:
            stop = isinstance(exc, (Interrupted, KeyboardInterrupt))
            if stop:
                log(f"{c.tag} pausing: {exc}")
            else:
                c.issue("blocked", exc)
            if c.pid and c.state["status"] not in TERMINAL:
                try:
                    c.guard()
                    pause()
                    c.events()
                    ov = overview()
                    if c.state.get("checkpoint") and ov["tag"] == c.state["tag"] and stop:
                        c.checkpoint(ov)
                except Exception as inner:
                    c.issue("pause_failed", inner)
            if c.state["status"] not in TERMINAL:
                c.save(status="paused" if stop else "blocked", note=str(exc)[:300])
            c.report()
            if stop:
                return "paused"
            # A closed game can be recovered from one of our own snapshots.
            # Never kill or take over an unexpected process or loop on one bad save.
            if (c.pid and c.state.get("checkpoint") and c.state["status"] == "blocked"
                    and c.state.get("retries", 0) < 2 and host.game_pid(root) is None):
                c.save(retries=c.state.get("retries", 0) + 1, note="遊戲程序結束，從最近的快照續跑")
                return "retry"
            raise
        finally:
            c.db.close()
    log("All countries have reached a terminal state")
    reports.write_report(root)


def main():
    import msvcrt
    root = ROOT.resolve(strict=True)
    if root != ROOT or (root / "profile").resolve() != root / "profile":
        raise RuntimeError("Unexpected isolated directory")
    with (root / "worker.lock").open("a+b") as lock:
        lock.seek(0)
        msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        (root / "worker.pid").write_text(str(os.getpid()), encoding="ascii")
        while run_batch(root) == "retry":
            time.sleep(25)


if __name__ == "__main__":
    main()
