use crate::state::AppState;
use eu5_bridge::{ActionKind, ActionRequest};
use eu5_core::{ActionDomain, AutonomyLevel, PolicyConfig};
use eu5_knowledge::{evaluate_formula, EvalContext};
use eu5_parser::{query_save_path, read_save_summary};
use eu5_state::list_saves;
use serde_json::{json, Value};

pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "eu5_health",
            "description": "Get eu5-api system health, EU5 version, reflection counts, bridge mod status, and engine docs status.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "eu5_list_categories",
            "description": "List all dynamically reflected EU5 common/* categories and entity counts.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "eu5_search_knowledge",
            "description": "Search any EU5 game entity across 120+ categories by ID, Chinese name, or English name.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search substring (ID / Chinese / English)" },
                    "category": { "type": "string", "description": "Optional category filter, e.g. building_types, goods, laws" },
                    "limit": { "type": "integer", "default": 20 }
                },
                "required": ["query"]
            }
        },
        {
            "name": "eu5_get_entity",
            "description": "Fetch full raw JSON definition, source file, and localized names/descriptions for an entity.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "category": { "type": "string" },
                    "id": { "type": "string" }
                },
                "required": ["category", "id"]
            }
        },
        {
            "name": "eu5_query_defines",
            "description": "Query EU5 global defines (2,000+ engine constants from 00_defines.txt etc.).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "section": { "type": "string", "description": "Optional section like NGame, NEconomy, NCountry" },
                    "query": { "type": "string", "description": "Optional substring filter" },
                    "limit": { "type": "integer", "default": 40 }
                }
            }
        },
        {
            "name": "eu5_list_formulas",
            "description": "Search compiled EU5 script_values formulas.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "default": 30 }
                }
            }
        },
        {
            "name": "eu5_get_formula",
            "description": "Inspect the full AST, Chinese/English step descriptions, and dependencies of an EU5 script_value formula.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        },
        {
            "name": "eu5_evaluate_formula",
            "description": "Evaluate an EU5 formula step-by-step with given variables, flags, and scopes; returns final value and Chinese/English trace.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "vars": { "type": "object", "additionalProperties": { "type": "number" } },
                    "flags": { "type": "object", "additionalProperties": { "type": "boolean" } },
                    "scopes": { "type": "object", "additionalProperties": { "type": "string" } }
                },
                "required": ["id"]
            }
        },
        {
            "name": "eu5_list_ui_views",
            "description": "List reflected .gui lateral views, OpenLateralView calls, and keyboard input actions.",
            "inputSchema": {
                "type": "object",
                "properties": { "query": { "type": "string" } }
            }
        },
        {
            "name": "eu5_list_actions_catalog",
            "description": "List declarative game actions reflected from generic_actions, country_interactions, cabinet_actions, decisions, laws, etc.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string" },
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "default": 30 }
                }
            }
        },
        {
            "name": "eu5_list_saves",
            "description": "List local EU5 save files with header format (SAV0300 plaintext vs SAV0303 binary), size, campaign ID, and date hint.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "eu5_query_save",
            "description": "Inspect a save summary or query an arbitrary dot-path on a plaintext SAV0300 save.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filename": { "type": "string" },
                    "path": { "type": "string", "description": "Optional dot-path for plaintext SAV0300 saves" }
                },
                "required": ["filename"]
            }
        },
        {
            "name": "eu5_diff_snapshots",
            "description": "Diff two recorded SQLite campaign snapshots.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "snapshot_a": { "type": "string" },
                    "snapshot_b": { "type": "string" }
                },
                "required": ["snapshot_a", "snapshot_b"]
            }
        },
        {
            "name": "eu5_recent_events",
            "description": "Fetch recent live events from game.log and bridge debug.log telemetry.",
            "inputSchema": {
                "type": "object",
                "properties": { "limit": { "type": "integer", "default": 25 } }
            }
        },
        {
            "name": "eu5_policy",
            "description": "Get or update the L0-L3 autonomy policy config.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "level": { "type": "string", "enum": ["l0_observe", "l1_approve", "l2_delegated", "l3_full_auto"] },
                    "confirm_high_risk": { "type": "boolean" },
                    "default_visualize": { "type": "boolean" }
                }
            }
        },
        {
            "name": "eu5_search_engine_effects",
            "description": "Search reflected EU5 script_docs (effects, triggers, scopes, event_targets) with descriptions and supported scopes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["effect", "trigger", "scope", "event_target"], "default": "effect" },
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "default": 30 }
                }
            }
        },
        {
            "name": "eu5_search_gui_functions",
            "description": "Search reflected EU5 dump_data_types GUI functions and promotes with signatures and return types.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "default": 30 }
                }
            }
        },
        {
            "name": "eu5_query_live_state",
            "description": "Read live player country metrics (tag, name, date, income, pop, gold, stability, prestige, manpower) straight from running EU5 memory via @@EU5API_ACK.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dry_run": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "eu5_live_overview",
            "description": "Read full live country overview (macro economy, ruler, gp_rank, military, capital summary, estates, cabinet, active constructions, wars, disasters) in one call.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "eu5_live_locations",
            "description": "Read top owned locations ranked by development with province/area/region/market/food/control/RGO context.",
            "inputSchema": {
                "type": "object",
                "properties": { "limit": { "type": "integer", "default": 25 } }
            }
        },
        {
            "name": "eu5_live_location_detail",
            "description": "Read a location's full profile plus all buildings, neighboring locations (including foreign owners), and province siblings.",
            "inputSchema": {
                "type": "object",
                "properties": { "location": { "type": "string", "default": "capital" } }
            }
        },
        {
            "name": "eu5_live_strategic",
            "description": "Read markets, neighbor countries, subjects, rivals, wars, armies, navies, and international organizations.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "eu5_live_briefing",
            "description": "Single-call complete situational awareness combining overview, top locations, capital neighborhood context, strategic picture, and recent events.",
            "inputSchema": {
                "type": "object",
                "properties": { "limit": { "type": "integer", "default": 15 } }
            }
        },
        {
            "name": "eu5_game_status",
            "description": "Check whether EU5 is running and in which phase (not_running, frontend_or_loading, in_game), plus error/debug log sizes, available saves, and live overview if in-game.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "eu5_menu_action",
            "description": "Pure text-interface control of EU5 launcher, Main Menu, and 1337 Lobby without any mouse clicks (launch, continue, load, new_game, select_country, start_lobby, quit).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["launch", "continue", "load", "new_game", "to_lobby", "select_country", "start_lobby", "quit"] },
                    "save": { "type": "string" },
                    "tag": { "type": "string" },
                    "auto_start": { "type": "boolean" }
                },
                "required": ["op"]
            }
        },
        {
            "name": "eu5_capabilities",
            "description": "List full SDK v4.0 capability matrix covering all 14 EU5 Wiki domains, 33 native automated systems, engine counts, and boundaries.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "eu5_gui_exec",
            "description": "Execute any EU5 global GUI function on demand via -filewatcher (e.g. OpenLateralView, ToggleAutoExpandRGO, ToggleAutomationCategory).",
            "inputSchema": {
                "type": "object",
                "properties": { "expression": { "type": "string" } },
                "required": ["expression"]
            }
        },
        {
            "name": "eu5_dialog_select",
            "description": "Select an option on an open Event/Age/Expedition/Omen window or MessagePopup (target: event|message, option: default|adm|dip|mil|accept|decline).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "enum": ["event", "message"] },
                    "option": { "type": "string" }
                },
                "required": ["target", "option"]
            }
        },
        {
            "name": "eu5_save_live_snapshot",
            "description": "Trigger a plaintext SAV0300 snapshot save (default name eu5_api_probe, never overwriting user campaign saves).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "default": "eu5_api_probe" },
                    "dry_run": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "eu5_action",
            "description": "Compile, preview (dry_run), queue, or dispatch a native Jomini engine action (zero mouse hijack, zero screenshots).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "domain": { "type": "string" },
                    "action_type": { "type": "string", "enum": ["open_view", "run_effect", "gui_function", "dump_engine_docs", "bridge_ping", "control_time", "save_snapshot", "load_snapshot", "query_live_state", "live_query", "construct_building", "destroy_building", "upgrade_rgo", "construct_road", "upgrade_location_rank", "create_colonial_charter", "abandon_colonial_charter", "raise_all_levies", "declare_war", "white_peace", "annex_country", "create_market", "run_months", "set_auto_event", "assign_cabinet", "research_advance", "set_age_preference", "grant_estate_privilege", "revoke_estate_privilege", "enact_policy", "add_reform", "change_societal_value", "set_automated_system", "take_estate_loan", "add_spy_network", "add_casus_belli", "add_rival", "create_relation", "execute_declarative_action"] },
                    "intent": { "type": "string" },
                    "view": { "type": "string" },
                    "params": { "type": "string" },
                    "script": { "type": "string" },
                    "expression": { "type": "string" },
                    "category": { "type": "string" },
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "location": { "type": "string" },
                    "building_type": { "type": "string" },
                    "road_type": { "type": "string" },
                    "rank": { "type": "string" },
                    "province_definition": { "type": "string" },
                    "unit_type": { "type": "string" },
                    "cb": { "type": "string" },
                    "months": { "type": "integer" },
                    "enabled": { "type": "boolean" },
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "query_type": { "type": "string" },
                    "target": { "type": "string" },
                    "limit": { "type": "integer" },
                    "pause": { "type": "boolean" },
                    "speed": { "type": "integer" },
                    "visualize": { "type": "boolean" },
                    "dry_run": { "type": "boolean", "default": true }
                },
                "required": ["action_type", "intent"]
            }
        }
    ])
}

pub async fn handle_rpc(state: &AppState, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");

    // Notifications have no id
    if id.is_none() && method.starts_with("notifications/") {
        return None;
    }
    let resp_id = id.unwrap_or(Value::Null);

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "subscribe": false, "listChanged": false }
            },
            "serverInfo": {
                "name": "eu5-api",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let params = msg.get("params").cloned().unwrap_or(json!({}));
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call_tool(state, tool_name, args).await {
                Ok(data) => Ok(json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&data).unwrap_or_default() }],
                    "isError": false
                })),
                Err(err) => Ok(json!({
                    "content": [{ "type": "text", "text": err }],
                    "isError": true
                })),
            }
        }
        "resources/list" => Ok(json!({
            "resources": [
                {
                    "uri": "eu5://health",
                    "name": "EU5 API Health & Reflection Stats",
                    "mimeType": "application/json"
                },
                {
                    "uri": "eu5://categories",
                    "name": "EU5 Reflected Common Categories",
                    "mimeType": "application/json"
                },
                {
                    "uri": "eu5://policy",
                    "name": "EU5 Action Autonomy Policy",
                    "mimeType": "application/json"
                }
            ]
        })),
        "resources/read" => {
            let uri = msg
                .get("params")
                .and_then(|p| p.get("uri"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let payload = match uri {
                "eu5://health" => json!(state.kb.stats),
                "eu5://categories" => json!(state.kb.list_categories()),
                "eu5://policy" => json!(state.policy.get_policy()),
                other => {
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": resp_id,
                        "error": { "code": -32002, "message": format!("Unknown resource: {other}") }
                    }));
                }
            };
            Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                }]
            }))
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    };

    match result {
        Ok(res) => Some(json!({ "jsonrpc": "2.0", "id": resp_id, "result": res })),
        Err((code, message)) => Some(json!({
            "jsonrpc": "2.0",
            "id": resp_id,
            "error": { "code": code, "message": message }
        })),
    }
}

async fn call_tool(state: &AppState, name: &str, args: Value) -> Result<Value, String> {
    match name {
        "eu5_health" => {
            let bs = eu5_bridge::compiler::bridge_status(
                state.config.resolved_user_data_dir().as_deref(),
                state.config.resolved_bridge_mod_dir().as_deref(),
            );
            Ok(json!({
                "status": "ok",
                "stats": state.kb.stats,
                "bridge": bs,
                "engine_docs": state.kb.engine_docs.status
            }))
        }
        "eu5_list_categories" => Ok(json!(state.kb.list_categories())),
        "eu5_search_knowledge" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let cat = args.get("category").and_then(|v| v.as_str());
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
            Ok(json!(state.kb.search(q, cat, limit.min(200))))
        }
        "eu5_get_entity" => {
            let cat = args.get("category").and_then(|v| v.as_str()).unwrap_or("");
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            state
                .kb
                .get_entity(cat, id)
                .map(|r| json!(r))
                .ok_or_else(|| format!("Entity '{cat}/{id}' not found"))
        }
        "eu5_query_defines" => {
            let section = args.get("section").and_then(|v| v.as_str());
            let query = args.get("query").and_then(|v| v.as_str());
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(40) as usize;
            Ok(json!(state.kb.query_defines(section, query, limit.min(200))))
        }
        "eu5_list_formulas" => {
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(30) as usize;
            let hits: Vec<_> = state
                .kb
                .formulas
                .values()
                .filter(|f| {
                    q.is_empty()
                        || f.id.to_lowercase().contains(&q)
                        || f.name_zh
                            .as_deref()
                            .map(|s| s.to_lowercase().contains(&q))
                            .unwrap_or(false)
                })
                .take(limit.min(200))
                .map(|f| json!({ "id": f.id, "kind": f.kind, "name_zh": f.name_zh, "name_en": f.name_en, "source_file": f.source_file }))
                .collect();
            Ok(json!(hits))
        }
        "eu5_get_formula" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            state
                .kb
                .formulas
                .get(id)
                .map(|f| json!(f))
                .ok_or_else(|| format!("Formula '{id}' not found"))
        }
        "eu5_evaluate_formula" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let ctx = EvalContext {
                vars: args
                    .get("vars")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default(),
                flags: args
                    .get("flags")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default(),
                scopes: args
                    .get("scopes")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default(),
            };
            evaluate_formula(id, &ctx, &state.kb)
                .map(|r| json!(r))
                .ok_or_else(|| format!("Formula '{id}' not found"))
        }
        "eu5_list_ui_views" => {
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            let views: Vec<_> = state
                .kb
                .ui_catalog
                .lateral_views
                .iter()
                .filter(|v| q.is_empty() || v.id.to_lowercase().contains(&q))
                .take(100)
                .collect();
            let calls: Vec<_> = state
                .kb
                .ui_catalog
                .open_view_calls
                .iter()
                .filter(|c| q.is_empty() || c.view.to_lowercase().contains(&q))
                .take(100)
                .collect();
            Ok(json!({
                "lateral_views": views,
                "open_view_calls": calls,
                "input_actions_count": state.kb.ui_catalog.input_actions.len()
            }))
        }
        "eu5_list_actions_catalog" => {
            let kind = args.get("kind").and_then(|v| v.as_str());
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(30) as usize;
            let items: Vec<_> = state
                .kb
                .actions_catalog
                .iter()
                .filter(|a| kind.map(|k| a.kind == k).unwrap_or(true))
                .filter(|a| {
                    q.is_empty()
                        || a.id.to_lowercase().contains(&q)
                        || a.name_zh
                            .as_deref()
                            .map(|s| s.to_lowercase().contains(&q))
                            .unwrap_or(false)
                })
                .take(limit.min(200))
                .collect();
            Ok(json!(items))
        }
        "eu5_list_saves" => {
            let Some(udir) = state.config.resolved_user_data_dir() else {
                return Err("EU5 user_data_dir not detected".into());
            };
            Ok(json!(list_saves(&udir)))
        }
        "eu5_query_save" => {
            let Some(udir) = state.config.resolved_user_data_dir() else {
                return Err("EU5 user_data_dir not detected".into());
            };
            let filename = args.get("filename").and_then(|v| v.as_str()).unwrap_or("");
            if filename.contains("..") || filename.contains('/') || filename.contains('\\') {
                return Err("Invalid save filename".into());
            }
            let full = udir.join("save games").join(filename);
            if !full.exists() {
                return Err(format!("Save '{filename}' not found"));
            }
            if let Some(dot_path) = args.get("path").and_then(|v| v.as_str()) {
                query_save_path(&full, dot_path)
            } else {
                read_save_summary(&full).map(|s| json!(s)).map_err(|e| e.to_string())
            }
        }
        "eu5_diff_snapshots" => {
            let a = args.get("snapshot_a").and_then(|v| v.as_str()).unwrap_or("");
            let b = args.get("snapshot_b").and_then(|v| v.as_str()).unwrap_or("");
            state.db.diff_snapshots(a, b).map(|d| json!(d)).map_err(|e| e.to_string())
        }
        "eu5_recent_events" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(25) as usize;
            state.db.recent_events(limit.min(200)).map(|e| json!(e)).map_err(|e| e.to_string())
        }
        "eu5_policy" => {
            let mut pol: PolicyConfig = state.policy.get_policy();
            let mut changed = false;
            if let Some(lvl_s) = args.get("level").and_then(|v| v.as_str()) {
                if let Ok(lvl) = serde_json::from_value::<AutonomyLevel>(json!(lvl_s)) {
                    pol.level = lvl;
                    changed = true;
                }
            }
            if let Some(c) = args.get("confirm_high_risk").and_then(|v| v.as_bool()) {
                pol.confirm_high_risk = c;
                changed = true;
            }
            if let Some(vis) = args.get("default_visualize").and_then(|v| v.as_bool()) {
                pol.default_visualize = vis;
                changed = true;
            }
            if changed {
                pol = state.policy.set_policy(pol).map_err(|e| e.to_string())?;
            }
            Ok(json!(pol))
        }
        "eu5_search_engine_effects" => {
            let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("effect");
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(30) as usize;
            Ok(json!(state.kb.engine_docs.search_effects_or_triggers(kind, q, limit.min(200))))
        }
        "eu5_search_gui_functions" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(30) as usize;
            Ok(json!(state.kb.engine_docs.search_gui_data_types(q, limit.min(200))))
        }
        "eu5_query_live_state" => {
            let dry_run = args.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false);
            let req = ActionRequest {
                domain: ActionDomain::Navigation,
                kind: ActionKind::QueryLiveState { expression_or_script: None },
                intent: "Query live player country telemetry".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: Some(false),
                dry_run,
            };
            state
                .policy
                .submit_action(req, &state.kb)
                .await
                .map(|r| json!(r))
                .map_err(|e| e.to_string())
        }
        "eu5_live_overview" => crate::http::run_live_query(state, "overview", None, None).await,
        "eu5_live_locations" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(25).clamp(1, 100) as u32;
            crate::http::run_live_query(state, "locations", None, Some(limit)).await
        }
        "eu5_live_location_detail" => {
            let loc = args.get("location").and_then(|v| v.as_str()).unwrap_or("capital").to_string();
            crate::http::run_live_query(state, "location_detail", Some(loc), None).await
        }
        "eu5_live_strategic" => crate::http::run_live_query(state, "strategic", None, None).await,
        "eu5_live_briefing" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(15).clamp(1, 50) as u32;
            let overview = crate::http::run_live_query(state, "overview", None, None).await?;
            let top_locations = crate::http::run_live_query(state, "locations", None, Some(limit)).await?;
            let capital_context = crate::http::run_live_query(state, "location_detail", Some("capital".into()), None).await?;
            let strategic = crate::http::run_live_query(state, "strategic", None, None).await?;
            let recent_events = state.db.recent_events(15).unwrap_or_default();
            Ok(json!({
                "overview": overview,
                "top_locations": top_locations,
                "capital_context": capital_context,
                "strategic": strategic,
                "recent_events": recent_events
            }))
        }
        "eu5_game_status" => {
            let mut err_lines = 0usize;
            let mut dbg_bytes = 0u64;
            if let Some(udir) = state.config.resolved_user_data_dir() {
                if let Ok(txt) = std::fs::read_to_string(udir.join("logs").join("error.log")) {
                    err_lines = txt.lines().count();
                }
                if let Ok(meta) = std::fs::metadata(udir.join("logs").join("debug.log")) {
                    dbg_bytes = meta.len();
                }
            }
            let ov = tokio::time::timeout(
                std::time::Duration::from_millis(1600),
                crate::http::run_live_query(state, "overview", None, None),
            )
            .await
            .ok()
            .and_then(|r| r.ok());
            Ok(json!({
                "phase": if ov.is_some() { "in_game" } else { "frontend_or_not_running" },
                "error_log_lines": err_lines,
                "debug_log_bytes": dbg_bytes,
                "overview": ov
            }))
        }
        "eu5_menu_action" => {
            let op = args.get("op").and_then(|v| v.as_str()).unwrap_or("");
            match op {
                "continue" => crate::http::dispatch_menu_cmd(state, "FrontEndMainView.OnContinue").await,
                "new_game" => crate::http::dispatch_menu_cmd(state, "FrontEndMainView.CheckPlaysetAndStartNewGame('OnSinglePlayer')").await,
                "to_lobby" => crate::http::dispatch_menu_cmd(state, "FrontEndSinglePlayerView.ToCountrySelect").await,
                "start_lobby" => crate::http::dispatch_menu_cmd(state, "LobbyView.ControlSelected;GameLobby.Ready;StartLobbyGame").await,
                "quit" => crate::http::dispatch_menu_cmd(state, "FrontEndMainView.OnQuit").await,
                "select_country" => {
                    let tag = args.get("tag").and_then(|v| v.as_str()).unwrap_or("").to_ascii_uppercase();
                    if tag.is_empty() { return Err("tag required".to_string()); }
                    let r = crate::http::dispatch_menu_cmd(state, &format!("SetLobbyCountryTag('{tag}')")).await?;
                    if args.get("auto_start").and_then(|v| v.as_bool()).unwrap_or(false) {
                        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                        let _ = crate::http::dispatch_menu_cmd(state, "LobbyView.ControlSelected;GameLobby.Ready;StartLobbyGame").await;
                    }
                    Ok(r)
                }
                "load" => {
                    let save = args.get("save").and_then(|v| v.as_str()).unwrap_or("");
                    let stem: String = save.strip_suffix(".eu5").unwrap_or(save).chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
                    let Some(udir) = state.config.resolved_user_data_dir() else { return Err("user_data_dir not resolved".to_string()); };
                    let src = udir.join("save games").join(format!("{stem}.eu5"));
                    let slot = udir.join("save games").join("eu5_api_load_slot.eu5");
                    std::fs::copy(&src, &slot).map_err(|e| e.to_string())?;
                    crate::http::dispatch_menu_cmd(state, "ExecuteConsoleCommand('load eu5_api_load_slot')").await
                }
                "launch" => {
                    #[cfg(target_os = "windows")]
                    {
                        std::process::Command::new(r"C:\Program Files (x86)\Steam\steam.exe")
                            .args(["-applaunch", "3450310", "-debug_mode", "-filewatcher"])
                            .spawn()
                            .map_err(|e| e.to_string())?;
                        Ok(json!({ "ok": true, "status": "launched_steam", "args": "-debug_mode -filewatcher" }))
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        Err("Windows only".to_string())
                    }
                }
                other => Err(format!("Unknown menu op: {other}")),
            }
        }
        "eu5_capabilities" => Ok(json!({
            "protocol": "jomini_zero_hotreload_v4.0",
            "effects": state.kb.engine_docs.status.effects_count,
            "triggers": state.kb.engine_docs.status.triggers_count,
            "gui_data_types": state.kb.engine_docs.status.gui_data_types_count,
            "entities": state.kb.stats.entities_count,
            "actions_catalog": state.kb.stats.actions_catalog_count,
            "endpoint": "/api/v1/capabilities"
        })),
        "eu5_gui_exec" => {
            let expr = args.get("expression").and_then(|v| v.as_str()).unwrap_or("").trim();
            if expr.is_empty() { return Err("expression required".to_string()); }
            crate::http::dispatch_ingame_gui_cmd(state, "eu5_api_ingame_cmd", expr).await
        }
        "eu5_dialog_select" => {
            let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("event").to_ascii_lowercase();
            let option = args.get("option").and_then(|v| v.as_str()).unwrap_or("default").to_ascii_lowercase();
            let (slot, expr) = match (target.as_str(), option.as_str()) {
                ("event", "default") => ("eu5_api_event_cmd", "EventWindow.SelectDefaultOption".to_string()),
                ("event", "adm") => ("eu5_api_event_cmd", "EventWindow.AccessOptionItemWithKey('adm').Select".to_string()),
                ("event", "dip") => ("eu5_api_event_cmd", "EventWindow.AccessOptionItemWithKey('dip').Select".to_string()),
                ("event", "mil") => ("eu5_api_event_cmd", "EventWindow.AccessOptionItemWithKey('mil').Select".to_string()),
                ("message", "decline") => ("eu5_api_msg_cmd", "MessagePopup.OnDecline".to_string()),
                ("message", _) => ("eu5_api_msg_cmd", "MessagePopup.OnAccept".to_string()),
                _ => return Err("target must be 'event' or 'message'".to_string()),
            };
            crate::http::dispatch_ingame_gui_cmd(state, slot, &expr).await
        }
        "eu5_save_live_snapshot" => {
            let dry_run = args.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false);
            let name = args.get("name").and_then(|v| v.as_str()).map(|s| s.to_string());
            let req = ActionRequest {
                domain: ActionDomain::Script,
                kind: ActionKind::SaveSnapshot { name },
                intent: "Trigger plaintext SAV0300 snapshot".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: Some(false),
                dry_run,
            };
            state
                .policy
                .submit_action(req, &state.kb)
                .await
                .map(|r| json!(r))
                .map_err(|e| e.to_string())
        }
        "eu5_action" => {
            let at = args.get("action_type").and_then(|v| v.as_str()).unwrap_or("");
            let intent = args.get("intent").and_then(|v| v.as_str()).unwrap_or("mcp action").to_string();
            let dry_run = args.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(true);
            let visualize = args.get("visualize").and_then(|v| v.as_bool());
            let domain = args
                .get("domain")
                .and_then(|v| serde_json::from_value::<ActionDomain>(v.clone()).ok())
                .unwrap_or(match at {
                    "open_view" | "query_live_state" => ActionDomain::Navigation,
                    "control_time" => ActionDomain::Time,
                    _ => ActionDomain::Script,
                });
            let kind = match at {
                "open_view" => ActionKind::OpenView {
                    view: args.get("view").and_then(|v| v.as_str()).unwrap_or("economy").to_string(),
                    params: args.get("params").and_then(|v| v.as_str()).map(|s| s.to_string()),
                },
                "run_effect" => ActionKind::RunEffect {
                    script: args.get("script").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    visualize_view: args.get("view").and_then(|v| v.as_str()).map(|s| s.to_string()),
                    visualize_params: args.get("params").and_then(|v| v.as_str()).map(|s| s.to_string()),
                },
                "gui_function" => ActionKind::GuiFunction {
                    expression: args.get("expression").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "dump_engine_docs" => ActionKind::DumpEngineDocs,
                "bridge_ping" => ActionKind::BridgePing,
                "control_time" => ActionKind::ControlTime {
                    pause: args.get("pause").and_then(|v| v.as_bool()),
                    speed: args.get("speed").and_then(|v| v.as_u64()).map(|n| n as u8),
                },
                "save_snapshot" => ActionKind::SaveSnapshot {
                    name: args.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()),
                },
                "load_snapshot" => ActionKind::LoadSnapshot {
                    name: args.get("name").and_then(|v| v.as_str()).unwrap_or("eu5_api_probe").to_string(),
                },
                "query_live_state" => ActionKind::QueryLiveState {
                    expression_or_script: args.get("script").and_then(|v| v.as_str()).map(|s| s.to_string()),
                },
                "live_query" => ActionKind::LiveQuery {
                    query_type: args.get("query_type").and_then(|v| v.as_str()).unwrap_or("overview").to_string(),
                    target: args.get("target").and_then(|v| v.as_str()).map(|s| s.to_string()),
                    limit: args.get("limit").and_then(|v| v.as_u64()).map(|n| n as u32),
                },
                "construct_building" => ActionKind::ConstructBuilding {
                    location: args.get("location").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    building_type: args.get("building_type").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "upgrade_rgo" => ActionKind::UpgradeRgo {
                    location: args.get("location").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "construct_road" => ActionKind::ConstructRoad {
                    road_type: args.get("road_type").and_then(|v| v.as_str()).unwrap_or("gravel_road").to_string(),
                    from: args.get("from").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    to: args.get("to").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "upgrade_location_rank" => ActionKind::UpgradeLocationRank {
                    location: args.get("location").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    rank: args.get("rank").and_then(|v| v.as_str()).unwrap_or("town").to_string(),
                },
                "create_colonial_charter" => ActionKind::CreateColonialCharter {
                    province_definition: args.get("province_definition").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "raise_all_levies" => ActionKind::RaiseAllLevies {
                    unit_type: args.get("unit_type").and_then(|v| v.as_str()).unwrap_or("army").to_string(),
                },
                "declare_war" => ActionKind::DeclareWar {
                    target: args.get("target").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    cb: args.get("cb").and_then(|v| v.as_str()).map(|s| s.to_string()),
                },
                "create_market" => ActionKind::CreateMarket {
                    location: args.get("location").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "run_months" => ActionKind::RunMonths {
                    months: args.get("months").and_then(|v| v.as_u64()).unwrap_or(12) as u32,
                },
                "set_auto_event" => ActionKind::SetAutoEvent {
                    enabled: args.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true),
                },
                "destroy_building" => ActionKind::DestroyBuilding {
                    location: args.get("location").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    building_type: args.get("building_type").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "assign_cabinet" => ActionKind::AssignCabinet {
                    action_id: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    target_location: args.get("location").and_then(|v| v.as_str()).map(|s| s.to_string()),
                    target_province_def: args.get("province_definition").and_then(|v| v.as_str()).map(|s| s.to_string()),
                },
                "research_advance" => ActionKind::ResearchAdvance {
                    advance_id: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "set_age_preference" => ActionKind::SetAgePreference {
                    focus: args.get("target").and_then(|v| v.as_str()).unwrap_or("adm").to_string(),
                },
                "grant_estate_privilege" => ActionKind::GrantEstatePrivilege {
                    privilege_id: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "revoke_estate_privilege" => ActionKind::RevokeEstatePrivilege {
                    privilege_id: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "enact_policy" => ActionKind::EnactPolicy {
                    policy_id: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "add_reform" => ActionKind::AddReform {
                    reform_id: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "change_societal_value" => ActionKind::ChangeSocietalValue {
                    value_type: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    delta: args.get("limit").and_then(|v| v.as_f64()).unwrap_or(5.0),
                },
                "set_automated_system" => ActionKind::SetAutomatedSystem {
                    system: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    activate: args.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true),
                },
                "take_estate_loan" => ActionKind::TakeEstateLoan {
                    amount: args.get("limit").and_then(|v| v.as_f64()),
                    interest: None,
                    months: args.get("months").and_then(|v| v.as_u64()).map(|n| n as u32),
                },
                "add_spy_network" => ActionKind::AddSpyNetwork {
                    target: args.get("target").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    value: args.get("limit").and_then(|v| v.as_f64()),
                },
                "add_casus_belli" => ActionKind::AddCasusBelli {
                    target: args.get("target").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    cb: args.get("cb").and_then(|v| v.as_str()).unwrap_or("cb_conquer_province").to_string(),
                },
                "add_rival" => ActionKind::AddRival {
                    target: args.get("target").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "create_relation" => ActionKind::CreateRelation {
                    target: args.get("target").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    relation_type: args.get("id").and_then(|v| v.as_str()).unwrap_or("alliance").to_string(),
                },
                "arrange_royal_marriage" => ActionKind::ArrangeRoyalMarriage {
                    target: args.get("target").and_then(|v| v.as_str()).map(|s| s.to_string()),
                },
                "white_peace" => ActionKind::WhitePeace {
                    target: args.get("target").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "annex_country" => ActionKind::AnnexCountry {
                    target: args.get("target").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    reason: args.get("params").and_then(|v| v.as_str()).map(|s| s.to_string()),
                },
                "abandon_colonial_charter" => ActionKind::AbandonColonialCharter {
                    province_definition: args.get("province_definition").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                },
                "execute_declarative_action" => ActionKind::ExecuteDeclarativeAction {
                    category: args.get("category").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    id: args.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    target_scope: args.get("params").and_then(|v| v.as_str()).map(|s| s.to_string()),
                },
                other => return Err(format!("Unknown action_type: {other}")),
            };
            let req = ActionRequest {
                domain,
                kind,
                intent,
                formula_refs: vec![],
                expected_delta: None,
                visualize,
                dry_run,
            };
            state
                .policy
                .submit_action(req, &state.kb)
                .await
                .map(|r| json!(r))
                .map_err(|e| e.to_string())
        }
        other => Err(format!("Unknown MCP tool: {other}")),
    }
}
