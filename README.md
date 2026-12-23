# eu5-api

A local Rust API for **Europa Universalis V**. It indexes game definitions, formulas, localizations, GUI functions and save metadata. The companion mod adds live telemetry and commands. An optional Python reactor runs locally by default.

## Build and inspect

Use PowerShell from the repository root with Rust and Cargo installed. The examples target Windows and Steam. The mod targets EU5 1.4.x. Local inference and the event audit use the Python 3.10+ standard library.

```powershell
cargo build --release --locked
.\target\release\eu5-api.exe info
.\target\release\eu5-api.exe saves list
.\target\release\eu5-api.exe formula eval guild_max_level --var development=20 --var population=100 --scope location_rank=city
```

The Rust server detects Steam and Documents paths. Set `install_dir`, `user_data_dir`, `bridge_mod_dir` or `data_dir` in [eu5-api.toml](eu5-api.toml) to override them. For Python, set `EU5_USER_DATA_DIR` to the EU5 user folder and `EU5_AGENT_DATA_DIR` to the reactor output folder if they differ from the defaults. `EU5_API_BASE` selects the HTTP server.

## Connect a campaign

1. Close EU5 and run `.\target\release\eu5-api.exe mod install`. The installer writes the bridge mod, patched GUI copies and scripts in the EU5 user directory. It backs up an existing `playsets.json` once and registers the mod in the active playset. Verify **EU5 Native API Bridge** is enabled.
2. Launch EU5 with `-debug_mode -filewatcher` and load a campaign. For engine documentation, run `script_docs` and `dump_data_types` in the game console before starting the server.
3. Start the server in a dedicated terminal. Keep it bound to loopback. It exposes commands that can change the running game without authentication.

```powershell
.\target\release\eu5-api.exe serve --bind 127.0.0.1:7555
```

In a second terminal, check the server and the live bridge. A healthy API can still have no active campaign. Look for `phase = in_game` and the expected country in `overview`.

```powershell
$api = 'http://127.0.0.1:7555/api/v1'
Invoke-RestMethod "$api/health"
Invoke-RestMethod "$api/game/status"
Invoke-RestMethod "$api/live/briefing?limit=10"
```

- [Dashboard](http://127.0.0.1:7555/) · [API docs](http://127.0.0.1:7555/docs) · [OpenAPI](http://127.0.0.1:7555/api/v1/openapi.json)
- Use `GET /api/v1/stream` for SSE or `/ws/events` for WebSocket events. MCP clients can use `POST /mcp` or launch `eu5-api.exe mcp` over stdio.
- The default `l1_approve` policy queues script actions, including `bridge_ping`. For `pending_approval`, review the action and use `POST /api/v1/actions/{id}/approve`. A successful bridge ping returns `executed_acked`.

**Mod upgrades.** Rebuild and run `mod install` again after bridge changes. It installs the [15 native event hooks](mod_templates/eu5_api_on_actions.txt) automatically for a new installation, an empty placeholder or the original v5.2 hook file. If you customized that file, merge changes yourself. Back up other custom mod files before reinstalling. `mod uninstall` removes the configured bridge directory and restores the original playset backup when present, which can undo later playset edits.

## Run the optional reactor

For multi-country endurance tests, see the [seven-country campaign protocol](docs/campaigns.md). Its isolated batch runner collects native automation data and records local predictions without applying them. It runs separately from the normal reactor.

**Use a separate campaign save first.** All reactor modes can change the game. They request speed 5, enable EU5 automation, and switch the server to `l3_full_auto` with high-risk confirmation disabled. On exit the reactor normally requests a pause and restores the API policy. In-game automation settings can persist. After a forced stop, check `GET /api/v1/policy` before continuing.

This short local run stops after one monthly pulse or an earlier significant event. `--save-every 0` disables periodic checkpoints. `--no-native-setup` skips enabling the core game automation systems on startup. Existing settings, time control, directives and model decisions still apply.

```powershell
python scripts/eu5_event_reactor.py --brain local --mode watch --max-months 1 --save-every 0 --no-native-setup
```

For continuous play, run `python scripts/eu5_event_reactor.py --brain local --mode daemon`. Defaults include a decision on the first monthly pulse, every sixth pulse and on major events, a 20-second stall check, and checkpoints every 10 in-game years. Checkpoints use `eu5_<tag>_cp_<year>.eu5` and add an ID if the name is taken. The save directory must support hard links.

| Mode | Behavior and cost |
| --- | --- |
| `--brain local` (default) | Uses [bundled weights](models/eu5_policy.json) with no API key or remote model charges. The model can adjust automated spending to protect cash reserves. Cabinet and societal changes remain suggestions unless `experimental_actions` is enabled. |
| `--brain gemini` | Opts into OpenRouter. Set `OPENROUTER_API_KEY` or `OPENROUTER_KEY_FILE` privately. Proposing and selecting actions can incur separate charges and send campaign state, recent events and decisions to the provider. The standalone `eu5_gemini_brain.py --smoke-test` also makes live requests. |
| `--brain off` | Skips model calls. Game automation, time control, directives and saves still run. Both `off` and `gemini` can auto-select event defaults and accept messages. |

Review decisions in `data/ono_brain_decisions.jsonl`. The `cost` field is zero for local inference. Cloud costs use provider-reported usage and may be incomplete. Check your OpenRouter account for actual charges. See the [local model evaluation and retraining guide](docs/local-policy.md) for data requirements, baseline comparisons and limitations.

**Dialogs.** Local mode requests a rescan at startup, pauses and exits with code 20 when it detects a dialog. Review `data/pending_dialog.json` and resolve the windows in the game before restarting. Standard and expedition events can report choice text. Unknown or repeated keys appear as `null`. A single `/api/v1/dialog/select` call can affect multiple windows of the same type. Titles and event keys help identify a window but do not target it individually.

To check an existing window with auto-selection disabled, call `POST /api/v1/dialog/rescan` and inspect **new** `dialog_opened` events from `GET /api/v1/events/recent?limit=24`. A rescan can report the same window again. A dispatch receipt alone does not establish that an option took effect. Check the game state after any selection.

**Player controls.** Edit `data/agent_directive.json` while the reactor runs. For example, use the following to disable automated war declarations and colonization. Set `pause` or `stop` to `true` to interrupt play. Clear both before restarting.

```json
{"pause": false, "stop": false, "auto_war": false, "auto_colonize": false, "experimental_actions": false}
```

**Crash recovery.** Run `python scripts/eu5_crash_watchdog.py --brain local` in place of a standalone reactor for supervised play. It can start the API, close CrashReporter, relaunch EU5 via Steam and load a save. Add `--expected-tag FRA` with your own country tag to guard against resuming the wrong country. Check the actual save before relying on automatic recovery.

## Audit event delivery

The mod reports monthly pulses, wars, revolts, changes of ownership, parliamentary outcomes, colonial charters, ruler deaths, bankruptcy and country formation. GUI dialog notifications are separate from the 15 native hooks.

The read-only audit compares SDK logs and rotations, SQLite bridge events, `ono_event_log.jsonl` and `pending_dialog.json` by event name and in-game date. Adjust these paths if you changed the defaults.

```powershell
$logs = Join-Path $HOME 'Documents\Paradox Interactive\Europa Universalis V\logs'
python scripts/audit_eu5_events.py --logs "$logs" --db .\data\eu5_state.db --agent-data .\data
```

Inspect `sources` for read or parse errors, then `by_event` for `sdk_without_api` and `api_without_reactor`. Log rotation, overlapping campaigns, periods without a subscriber and events the reactor does not persist can all affect counts. The audit prints counts without raw payloads. Local state, decision logs and pending dialogs may contain campaign details.

## Tests

```powershell
cargo test --workspace --locked
python -m unittest discover -s tests
```

The optional real-save parser test reads a local save only when `EU5_SAMPLE_SAVE_PATH` is set.
