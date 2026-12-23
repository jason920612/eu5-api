"""Start and identify the Windows processes for an isolated EU5 campaign batch."""
from __future__ import annotations

import ctypes
import http.client
import json
import ntpath
import os
from pathlib import Path
import subprocess
import time


REPO = Path(__file__).resolve().parents[1]


def _matches_profile(path: str, root: Path) -> bool:
    return bool(path) and ntpath.normcase(path.rstrip("/\\")) == ntpath.normcase(str(root.resolve() / "profile"))


def _healthy(root: Path, port: int) -> bool:
    # Do not follow redirects or send the probe through an environment proxy.
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=4)
    try:
        conn.request("GET", "/api/v1/health")
        resp = conn.getresponse()
        if resp.status != 200:
            raise RuntimeError(f"Unexpected server on port {port} (HTTP {resp.status})")
        body = json.loads(resp.read())
        path = body.get("stats", {}).get("user_data_dir")
        if not _matches_profile(path, root):
            raise RuntimeError(f"Refusing API on port {port} for another user directory: {path!r}")
        return True
    except ConnectionRefusedError:
        return False
    finally:
        conn.close()


def ensure_server(root: Path, port: int) -> None:
    """Reuse only a matching API. A busy or ambiguous port must never trigger a second launch."""
    root = root.resolve()
    if _healthy(root, port):
        return
    import tomllib

    config = root / "api.toml"
    with config.open("rb") as stream:
        settings = tomllib.load(stream)
    # The Rust server falls back to Documents if the configured profile is absent.
    if not (root / "profile").is_dir() or not _matches_profile(settings.get("user_data_dir"), root):
        raise RuntimeError(f"{config} must point to the existing campaign profile")
    if settings.get("bind_addr") != f"127.0.0.1:{port}":
        raise RuntimeError(f"Unexpected campaign bind address in {config}")
    log = root / "server.log"
    with log.open("ab") as output:
        server = subprocess.Popen(
            [str(root / "eu5-api.exe"), "--config", str(config), "serve"],
            cwd=REPO, stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if server.poll() is not None:
            raise RuntimeError(f"Campaign API exited ({server.returncode}). Check {log}")
        if _healthy(root, port):
            (root / "server.pid").write_text(f"{server.pid}\n", encoding="ascii")
            return
        time.sleep(0.75)
    raise TimeoutError(f"Campaign API did not become ready. Check {log}")


def _windows_args(line: str) -> list[str]:
    """Parse both "-userdir=C:/path with spaces" and -userdir="C:/path with spaces"."""
    parse = ctypes.windll.shell32.CommandLineToArgvW
    parse.argtypes = [ctypes.c_wchar_p, ctypes.POINTER(ctypes.c_int)]
    parse.restype = ctypes.POINTER(ctypes.c_wchar_p)
    count = ctypes.c_int()
    argv = parse(line, ctypes.byref(count))
    if not argv:
        raise ctypes.WinError()
    try:
        return argv[:count.value]
    finally:
        ctypes.windll.kernel32.LocalFree(ctypes.cast(argv, ctypes.c_void_p))


def game_pid(root: Path) -> int | None:
    """Fail closed when another EU5 is active, even alongside the test game."""
    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    command = (
        "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[System.Text.Encoding]::UTF8; "
        "$games = @(Get-CimInstance Win32_Process -Filter \"Name='eu5.exe'\" "
        "| Select-Object ProcessId,CommandLine); ConvertTo-Json -InputObject $games -Compress"
    )
    result = subprocess.run(
        [str(powershell), "-NoProfile", "-NonInteractive", "-Command", command],
        stdin=subprocess.DEVNULL, capture_output=True, encoding="utf-8-sig",
        check=True, timeout=15, creationflags=subprocess.CREATE_NO_WINDOW,
    )
    games = json.loads(result.stdout)
    if games == []:
        return None
    if len(games) != 1 or not games[0].get("CommandLine"):
        raise RuntimeError("Multiple or unidentifiable EU5 instances. Campaign controller suspended.")
    args = _windows_args(games[0]["CommandLine"])
    switches = [arg.partition("=")[2] for arg in args[1:]
                if arg.partition("=")[0].lower() == "-userdir"]
    if len(switches) != 1 or not _matches_profile(switches[0], root):
        raise RuntimeError("Another EU5 profile is in use. Campaign controller suspended.")
    return int(games[0]["ProcessId"])


def launch(root: Path) -> int:
    """Start a new Steam game. The caller must still wait for menu or campaign readiness."""
    profile = root.resolve() / "profile"
    if not profile.is_dir():
        raise FileNotFoundError(profile)
    steam = Path(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)")) / "Steam/steam.exe"
    if not steam.is_file():
        raise FileNotFoundError(steam)
    if game_pid(root) is not None:
        raise RuntimeError("The campaign game is already running")
    subprocess.Popen(
        [str(steam), "-applaunch", "3450310", "-debug_mode", "-filewatcher",
         f"-userdir={profile.as_posix()}"],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        pid = game_pid(root)
        if pid is not None:
            return pid
        time.sleep(1.5)
    raise TimeoutError("Steam did not start the isolated EU5 process within 90 seconds")
