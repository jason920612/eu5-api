# `eu5-api` — Pure-Rust Native Engine Bridge & Event-Driven Decision SDK for Europa Universalis V

Zero computer-use. Zero screenshots. Zero mouse hijacking. Zero screen clutter.

`eu5-api` (SDK v5.2) dynamically reflects your local **Europa Universalis V** installation (`common/*`, `defines`, `modifier_type_definitions`, `script_values` formulas, `simp_chinese`/`english` localizations, `.gui` views/functions, `default.profile` hotkeys, and `script_docs`/`dump_data_types`) and pairs a unified Rust daemon with **non-destructive native `on_action` push events** and an optional **OpenRouter `google/gemini-decision-2` autonomous commander**:

- **REST API + OpenAPI 3.1** (`http://127.0.0.1:7555/docs`, `/api/v1/openapi.json`)
- **WebSocket & SSE live event streams** (`/ws/events`, `/api/v1/stream`)
- **MCP Server** (both `eu5-api mcp` over stdio and `POST /mcp` over HTTP)
- **CLI** (`info`, `search`, `formula`, `saves`, `mod`)
- **Zero-click Frontend & Lobby control** (`/api/v1/game/status`, `menu/*`, `lobby/*`)
- **Non-destructive Native `on_action` Push Events** (`mod_templates/eu5_api_on_actions.txt`) — hooks 9 engine events (`monthly_country_pulse`, `on_war_declared`, `on_civil_war_start`, `on_civil_war_won`, `on_location_changed_owner`, `on_parliament_started`, `on_parliament_passed`, `on_colonial_charter_finished`, `on_ruler_death`) tailed in 25ms by `eu5-state` and pushed over SSE/WS
- **Event-Driven Autonomous Commander + 20s Stall-Only Heartbeat** (`scripts/eu5_event_reactor.py`) with two-stage (`domestic_then_expand`) and `aggressive_state_building` modes, plus live steering via `data/agent_directive.json`
- **Google Gemini Decision 2 Strategic Brain** (`scripts/eu5_gemini_brain.py`) using OpenRouter's dedicated Decisions API (`POST https://openrouter.ai/api/v1/decisions`, calibrated `choice`/`noul`/`score` outputs, fallback to `google/gemini-4-hydrogen`)
- **Lightweight embedded Web Dashboard** (`http://127.0.0.1:7555/`)
- **Invisible 0x0 Companion Mod template** (`mod/eu5-bridge-mod/`)

## Workspace Crates

- `eu5-core` — config auto-detection, event bus types, `L0`–`L3` policy model
- `eu5-parser` — Clausewitz/Jomini PDXscript AST, localization parser, `.gui` & `input_profile` reflector, `SAV0300`/`SAV0303` save inspector, `script_docs`/`dump_data_types` importer
- `eu5-knowledge` — 3-tier dynamic knowledge registry + `script_values` formula compiler & step-by-step evaluator
- `eu5-state` — SQLite WAL snapshot/diff/event/action store + `notify` watcher tailing `save games/`, `game.log`, `debug.log`, and `eu5_api_sdk.log`
- `eu5-bridge` — native Jomini action compiler + `L0`–`L3` policy engine & approval queue
- `eu5-server` — unified `eu5-api` binary (REST, WS/SSE, MCP, CLI, embedded Web UI)

## Quickstart

```powershell
# Build & inspect local EU5 installation and reflection counts
cargo run --release -- info

# Evaluate a real EU5 formula step-by-step
cargo run --release -- formula eval guild_max_level --var development=20 --var population=100 --scope location_rank=city

# Run tests
cargo test --workspace

# Start the unified server
cargo run --release -- serve --bind 127.0.0.1:7555
```

### MCP Client Configuration (stdio)

```json
{
  "mcpServers": {
    "eu5-api": {
      "command": "/path/to/eu5-api/target/release/eu5-api.exe",
      "args": ["mcp"]
    }
  }
}
```

## Live Bridge Setup

1. Install the invisible bridge mod template:
   ```powershell
   .\target\release\eu5-api.exe mod install
   ```
2. Copy `mod_templates/eu5_api_on_actions.txt` into your bridge mod's `in_game/common/on_action/` directory (preserving UTF-8 BOM) to enable native engine push events.
3. Launch EU5 with `-debug_mode -filewatcher` and enable **EU5 Native API Bridge** in your playset.
4. Run `script_docs` and `dump_data_types` once in the EU5 console (or dispatch `dump_engine_docs`) so `eu5-api` reflects your engine's Effects, Triggers, Scopes, and GUI DataFunctions.
5. Call `POST /api/v1/actions` with `{"domain":"script","kind":{"type":"bridge_ping"},"intent":"handshake"}` and verify `executed_acked`.

## Autonomous Event-Driven Commander (Optional)

Configure your OpenRouter key via environment variable (never commit keys):

```powershell
$env:OPENROUTER_API_KEY = "sk-or-v1-..."

# Smoke-test the Google Gemini Decision 2 brain
python scripts/eu5_gemini_brain.py --smoke-test

# Start the event-driven Speed-5 commander with a 20s stall-only heartbeat
python scripts/eu5_event_reactor.py `
  --mode daemon `
  --use-gemini `
  --gemini-model google/gemini-decision-2 `
  --brain-every-months 6 `
  --heartbeat-sec 20 `
  --save-every 10 `
  --max-err-delta 60

# Optional: wake cleanly on exact 10-year decade boundaries (zero extra HTTP calls)
python scripts/wait_next_decade.py --target-year 1380 --timeout-sec 900
```

Live steering is supported at runtime via `data/agent_directive.json` (gitignored):

```json
{
  "pause": false,
  "stop": false,
  "focus": "aggressive_state_building",
  "auto_colonize": true,
  "auto_war": true,
  "target_country": "GYO",
  "save_now": "",
  "custom_actions": []
}
```

## Notes on Local Paths & Safety

- All game/log paths auto-detect from standard Steam/Documents locations and can be overridden via `eu5-api.toml` or `EU5_API_BASE`.
- `OPENROUTER_API_KEY` (or `OPENROUTER_KEY_FILE` / gitignored `data/local_key_path.txt`) is loaded strictly at runtime and never logged.
- Original user saves are never overwritten; automated checkpoints use the `eu5_<tag>_*` prefix.
- The local-save binary inspection test in `crates/eu5-parser/src/save.rs` runs only if `EU5_SAMPLE_SAVE_PATH` is explicitly set.
