use crate::mcp;
use crate::state::AppState;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Json};
use axum::routing::{get, post};
use axum::Router;
use eu5_bridge::{compiler::bridge_status, ActionKind, ActionRequest, ActionResponse, BridgeStatus};
use eu5_core::{ActionDomain, BusEvent, PolicyConfig};
use eu5_knowledge::{
    evaluate_formula, CategorySummary, DeclarativeActionDef, DefineEntry, EntityRecord,
    EntitySummary, EvalContext, EvalResult, FormulaDef, KnowledgeStats, ModifierTypeDef,
};
use eu5_parser::{read_save_summary, EngineDocsStatus, SaveHeaderInfo, SaveSummary, UiCatalog};
use eu5_state::{list_saves, ActionLogRecord, LiveEventRecord, SnapshotDiff, SnapshotRecord};
use futures_util::stream::Stream;
use futures_util::SinkExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tower_http::cors::CorsLayer;
use utoipa::{OpenApi, ToSchema};

const INDEX_HTML: &str = include_str!("assets/index.html");

#[derive(Debug, Serialize, ToSchema)]
struct HealthResponse {
    status: String,
    version: String,
    stats: KnowledgeStats,
    bridge: BridgeStatus,
    engine_docs: EngineDocsStatus,
    parse_diagnostics_sample: Vec<eu5_parser::ParseDiagnostic>,
}

#[derive(Debug, Deserialize)]
struct SearchParams {
    q: Option<String>,
    category: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct DefinesParams {
    section: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct ActionsCatalogParams {
    kind: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct SaveQueryParams {
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SnapshotsParams {
    campaign_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct DiffParams {
    a: String,
    b: String,
}

#[derive(Debug, Deserialize)]
struct LimitParams {
    limit: Option<usize>,
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EngineDocsSearchParams {
    kind: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "EU5 Native API Bridge",
        version = "0.2.0",
        description = "Pure-Rust zero-mouse native engine reflection, formula evaluation, live telemetry, save/snapshot analytics, and Jomini bridge API for Europa Universalis V."
    ),
    paths(
        health,
        list_categories,
        search_knowledge,
        get_entity,
        query_defines,
        list_modifiers,
        get_engine_docs,
        search_engine_docs,
        list_formulas,
        get_formula,
        eval_formula,
        get_ui_catalog,
        list_actions_catalog,
        get_saves,
        get_save_detail,
        get_snapshots,
        diff_snapshots,
        get_recent_events,
        get_live_overview,
        get_live_locations,
        get_live_location_detail,
        get_live_strategic,
        get_live_briefing,
        get_game_status,
        launch_game,
        menu_continue,
        menu_load,
        menu_new_game,
        menu_to_lobby,
        menu_quit,
        lobby_select_country,
        lobby_start,
        gui_exec,
        dialog_rescan,
        dialog_select,
        peace_suggest_and_send,
        get_capabilities,
        get_policy,
        put_policy,
        submit_action,
        list_action_logs,
        approve_action,
        reject_action
    ),
    components(schemas(
        HealthResponse, KnowledgeStats, BridgeStatus, EngineDocsStatus,
        CategorySummary, EntitySummary, EntityRecord, DefineEntry, ModifierTypeDef,
        FormulaDef, EvalContext, EvalResult, DeclarativeActionDef, UiCatalog,
        SaveHeaderInfo, SaveSummary, SnapshotRecord, SnapshotDiff, LiveEventRecord,
        PolicyConfig, ActionRequest, ActionResponse, ActionLogRecord, BusEvent,
        MenuLoadReq, MenuNewGameReq, LobbySelectReq,
        GuiExecReq, DialogSelectReq, PeaceActionReq
    ))
)]
struct ApiDoc;

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_page))
        .route("/docs", get(docs_page))
        .route("/api/v1/openapi.json", get(openapi_json))
        .route("/api/v1/health", get(health))
        .route("/api/v1/knowledge/categories", get(list_categories))
        .route("/api/v1/knowledge/search", get(search_knowledge))
        .route("/api/v1/knowledge/entity/:category/:id", get(get_entity))
        .route("/api/v1/knowledge/defines", get(query_defines))
        .route("/api/v1/knowledge/modifiers", get(list_modifiers))
        .route("/api/v1/knowledge/engine-docs", get(get_engine_docs))
        .route("/api/v1/knowledge/engine-docs/search", get(search_engine_docs))
        .route("/api/v1/knowledge/ui-catalog", get(get_ui_catalog))
        .route("/api/v1/knowledge/actions-catalog", get(list_actions_catalog))
        .route("/api/v1/formulas", get(list_formulas))
        .route("/api/v1/formulas/:id", get(get_formula))
        .route("/api/v1/formulas/:id/evaluate", post(eval_formula))
        .route("/api/v1/saves", get(get_saves))
        .route("/api/v1/saves/:filename", get(get_save_detail))
        .route("/api/v1/snapshots", get(get_snapshots))
        .route("/api/v1/snapshots/diff", get(diff_snapshots))
        .route("/api/v1/events/recent", get(get_recent_events))
        .route("/api/v1/live/overview", get(get_live_overview))
        .route("/api/v1/live/locations", get(get_live_locations))
        .route("/api/v1/live/location/:key", get(get_live_location_detail))
        .route("/api/v1/live/strategic", get(get_live_strategic))
        .route("/api/v1/live/briefing", get(get_live_briefing))
        .route("/api/v1/game/status", get(get_game_status))
        .route("/api/v1/game/launch", post(launch_game))
        .route("/api/v1/menu/continue", post(menu_continue))
        .route("/api/v1/menu/load_latest", post(menu_load_latest))
        .route("/api/v1/menu/load", post(menu_load))
        .route("/api/v1/menu/new_game", post(menu_new_game))
        .route("/api/v1/menu/to_lobby", post(menu_to_lobby))
        .route("/api/v1/menu/quit", post(menu_quit))
        .route("/api/v1/lobby/select_country", post(lobby_select_country))
        .route("/api/v1/lobby/start", post(lobby_start))
        .route("/api/v1/gui/exec", post(gui_exec))
        .route("/api/v1/dialog/rescan", post(dialog_rescan))
        .route("/api/v1/dialog/select", post(dialog_select))
        .route("/api/v1/peace/suggest_and_send", post(peace_suggest_and_send))
        .route("/api/v1/capabilities", get(get_capabilities))
        .route("/api/v1/policy", get(get_policy).put(put_policy))
        .route("/api/v1/actions", get(list_action_logs).post(submit_action))
        .route("/api/v1/actions/:id/approve", post(approve_action))
        .route("/api/v1/actions/:id/reject", post(reject_action))
        .route("/mcp", post(mcp_http))
        .route("/ws/events", get(ws_events))
        .route("/api/v1/stream", get(sse_events))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn index_page() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn docs_page() -> Html<&'static str> {
    Html(r#"<!doctype html><html><head><meta charset="utf-8"><title>EU5 API OpenAPI Docs</title>
<style>body{background:#0f1419;color:#e6edf3;font-family:system-ui,sans-serif;padding:24px;max-width:980px;margin:auto}
a{color:#58a6ff}code{background:#1c232d;padding:2px 6px;border-radius:4px}pre{background:#161b22;padding:14px;border-radius:8px;overflow:auto}</style>
</head><body><h1>EU5 Native API Bridge — OpenAPI 3.1</h1>
<p>JSON spec: <a href="/api/v1/openapi.json">/api/v1/openapi.json</a> | Dashboard: <a href="/">/</a> | MCP HTTP: <code>POST /mcp</code></p>
<div id="out">Loading endpoints…</div>
<script>fetch('/api/v1/openapi.json').then(r=>r.json()).then(spec=>{
const out=document.getElementById('out');out.innerHTML='';
Object.entries(spec.paths||{}).forEach(([p,m])=>{
const d=document.createElement('div');d.style.cssText='margin:10px 0;padding:10px 14px;background:#161b22;border:1px solid #30363d;border-radius:8px';
d.innerHTML='<strong>'+Object.keys(m).map(k=>k.toUpperCase()).join(', ')+'</strong> <code>'+p+'</code> — '+(Object.values(m)[0]?.summary||'');
out.appendChild(d);});});</script></body></html>"#)
}

async fn openapi_json() -> Json<Value> {
    Json(serde_json::to_value(ApiDoc::openapi()).unwrap_or(json!({})))
}

#[utoipa::path(get, path = "/api/v1/health", responses((status = 200, body = HealthResponse)))]
async fn health(State(st): State<AppState>) -> Json<HealthResponse> {
    let bs = bridge_status(
        st.config.resolved_user_data_dir().as_deref(),
        st.config.resolved_bridge_mod_dir().as_deref(),
    );
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        stats: st.kb.stats.clone(),
        bridge: bs,
        engine_docs: st.kb.engine_docs.status.clone(),
        parse_diagnostics_sample: st.kb.parse_diagnostics.iter().take(10).cloned().collect(),
    })
}

#[utoipa::path(get, path = "/api/v1/knowledge/categories", responses((status = 200, body = Vec<CategorySummary>)))]
async fn list_categories(State(st): State<AppState>) -> Json<Vec<CategorySummary>> {
    Json(st.kb.list_categories())
}

#[utoipa::path(get, path = "/api/v1/knowledge/search", responses((status = 200, body = Vec<EntitySummary>)))]
async fn search_knowledge(
    State(st): State<AppState>,
    Query(p): Query<SearchParams>,
) -> Json<Vec<EntitySummary>> {
    let limit = p.limit.unwrap_or(50).min(300);
    Json(st.kb.search(p.q.as_deref().unwrap_or(""), p.category.as_deref(), limit))
}

#[utoipa::path(get, path = "/api/v1/knowledge/entity/{category}/{id}", responses((status = 200, body = EntityRecord), (status = 404)))]
async fn get_entity(
    State(st): State<AppState>,
    Path((category, id)): Path<(String, String)>,
) -> impl IntoResponse {
    match st.kb.get_entity(&category, &id) {
        Some(r) => (StatusCode::OK, Json(json!(r))),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Entity '{category}/{id}' not found") })),
        ),
    }
}

#[utoipa::path(get, path = "/api/v1/knowledge/defines", responses((status = 200, body = Vec<DefineEntry>)))]
async fn query_defines(
    State(st): State<AppState>,
    Query(p): Query<DefinesParams>,
) -> Json<Vec<DefineEntry>> {
    let limit = p.limit.unwrap_or(100).min(500);
    let items: Vec<_> = st
        .kb
        .query_defines(p.section.as_deref(), p.q.as_deref(), limit)
        .into_iter()
        .cloned()
        .collect();
    Json(items)
}

#[utoipa::path(get, path = "/api/v1/knowledge/modifiers", responses((status = 200, body = Vec<ModifierTypeDef>)))]
async fn list_modifiers(
    State(st): State<AppState>,
    Query(p): Query<SearchParams>,
) -> Json<Vec<ModifierTypeDef>> {
    let q = p.q.unwrap_or_default().to_lowercase();
    let limit = p.limit.unwrap_or(100).min(500);
    let items: Vec<_> = st
        .kb
        .modifiers
        .values()
        .filter(|m| {
            q.is_empty()
                || m.id.to_lowercase().contains(&q)
                || m.name_zh
                    .as_deref()
                    .map(|s| s.to_lowercase().contains(&q))
                    .unwrap_or(false)
        })
        .take(limit)
        .cloned()
        .collect();
    Json(items)
}

#[utoipa::path(get, path = "/api/v1/knowledge/engine-docs", responses((status = 200)))]
async fn get_engine_docs(State(st): State<AppState>) -> Json<Value> {
    Json(json!({
        "status": st.kb.engine_docs.status,
        "data_type_counts": st.kb.engine_docs.data_type_counts
    }))
}

#[utoipa::path(get, path = "/api/v1/knowledge/engine-docs/search", responses((status = 200)))]
async fn search_engine_docs(
    State(st): State<AppState>,
    Query(p): Query<EngineDocsSearchParams>,
) -> Json<Value> {
    let kind = p.kind.as_deref().unwrap_or("effect");
    let q = p.q.as_deref().unwrap_or("");
    let limit = p.limit.unwrap_or(50).min(200);
    if kind == "gui_func" || kind == "gui" || kind == "data_type" {
        Json(json!(st.kb.engine_docs.search_gui_data_types(q, limit)))
    } else {
        Json(json!(st.kb.engine_docs.search_effects_or_triggers(kind, q, limit)))
    }
}

#[utoipa::path(get, path = "/api/v1/formulas", responses((status = 200)))]
async fn list_formulas(
    State(st): State<AppState>,
    Query(p): Query<SearchParams>,
) -> Json<Value> {
    let q = p.q.unwrap_or_default().to_lowercase();
    let limit = p.limit.unwrap_or(100).min(500);
    let items: Vec<_> = st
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
        .take(limit)
        .map(|f| json!({
            "id": f.id,
            "kind": f.kind,
            "name_zh": f.name_zh,
            "name_en": f.name_en,
            "source_file": f.source_file,
            "ops_count": f.ops.len(),
            "deps": f.deps
        }))
        .collect();
    Json(json!(items))
}

#[utoipa::path(get, path = "/api/v1/formulas/{id}", responses((status = 200, body = FormulaDef), (status = 404)))]
async fn get_formula(State(st): State<AppState>, Path(id): Path<String>) -> impl IntoResponse {
    match st.kb.formulas.get(&id) {
        Some(f) => (StatusCode::OK, Json(json!(f))),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Formula '{id}' not found") })),
        ),
    }
}

#[utoipa::path(post, path = "/api/v1/formulas/{id}/evaluate", request_body = EvalContext, responses((status = 200, body = EvalResult), (status = 404)))]
async fn eval_formula(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(ctx): Json<EvalContext>,
) -> impl IntoResponse {
    match evaluate_formula(&id, &ctx, &st.kb) {
        Some(res) => (StatusCode::OK, Json(json!(res))),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Formula '{id}' not found") })),
        ),
    }
}

#[utoipa::path(get, path = "/api/v1/knowledge/ui-catalog", responses((status = 200, body = UiCatalog)))]
async fn get_ui_catalog(
    State(st): State<AppState>,
    Query(p): Query<SearchParams>,
) -> Json<Value> {
    let q = p.q.unwrap_or_default().to_lowercase();
    let views: Vec<_> = st
        .kb
        .ui_catalog
        .lateral_views
        .iter()
        .filter(|v| q.is_empty() || v.id.to_lowercase().contains(&q))
        .collect();
    let calls: Vec<_> = st
        .kb
        .ui_catalog
        .open_view_calls
        .iter()
        .filter(|c| q.is_empty() || c.view.to_lowercase().contains(&q))
        .collect();
    let funcs: Vec<_> = st
        .kb
        .ui_catalog
        .jomini_functions
        .iter()
        .filter(|(k, _)| q.is_empty() || k.to_lowercase().contains(&q))
        .take(150)
        .map(|(k, cnt)| json!({ "name": k, "uses": cnt }))
        .collect();
    Json(json!({
        "gui_files_scanned": st.kb.ui_catalog.gui_files_scanned,
        "lateral_views": views,
        "open_view_calls": calls,
        "scripted_gui_refs": st.kb.ui_catalog.scripted_gui_refs,
        "console_command_refs": st.kb.ui_catalog.console_command_refs,
        "jomini_functions": funcs,
        "input_actions": st.kb.ui_catalog.input_actions.iter().filter(|a| q.is_empty() || a.name.to_lowercase().contains(&q)).take(100).collect::<Vec<_>>()
    }))
}

#[utoipa::path(get, path = "/api/v1/knowledge/actions-catalog", responses((status = 200, body = Vec<DeclarativeActionDef>)))]
async fn list_actions_catalog(
    State(st): State<AppState>,
    Query(p): Query<ActionsCatalogParams>,
) -> Json<Vec<DeclarativeActionDef>> {
    let q = p.q.unwrap_or_default().to_lowercase();
    let limit = p.limit.unwrap_or(100).min(500);
    let items: Vec<_> = st
        .kb
        .actions_catalog
        .iter()
        .filter(|a| p.kind.as_deref().map(|k| a.kind == k).unwrap_or(true))
        .filter(|a| {
            q.is_empty()
                || a.id.to_lowercase().contains(&q)
                || a.name_zh
                    .as_deref()
                    .map(|s| s.to_lowercase().contains(&q))
                    .unwrap_or(false)
        })
        .take(limit)
        .cloned()
        .collect();
    Json(items)
}

#[utoipa::path(get, path = "/api/v1/saves", responses((status = 200, body = Vec<SaveHeaderInfo>)))]
async fn get_saves(State(st): State<AppState>) -> Json<Vec<SaveHeaderInfo>> {
    let Some(udir) = st.config.resolved_user_data_dir() else {
        return Json(Vec::new());
    };
    Json(list_saves(&udir))
}

#[utoipa::path(get, path = "/api/v1/saves/{filename}", responses((status = 200, body = SaveSummary), (status = 404)))]
async fn get_save_detail(
    State(st): State<AppState>,
    Path(filename): Path<String>,
    Query(qp): Query<SaveQueryParams>,
) -> impl IntoResponse {
    if filename.contains("..") || filename.contains('/') || filename.contains('\\') {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid filename" })));
    }
    let Some(udir) = st.config.resolved_user_data_dir() else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "user_data_dir not configured" })));
    };
    let full = udir.join("save games").join(&filename);
    if !full.exists() {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "Save not found" })));
    }
    if let Some(dot_path) = qp.path {
        return match eu5_parser::save::query_save_path(&full, &dot_path) {
            Ok(v) => (StatusCode::OK, Json(v)),
            Err(e) => (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "error": e }))),
        };
    }
    match read_save_summary(&full) {
        Ok(s) => (StatusCode::OK, Json(json!(s))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))),
    }
}

#[utoipa::path(get, path = "/api/v1/snapshots", responses((status = 200, body = Vec<SnapshotRecord>)))]
async fn get_snapshots(
    State(st): State<AppState>,
    Query(p): Query<SnapshotsParams>,
) -> impl IntoResponse {
    let limit = p.limit.unwrap_or(50).min(200);
    match st.db.list_snapshots(p.campaign_id.as_deref(), limit) {
        Ok(s) => (StatusCode::OK, Json(json!(s))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))),
    }
}

#[utoipa::path(get, path = "/api/v1/snapshots/diff", responses((status = 200, body = SnapshotDiff)))]
async fn diff_snapshots(
    State(st): State<AppState>,
    Query(p): Query<DiffParams>,
) -> impl IntoResponse {
    match st.db.diff_snapshots(&p.a, &p.b) {
        Ok(d) => (StatusCode::OK, Json(json!(d))),
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({ "error": e.to_string() }))),
    }
}

fn group_rows_into_context(query_type: &str, mut payload: Value) -> Value {
    let Some(obj) = payload.as_object_mut() else {
        return payload;
    };
    let rows = obj
        .remove("rows")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let mut by_kind: serde_json::Map<String, Value> = serde_json::Map::new();
    let key_for_kind = |k: &str| -> String {
        match k {
            "estate" => "estates".to_string(),
            "cabinet" => "cabinet".to_string(),
            "active_construction" => "active_constructions".to_string(),
            "active_war" => "active_wars".to_string(),
            "active_disaster" => "active_disasters".to_string(),
            "colonial_charter" => "colonial_charters".to_string(),
            "law" => "laws".to_string(),
            "institution" => "known_institutions".to_string(),
            "character" => "characters".to_string(),
            "location" => "locations".to_string(),
            "target_location" => "target_location".to_string(),
            "building" => "buildings".to_string(),
            "neighbor_location" => "neighbor_locations".to_string(),
            "province_sibling" => "province_siblings".to_string(),
            "market" => "markets".to_string(),
            "neighbor_country" => "neighbor_countries".to_string(),
            "subject" => "subjects".to_string(),
            "rival" => "rivals".to_string(),
            "war" => "wars".to_string(),
            "army" => "armies".to_string(),
            "navy" => "navies".to_string(),
            "international_org" => "international_orgs".to_string(),
            other => format!("{other}s"),
        }
    };

    // Pre-populate empty arrays for predictable SDK schema
    let expected: &[&str] = match query_type {
        "overview" => &["estates", "cabinet", "active_constructions", "active_wars", "active_disasters", "colonial_charters", "laws", "known_institutions", "characters"],
        "locations" => &["locations"],
        "location_detail" => &["buildings", "neighbor_locations", "province_siblings"],
        "strategic" => &["markets", "neighbor_countries", "subjects", "rivals", "wars", "armies", "navies", "international_orgs"],
        _ => &[],
    };
    for k in expected {
        by_kind.insert((*k).to_string(), json!([]));
    }

    let mut target_meta: Vec<serde_json::Map<String, Value>> = Vec::new();
    for item in rows {
        let kind = item.get("kind").and_then(|v| v.as_str()).unwrap_or("row").to_string();
        if kind == "overview_meta" {
            if let Some(m) = item.as_object() {
                for (mk, mv) in m {
                    if mk != "kind" {
                        obj.insert(mk.clone(), mv.clone());
                    }
                }
            }
            continue;
        }
        if kind == "target_location_meta" {
            if let Some(m) = item.as_object() {
                target_meta.push(m.clone());
            }
            continue;
        }
        let dest = key_for_kind(&kind);
        if dest == "target_location" {
            obj.insert("target_location".to_string(), item);
        } else {
            by_kind
                .entry(dest)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap()
                .push(item);
        }
    }
    if !target_meta.is_empty() {
        if let Some(Value::Object(t_obj)) = obj.get_mut("target_location") {
            for m in target_meta {
                for (mk, mv) in m {
                    if mk != "kind" {
                        t_obj.insert(mk, mv);
                    }
                }
            }
        }
    }
    for (k, v) in by_kind {
        obj.insert(k, v);
    }
    payload
}

pub(crate) async fn run_live_query(
    st: &AppState,
    query_type: &str,
    target: Option<String>,
    limit: Option<u32>,
) -> Result<Value, String> {
    let req = ActionRequest {
        domain: ActionDomain::Navigation,
        kind: ActionKind::LiveQuery {
            query_type: query_type.to_string(),
            target,
            limit,
        },
        intent: format!("Live read-only telemetry: {query_type}"),
        formula_refs: vec![],
        expected_delta: None,
        visualize: Some(false),
        dry_run: false,
    };
    let res = st
        .policy
        .execute_read_only_live_query(req, &st.kb)
        .await
        .map_err(|e| e.to_string())?;
    if res.status != "executed_acked" {
        return Err(format!("Live query '{query_type}' returned status '{}': {}", res.status, res.message));
    }
    let payload = res.ack_payload.unwrap_or_else(|| json!({ "ok": true }));
    Ok(group_rows_into_context(query_type, payload))
}

const IDLE_MENU_CMD_GUI: &str = "\
# Idle frontend/lobby command widget (hot-reloaded on demand via -filewatcher ONLY on menus/lobby)
types Eu5ApiFrontendCmdTypes
{
\ttype eu5_api_frontend_cmd = widget {
\t\tname = \"eu5_api_frontend_cmd_idle\"
\t\tsize = { 0 0 }
\t\talwaystransparent = yes
\t\tvisible = no
\t}
}
";

fn is_eu5_process_running() -> bool {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq eu5.exe", "/NH"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase().contains("eu5.exe"))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

fn valid_identifier(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn checked_save_stem(save: &str) -> Option<&str> {
    let stem = save.strip_suffix(".eu5").unwrap_or(save);
    // Never turn an unsupported filename into a different, possibly existing save.
    valid_identifier(stem).then_some(stem)
}

fn sanitize_tag(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .to_ascii_uppercase()
}

pub(crate) async fn dispatch_menu_cmd(st: &AppState, expr: &str) -> Result<Value, String> {
    let Some(mod_dir) = st.config.resolved_bridge_mod_dir() else {
        return Err("bridge_mod_dir not resolved".to_string());
    };
    let cmd_path = mod_dir.join("main_menu").join("gui").join("eu5_api_frontend_cmd.gui");
    if let Some(parent) = cmd_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let expr_lines: String = expr
        .split(';')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("\t\t\ton_start = \"[{s}]\"\n"))
        .collect();
    let payload = format!(
        "# One-shot frontend/lobby command via -filewatcher (auto-reset to idle)\n\
types Eu5ApiFrontendCmdTypes\n\
{{\n\
\ttype eu5_api_frontend_cmd = widget {{\n\
\t\tname = \"eu5_api_frontend_cmd_{seq}\"\n\
\t\tsize = {{ 0 0 }}\n\
\t\talwaystransparent = yes\n\
\t\tvisible = yes\n\
\t\tstate = {{\n\
\t\t\tname = exec\n\
\t\t\ttrigger_on_create = yes\n\
\t\t\tduration = 0.1\n\
\t\t\talpha = 1\n\
{expr_lines}\t\t}}\n\
\t}}\n\
}}\n"
    );
    std::fs::write(&cmd_path, payload.as_bytes()).map_err(|e| e.to_string())?;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let _ = std::fs::write(&cmd_path, IDLE_MENU_CMD_GUI.as_bytes());
    Ok(json!({ "ok": true, "dispatched": expr, "seq": seq }))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct MenuLoadReq {
    /// Existing save name, using ASCII letters, digits, underscores or hyphens, with optional .eu5.
    save: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct MenuNewGameReq {
    #[serde(default)]
    to_lobby: Option<bool>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct LobbySelectReq {
    tag: String,
    #[serde(default)]
    auto_start: Option<bool>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct GuiExecReq {
    expression: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct DialogSelectReq {
    /// Either event or message.
    target: String,
    /// Events accept default, first (alias for default), or an option key. Messages require accept or decline.
    option: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct PeaceActionReq {
    #[serde(default)]
    send: Option<bool>,
    #[serde(default)]
    force_gui: Option<bool>,
}

const IDLE_INGAME_CMD_GUI: &str = "\
# Idle in-game command widgets (hot-reloaded on demand via -filewatcher; separate from eu5_api_dispatch.gui!)
types Eu5ApiIngameCmdTypes
{
\ttype eu5_api_ingame_cmd = widget {
\t\tname = \"eu5_api_ingame_cmd_idle\"
\t\tsize = { 0 0 }
\t\talwaystransparent = yes
\t\tvisible = no
\t}
\ttype eu5_api_event_cmd = widget {
\t\tname = \"eu5_api_event_cmd_idle\"
\t\tsize = { 0 0 }
\t\talwaystransparent = yes
\t\tvisible = no
\t}
\ttype eu5_api_msg_cmd = widget {
\t\tname = \"eu5_api_msg_cmd_idle\"
\t\tsize = { 0 0 }
\t\talwaystransparent = yes
\t\tvisible = no
\t}
\ttype eu5_api_peace_cmd = widget {
\t\tname = \"eu5_api_peace_cmd_idle\"
\t\tsize = { 0 0 }
\t\talwaystransparent = yes
\t\tvisible = no
\t}
}
";

// All in-game GUI commands share one file, including the idle-only rescan.
static INGAME_GUI_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn ingame_cmd_path(st: &AppState) -> Result<std::path::PathBuf, String> {
    let dir = st.config.resolved_bridge_mod_dir().ok_or("bridge_mod_dir not resolved")?;
    Ok(dir.join("in_game").join("gui").join("eu5_api_ingame_cmd.gui"))
}

pub(crate) async fn rescan_dialogs(st: &AppState) -> Result<Value, String> {
    let _guard = INGAME_GUI_LOCK.lock().await;
    let path = ingame_cmd_path(st)?;
    let seq = chrono::Utc::now().timestamp_millis();
    let body = IDLE_INGAME_CMD_GUI
        .replace("eu5_api_event_cmd_idle", &format!("eu5_api_event_cmd_idle_{seq}"))
        .replace("eu5_api_msg_cmd_idle", &format!("eu5_api_msg_cmd_idle_{seq}"));
    // Leave the renamed widgets idle. Restoring the old names would trigger a second reload.
    std::fs::write(path, body).map_err(|e| e.to_string())?;
    tokio::time::sleep(Duration::from_millis(900)).await;
    Ok(json!({
        "ok": true,
        "status": "rescan_requested",
        "seq": seq,
        "message": "Check /api/v1/events/recent for new dialog_opened events. This request cannot confirm that no dialogs are open."
    }))
}

/// Ask open event and message windows to report again without selecting an option.
#[utoipa::path(post, path = "/api/v1/dialog/rescan", responses(
    (status = 200, description = "Rescan requested. Check /api/v1/events/recent for dialog_opened events."),
    (status = 500, description = "Could not update the bridge widget file.")
))]
async fn dialog_rescan(State(st): State<AppState>) -> impl IntoResponse {
    match rescan_dialogs(&st).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

pub(crate) async fn dispatch_ingame_gui_cmd(
    st: &AppState,
    slot_type: &str,
    expr: &str,
) -> Result<Value, String> {
    let valid_slots = [
        "eu5_api_ingame_cmd",
        "eu5_api_event_cmd",
        "eu5_api_msg_cmd",
        "eu5_api_peace_cmd",
    ];
    if !valid_slots.contains(&slot_type) {
        return Err(format!("Unknown in-game GUI slot '{slot_type}'"));
    }
    let _guard = INGAME_GUI_LOCK.lock().await;
    let cmd_path = ingame_cmd_path(st)?;
    if let Some(parent) = cmd_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let expr_lines: String = expr
        .split(';')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("\t\t\ton_start = \"[{s}]\"\n"))
        .collect();
    let mut body = String::from(
        "# One-shot in-game GUI command via -filewatcher (auto-reset to idle)\ntypes Eu5ApiIngameCmdTypes\n{\n",
    );
    for s in valid_slots {
        if s == slot_type {
            body.push_str(&format!(
                "\ttype {s} = widget {{\n\
\t\tname = \"{s}_{seq}\"\n\
\t\tsize = {{ 0 0 }}\n\
\t\talwaystransparent = yes\n\
\t\tvisible = yes\n\
\t\tstate = {{\n\
\t\t\tname = exec\n\
\t\t\ttrigger_on_create = yes\n\
\t\t\tduration = 0.1\n\
\t\t\talpha = 1\n\
{expr_lines}\t\t}}\n\
\t}}\n"
            ));
        } else {
            body.push_str(&format!(
                "\ttype {s} = widget {{\n\
\t\tname = \"{s}_idle\"\n\
\t\tsize = {{ 0 0 }}\n\
\t\talwaystransparent = yes\n\
\t\tvisible = no\n\
\t}}\n"
            ));
        }
    }
    body.push_str("}\n");
    std::fs::write(&cmd_path, body.as_bytes()).map_err(|e| e.to_string())?;
    tokio::time::sleep(Duration::from_millis(750)).await;
    let _ = std::fs::write(&cmd_path, IDLE_INGAME_CMD_GUI.as_bytes());
    Ok(json!({ "ok": true, "slot": slot_type, "dispatched": expr, "seq": seq }))
}

#[utoipa::path(post, path = "/api/v1/gui/exec", responses((status = 200)))]
async fn gui_exec(State(st): State<AppState>, Json(req): Json<GuiExecReq>) -> impl IntoResponse {
    let expr = req.expression.trim();
    if expr.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "empty expression" })));
    }
    match dispatch_ingame_gui_cmd(&st, "eu5_api_ingame_cmd", expr).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

pub(crate) fn dialog_command(target: &str, option: &str) -> Result<(&'static str, String), &'static str> {
    let option = option.trim();
    let normalized = option.to_ascii_lowercase();
    match (target.trim().to_ascii_lowercase().as_str(), normalized.as_str()) {
        ("event", "default" | "first") => Ok(("eu5_api_event_cmd", "EventWindow.SelectDefaultOption".into())),
        ("event", _) if option.split('.').all(valid_identifier) => {
            let key = match normalized.as_str() {
                "adm" | "dip" | "mil" => normalized.as_str(),
                _ => option,
            };
            Ok(("eu5_api_event_cmd", format!("EventWindow.AccessOptionItemWithKey('{key}').Select")))
        }
        ("event", _) => Err("invalid event option key"),
        ("message", "accept") => Ok(("eu5_api_msg_cmd", "MessagePopup.OnAccept".into())),
        ("message", "decline") => Ok(("eu5_api_msg_cmd", "MessagePopup.OnDecline".into())),
        ("message", _) => Err("message option must be 'accept' or 'decline'"),
        _ => Err("target must be 'event' or 'message'"),
    }
}

#[utoipa::path(post, path = "/api/v1/dialog/select", request_body = DialogSelectReq, responses((status = 200), (status = 400)))]
async fn dialog_select(
    State(st): State<AppState>,
    Json(req): Json<DialogSelectReq>,
) -> impl IntoResponse {
    let (slot, expr) = match dialog_command(&req.target, &req.option) {
        Ok(cmd) => cmd,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))),
    };
    match dispatch_ingame_gui_cmd(&st, slot, &expr).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(post, path = "/api/v1/peace/suggest_and_send", responses((status = 200), (status = 409)))]
async fn peace_suggest_and_send(
    State(st): State<AppState>,
    body: Option<Json<PeaceActionReq>>,
) -> impl IntoResponse {
    let req = body.map(|b| b.0);
    let force_gui = req.as_ref().and_then(|b| b.force_gui).unwrap_or(false);
    let send = req.as_ref().and_then(|b| b.send).unwrap_or(false);
    if !force_gui {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "error": "Refusing unsafe hot-reload of PeaceOfferLateralView without force_gui=true (causes C0000005 at 0x00007FF7C1B1EAA5 when the peace view is closed). Use POST /api/v1/actions with kind={\"type\":\"white_peace\",\"target\":\"<TAG>\"} instead."
            })),
        );
    }
    let expr = if send {
        "PeaceOfferLateralView.OnSuggestPeaceOffer;PeaceOfferLateralView.OnOffer"
    } else {
        "PeaceOfferLateralView.OnSuggestPeaceOffer"
    };
    match dispatch_ingame_gui_cmd(&st, "eu5_api_peace_cmd", expr).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(get, path = "/api/v1/capabilities", responses((status = 200)))]
async fn get_capabilities(State(st): State<AppState>) -> Json<Value> {
    Json(json!({
        "protocol": "jomini_zero_hotreload_v4.0",
        "wiki_domains": [
            { "id": 1, "domain": "Launcher / Main Menu / Lobby", "endpoints": ["/api/v1/game/status", "/api/v1/game/launch", "/api/v1/menu/continue", "/api/v1/menu/load", "/api/v1/menu/new_game", "/api/v1/menu/to_lobby", "/api/v1/lobby/select_country", "/api/v1/lobby/start", "/api/v1/menu/quit"] },
            { "id": 2, "domain": "Age Focus & Institutions", "actions": ["set_age_preference", "dialog/select(event, adm|dip|mil)"], "gui": "AdvancesLateralView.EmbraceInstitution" },
            { "id": 3, "domain": "Research & Advances", "actions": ["research_advance", "set_automated_system(research)"] },
            { "id": 4, "domain": "Cabinet & Characters", "actions": ["assign_cabinet", "set_automated_system(cabinet|cabinetactions|cabinetmembers)"] },
            { "id": 5, "domain": "Economy, Budget, Loans, Trade & Markets", "actions": ["take_estate_loan", "create_market", "set_automated_system(finances|credit|trade|tradepolicies|productionmethods)"], "gui": "/api/v1/gui/exec" },
            { "id": 6, "domain": "Buildings, RGO, Roads & Ranks", "actions": ["construct_building", "destroy_building", "upgrade_rgo", "construct_road", "upgrade_location_rank"] },
            { "id": 7, "domain": "Estates & Parliament", "actions": ["grant_estate_privilege", "revoke_estate_privilege", "set_automated_system(estates|parliament)"] },
            { "id": 8, "domain": "Laws, Policies, Reforms & Societal Values", "actions": ["enact_policy", "add_reform", "change_societal_value", "set_automated_system(laws|governmentreforms|bureaucracy)"] },
            { "id": 9, "domain": "Diplomacy, Rivals, Spy, CB, War & Annexation", "actions": ["add_spy_network", "add_casus_belli", "add_rival", "create_relation", "declare_war", "white_peace", "annex_country", "set_automated_system(diplomacy|rivals)"] },
            { "id": 10, "domain": "Peace Treaties", "endpoints": ["/api/v1/peace/suggest_and_send"], "actions": ["white_peace"] },
            { "id": 11, "domain": "Military, Levies & Automation", "actions": ["raise_all_levies", "set_automated_system(armybuilder|navybuilder|replacegenerals|replaceadmirals|privateers)"], "gui": "/api/v1/gui/exec" },
            { "id": 12, "domain": "Colonization & Exploration", "actions": ["create_colonial_charter", "abandon_colonial_charter", "set_automated_system(colonies|exploration)"] },
            { "id": 13, "domain": "Events, Age Events, Expeditions, Omens & MessagePopups", "actions": ["set_auto_event"], "endpoints": ["/api/v1/dialog/rescan", "/api/v1/dialog/select"] },
            { "id": 14, "domain": "Universal Escape Hatches (All 1,662 Effects & 31,038 GUI Types)", "actions": ["run_effect", "gui_function"], "endpoints": ["/api/v1/gui/exec", "/api/v1/knowledge/engine-docs/search"] }
        ],
        "engine_counts": {
            "effects": st.kb.engine_docs.status.effects_count,
            "triggers": st.kb.engine_docs.status.triggers_count,
            "scopes": st.kb.engine_docs.status.scopes_count,
            "event_targets": st.kb.engine_docs.status.event_targets_count,
            "gui_data_types": st.kb.engine_docs.status.gui_data_types_count,
            "entities": st.kb.stats.entities_count,
            "formulas": st.kb.stats.formulas_count,
            "actions_catalog": st.kb.stats.actions_catalog_count,
            "lateral_views": st.kb.stats.lateral_views_count
        },
        "native_automated_systems": [
            "armybuilder", "buildings", "bureaucracy", "cabinet", "cabinetactions",
            "cabinetmembers", "closebuildings", "colonies", "credit", "cultureacceptance",
            "destroybuildings", "destroyestatebuildings", "diplomacy", "estates",
            "expandbuildings", "expandrgo", "exploration", "finances", "governmentreforms",
            "laws", "navybuilder", "parliament", "privateers", "productionmethods",
            "religiousdoctrines", "replaceadmirals", "replacegenerals", "research",
            "rgo", "rivals", "subsidizebuildings", "trade", "tradepolicies"
        ],
        "boundaries": [
            "No direct script effect for continuous slider pixel dragging; use native set_automated_system(finances|trade|credit) or EconomyView/TaxRateSetting GUI callbacks.",
            "No direct script effect for issuing tile-by-tile army march paths; use raise_all_levies + armybuilder/objectives automation or Unit/MilitaryObjective GUI callbacks.",
            "Never invoke `change_player` inside poll_script (deadlocks EU5 1.4.10); use /api/v1/lobby/select_country instead.",
            "Never use custom `save_scope_as` names in raw run_effect (permanently caches Jomini validator spam in RAM); use `prev` or typed ActionKind variants."
        ]
    }))
}

#[utoipa::path(get, path = "/api/v1/game/status", responses((status = 200)))]
async fn get_game_status(State(st): State<AppState>) -> Json<Value> {
    Json(game_status(&st).await)
}

pub(crate) async fn game_status(st: &AppState) -> Value {
    let running = is_eu5_process_running();
    let mut err_lines = 0usize;
    let mut dbg_bytes = 0u64;
    let mut saves = Vec::new();
    if let Some(udir) = st.config.resolved_user_data_dir() {
        let ep = udir.join("logs").join("error.log");
        if let Ok(txt) = std::fs::read_to_string(&ep) {
            err_lines = txt.lines().count();
        }
        let dp = udir.join("logs").join("debug.log");
        if let Ok(meta) = std::fs::metadata(&dp) {
            dbg_bytes = meta.len();
        }
        saves = eu5_state::watcher::list_saves(&udir)
            .into_iter()
            .take(30)
            .map(|h| h.filename)
            .collect();
    }
    let overview = if running {
        tokio::time::timeout(Duration::from_millis(1600), run_live_query(st, "overview", None, None))
            .await
            .ok()
            .and_then(|r| r.ok())
    } else {
        None
    };
    let phase = if !running {
        "not_running"
    } else if overview.is_some() {
        "in_game"
    } else {
        "frontend_or_loading"
    };
    json!({
        "eu5_running": running,
        "phase": phase,
        "error_log_lines": err_lines,
        "debug_log_bytes": dbg_bytes,
        "available_saves": saves,
        "overview": overview,
    })
}

#[utoipa::path(post, path = "/api/v1/game/launch", responses((status = 200)))]
async fn launch_game() -> impl IntoResponse {
    if is_eu5_process_running() {
        return (
            StatusCode::OK,
            Json(json!({ "ok": true, "status": "already_running" })),
        );
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/IM", "CrashReporter.exe"])
            .output();
        std::thread::sleep(Duration::from_millis(500));
        let res = std::process::Command::new(r"C:\Program Files (x86)\Steam\steam.exe")
            .args(["-applaunch", "3450310", "-debug_mode", "-filewatcher"])
            .spawn();
        match res {
            Ok(_) => (
                StatusCode::OK,
                Json(json!({ "ok": true, "status": "launched_steam", "args": "-debug_mode -filewatcher" })),
            ),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            ),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "ok": false, "error": "Steam launch only supported on Windows" })),
        )
    }
}

#[utoipa::path(post, path = "/api/v1/menu/continue", responses((status = 200)))]
async fn menu_continue(State(st): State<AppState>) -> impl IntoResponse {
    match dispatch_menu_cmd(&st, "FrontEndMainView.OnContinue").await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

#[derive(Debug, Deserialize, Default, utoipa::ToSchema)]
struct MenuLoadLatestReq {
    #[serde(default)]
    match_substr: Option<String>,
    #[serde(default, alias = "match")]
    r#match: Option<String>,
}

#[utoipa::path(post, path = "/api/v1/menu/load_latest", responses((status = 200)))]
async fn menu_load_latest(
    State(st): State<AppState>,
    req: Option<Json<MenuLoadLatestReq>>,
) -> impl IntoResponse {
    let raw = req
        .and_then(|Json(r)| r.r#match.or(r.match_substr))
        .unwrap_or_default();
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let expr = if clean.is_empty() {
        "GetVariableSystem.Clear('eu5_api_load_match');GetVariableSystem.Set('eu5_api_menu_op', 'load_latest');FrontEndMainView.OnLoad".to_string()
    } else {
        format!(
            "GetVariableSystem.Set('eu5_api_load_match', '{clean}');GetVariableSystem.Set('eu5_api_menu_op', 'load_latest');FrontEndMainView.OnLoad"
        )
    };
    match dispatch_menu_cmd(&st, &expr).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(post, path = "/api/v1/menu/load", request_body = MenuLoadReq, responses((status = 200), (status = 400), (status = 404)))]
async fn menu_load(State(st): State<AppState>, Json(req): Json<MenuLoadReq>) -> impl IntoResponse {
    match load_menu_save(&st, &req.save).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err((code, e)) => (code, Json(json!({ "error": e }))),
    }
}

pub(crate) async fn load_menu_save(st: &AppState, save: &str) -> Result<Value, (StatusCode, String)> {
    let stem = checked_save_stem(save).ok_or_else(|| {
        (StatusCode::BAD_REQUEST, "invalid save name, expected [A-Za-z0-9_-]+ with optional .eu5".to_string())
    })?;
    let udir = st.config.resolved_user_data_dir().ok_or_else(|| {
        (StatusCode::INTERNAL_SERVER_ERROR, "user_data_dir not resolved".to_string())
    })?;
    let filename = format!("{stem}.eu5");
    let src = udir.join("save games").join(&filename);
    match src.symlink_metadata() {
        Ok(meta) if meta.is_file() && meta.len() > 0 => {}
        Ok(_) => return Err((StatusCode::BAD_REQUEST, format!("Invalid or empty save '{filename}'"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err((StatusCode::NOT_FOUND, format!("Save '{filename}' not found")));
        }
        Err(e) => return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
    let expr = format!("ExecuteConsoleCommand('load {stem}')");
    let mut response = dispatch_menu_cmd(st, &expr).await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    response["save"] = json!(filename);
    Ok(response)
}

#[utoipa::path(post, path = "/api/v1/menu/new_game", responses((status = 200)))]
async fn menu_new_game(
    State(st): State<AppState>,
    body: Option<Json<MenuNewGameReq>>,
) -> impl IntoResponse {
    let to_lobby = body.and_then(|b| b.to_lobby).unwrap_or(true);
    let r = dispatch_menu_cmd(&st, "FrontEndMainView.CheckPlaysetAndStartNewGame('OnSinglePlayer')").await;
    if let Err(e) = r {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e })));
    }
    if to_lobby {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        match dispatch_menu_cmd(&st, "FrontEndSinglePlayerView.ToCountrySelect").await {
            Ok(v) => return (StatusCode::OK, Json(v)),
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
        }
    }
    (StatusCode::OK, Json(r.unwrap()))
}

#[utoipa::path(post, path = "/api/v1/menu/to_lobby", responses((status = 200)))]
async fn menu_to_lobby(State(st): State<AppState>) -> impl IntoResponse {
    match dispatch_menu_cmd(&st, "FrontEndSinglePlayerView.ToCountrySelect").await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(post, path = "/api/v1/menu/quit", responses((status = 200)))]
async fn menu_quit(State(st): State<AppState>) -> impl IntoResponse {
    match dispatch_menu_cmd(&st, "FrontEndMainView.OnQuit").await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(post, path = "/api/v1/lobby/select_country", responses((status = 200)))]
async fn lobby_select_country(
    State(st): State<AppState>,
    Json(req): Json<LobbySelectReq>,
) -> impl IntoResponse {
    let tag = sanitize_tag(&req.tag);
    if tag.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid country tag" })),
        );
    }
    let expr = format!("SetLobbyCountryTag('{tag}')");
    let first = dispatch_menu_cmd(&st, &expr).await;
    if let Err(e) = first {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e })));
    }
    if req.auto_start.unwrap_or(false) {
        tokio::time::sleep(Duration::from_millis(800)).await;
        let _ = dispatch_menu_cmd(&st, "LobbyView.ControlSelected;GameLobby.Ready;StartLobbyGame").await;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "tag": tag, "auto_start": req.auto_start.unwrap_or(false) })),
    )
}

#[utoipa::path(post, path = "/api/v1/lobby/start", responses((status = 200)))]
async fn lobby_start(State(st): State<AppState>) -> impl IntoResponse {
    match dispatch_menu_cmd(&st, "LobbyView.ControlSelected;GameLobby.Ready;StartLobbyGame").await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(get, path = "/api/v1/live/overview", responses((status = 200)))]
async fn get_live_overview(State(st): State<AppState>) -> impl IntoResponse {
    match run_live_query(&st, "overview", None, None).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::GATEWAY_TIMEOUT, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(get, path = "/api/v1/live/locations", responses((status = 200)))]
async fn get_live_locations(
    State(st): State<AppState>,
    Query(p): Query<LimitParams>,
) -> impl IntoResponse {
    let limit = p.limit.unwrap_or(25).clamp(1, 100) as u32;
    match run_live_query(&st, "locations", None, Some(limit)).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::GATEWAY_TIMEOUT, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(get, path = "/api/v1/live/location/{key}", responses((status = 200)))]
async fn get_live_location_detail(
    State(st): State<AppState>,
    Path(key): Path<String>,
) -> impl IntoResponse {
    match run_live_query(&st, "location_detail", Some(key), None).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::GATEWAY_TIMEOUT, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(get, path = "/api/v1/live/strategic", responses((status = 200)))]
async fn get_live_strategic(State(st): State<AppState>) -> impl IntoResponse {
    match run_live_query(&st, "strategic", None, None).await {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::GATEWAY_TIMEOUT, Json(json!({ "error": e }))),
    }
}

#[utoipa::path(get, path = "/api/v1/live/briefing", responses((status = 200)))]
async fn get_live_briefing(
    State(st): State<AppState>,
    Query(p): Query<LimitParams>,
) -> impl IntoResponse {
    let limit = p.limit.unwrap_or(15).clamp(1, 50) as u32;
    let overview = match run_live_query(&st, "overview", None, None).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::GATEWAY_TIMEOUT, Json(json!({ "error": e, "stage": "overview" }))),
    };
    let locations = match run_live_query(&st, "locations", None, Some(limit)).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::GATEWAY_TIMEOUT, Json(json!({ "error": e, "stage": "locations" }))),
    };
    let capital_context = match run_live_query(&st, "location_detail", Some("capital".to_string()), None).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::GATEWAY_TIMEOUT, Json(json!({ "error": e, "stage": "capital_context" }))),
    };
    let strategic = match run_live_query(&st, "strategic", None, None).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::GATEWAY_TIMEOUT, Json(json!({ "error": e, "stage": "strategic" }))),
    };
    let recent_events = st.db.recent_events(15).unwrap_or_default();
    (
        StatusCode::OK,
        Json(json!({
            "overview": overview,
            "top_locations": locations,
            "capital_context": capital_context,
            "strategic": strategic,
            "recent_events": recent_events
        })),
    )
}

#[utoipa::path(get, path = "/api/v1/events/recent", responses((status = 200, body = Vec<LiveEventRecord>)))]
async fn get_recent_events(
    State(st): State<AppState>,
    Query(p): Query<LimitParams>,
) -> impl IntoResponse {
    let limit = p.limit.unwrap_or(50).min(300);
    match st.db.recent_events(limit) {
        Ok(e) => (StatusCode::OK, Json(json!(e))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))),
    }
}

#[utoipa::path(get, path = "/api/v1/policy", responses((status = 200, body = PolicyConfig)))]
async fn get_policy(State(st): State<AppState>) -> Json<PolicyConfig> {
    Json(st.policy.get_policy())
}

#[utoipa::path(put, path = "/api/v1/policy", request_body = PolicyConfig, responses((status = 200, body = PolicyConfig)))]
async fn put_policy(
    State(st): State<AppState>,
    Json(next): Json<PolicyConfig>,
) -> impl IntoResponse {
    match st.policy.set_policy(next) {
        Ok(p) => (StatusCode::OK, Json(json!(p))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))),
    }
}

#[utoipa::path(post, path = "/api/v1/actions", request_body = ActionRequest, responses((status = 200, body = ActionResponse)))]
async fn submit_action(
    State(st): State<AppState>,
    Json(req): Json<ActionRequest>,
) -> impl IntoResponse {
    match st.policy.submit_action(req, &st.kb).await {
        Ok(r) => (StatusCode::OK, Json(json!(r))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))),
    }
}

#[utoipa::path(get, path = "/api/v1/actions", responses((status = 200, body = Vec<ActionLogRecord>)))]
async fn list_action_logs(
    State(st): State<AppState>,
    Query(p): Query<LimitParams>,
) -> impl IntoResponse {
    let limit = p.limit.unwrap_or(50).min(200);
    match st.db.list_actions(p.status.as_deref(), limit) {
        Ok(rows) => (StatusCode::OK, Json(json!(rows))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))),
    }
}

#[utoipa::path(post, path = "/api/v1/actions/{id}/approve", responses((status = 200, body = ActionResponse)))]
async fn approve_action(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match st.policy.approve_action(&id).await {
        Ok(r) => (StatusCode::OK, Json(json!(r))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))),
    }
}

#[utoipa::path(post, path = "/api/v1/actions/{id}/reject", responses((status = 200, body = ActionLogRecord)))]
async fn reject_action(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match st.policy.reject_action(&id) {
        Ok(r) => (StatusCode::OK, Json(json!(r))),
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({ "error": e.to_string() }))),
    }
}

async fn mcp_http(State(st): State<AppState>, Json(msg): Json<Value>) -> impl IntoResponse {
    match mcp::handle_rpc(&st, msg).await {
        Some(resp) => (StatusCode::OK, Json(resp)),
        None => (StatusCode::ACCEPTED, Json(json!({}))),
    }
}

async fn ws_events(State(st): State<AppState>, ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, st))
}

async fn handle_ws(mut socket: WebSocket, st: AppState) {
    let mut rx = st.bus.subscribe();
    let _ = socket
        .send(Message::Text(
            json!({ "type": "hello", "version": env!("CARGO_PKG_VERSION") }).to_string(),
        ))
        .await;
    loop {
        tokio::select! {
            recv_ev = rx.recv() => {
                match recv_ev {
                    Ok(ev) => {
                        if let Ok(txt) = serde_json::to_string(&ev) {
                            if socket.send(Message::Text(txt)).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Ping(_))) => {
                        // tungstenite auto-queues the matching Pong frame in additional_send
                        if SinkExt::flush(&mut socket).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) => {
                        // tungstenite already transitioned to ClosedByPeer and queued the echoed
                        // RFC 6455 Close reply in additional_send. Flush it directly (do NOT call
                        // socket.send(Close) or socket.close(), which fail with SendAfterClosing),
                        // then drive recv() briefly so tungstenite finalizes Terminated cleanly.
                        let _ = SinkExt::flush(&mut socket).await;
                        let _ = tokio::time::timeout(Duration::from_millis(250), async {
                            while matches!(socket.recv().await, Some(Ok(_))) {}
                        })
                        .await;
                        return;
                    }
                    None | Some(Err(_)) => return,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
    let _ = socket.close().await;
}

async fn sse_events(
    State(st): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = st.bus.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(ev) => {
            let txt = serde_json::to_string(&ev).unwrap_or_default();
            Some(Ok(Event::default().data(txt)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu5_bridge::PolicyEngine;
    use eu5_core::AppConfig;
    use eu5_knowledge::KnowledgeBase;
    use eu5_state::{BridgeAckWaiter, StateDb};
    use std::fs;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn dialog_options_are_explicit_and_preserve_event_keys() {
        for option in ["default", "FIRST"] {
            let (slot, expr) = dialog_command("event", option).unwrap();
            assert_eq!(slot, "eu5_api_event_cmd");
            assert_eq!(expr, "EventWindow.SelectDefaultOption");
        }
        for key in ["adm", "dip", "mil", "flavor_FRA.1.a", "option-b", "join_war", "mercs", "gold", "coward"] {
            assert_eq!(
                dialog_command("event", key).unwrap().1,
                format!("EventWindow.AccessOptionItemWithKey('{key}').Select")
            );
        }
        assert_eq!(dialog_command("message", "accept").unwrap().1, "MessagePopup.OnAccept");
        assert_eq!(dialog_command("message", "decline").unwrap().1, "MessagePopup.OnDecline");
        for option in ["", "default", "first", "admit", "acceppt"] {
            assert!(dialog_command("message", option).is_err());
        }
        for option in ["", "a b", "x;y", "a'b", ".."] {
            assert!(dialog_command("event", option).is_err());
        }
        assert!(dialog_command("other", "accept").is_err());
    }

    fn isolated_tool_state(name: &str) -> (std::path::PathBuf, AppState) {
        let tmp = std::env::temp_dir().join(format!(
            "eu5_{name}_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir(&tmp).unwrap();
        let st = AppState::bootstrap(AppConfig {
            user_data_dir: Some(tmp.clone()),
            install_dir: Some(tmp.clone()),
            bridge_mod_dir: Some(tmp.join("mod")),
            data_dir: tmp.join("data"),
            ..AppConfig::default()
        }, false).unwrap();
        (tmp, st)
    }

    #[tokio::test]
    async fn dialog_rescan_waits_for_dispatch_and_leaves_only_two_idle_names_changed() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let op = &spec["paths"]["/api/v1/dialog/rescan"]["post"];
        assert!(op["responses"]["200"].is_object());
        assert!(op.get("requestBody").is_none());

        let (tmp, st) = isolated_tool_state("rescan");
        // The command resets its file after a delay. Without serialization that
        // reset would erase a simultaneous rescan and force a second GUI reload.
        let (cmd, scan) = tokio::join!(
            biased;
            dispatch_ingame_gui_cmd(&st, "eu5_api_ingame_cmd", "TestOnly"),
            rescan_dialogs(&st),
        );
        cmd.unwrap();
        let result = scan.unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["status"], "rescan_requested");
        let seq = result["seq"].as_i64().unwrap();
        let text = fs::read_to_string(ingame_cmd_path(&st).unwrap()).unwrap();
        for slot in ["event", "msg"] {
            assert!(text.contains(&format!("eu5_api_{slot}_cmd_idle_{seq}")));
        }
        assert_eq!(text.replace(&format!("_{seq}"), ""), IDLE_INGAME_CMD_GUI);
        drop(st);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn menu_load_uses_exact_name_and_preserves_existing_slot() {
        let (tmp, st) = isolated_tool_state("menu");
        let saves = tmp.join("save games");
        fs::create_dir(&saves).unwrap();
        let slot = saves.join("eu5_api_load_slot.eu5");
        fs::write(&slot, b"existing slot").unwrap();
        fs::write(saves.join("Test_1-2.eu5"), b"chosen save").unwrap();

        assert_eq!(checked_save_stem("Test_1-2"), Some("Test_1-2"));
        for bad in ["", ".eu5", "../Test_1-2", "Test _1-2", "Test_1-2.eu5.eu5", "x;y", "a'b"] {
            assert_eq!(load_menu_save(&st, bad).await.unwrap_err().0, StatusCode::BAD_REQUEST);
        }
        assert_eq!(load_menu_save(&st, "missing").await.unwrap_err().0, StatusCode::NOT_FOUND);
        let rpc = mcp::handle_rpc(&st, json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "eu5_menu_action", "arguments": { "op": "load", "save": "Test_1-2.eu5" } }
        })).await.unwrap();
        assert_eq!(rpc["result"]["isError"], false);
        let result: Value = serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(result["dispatched"], "ExecuteConsoleCommand('load Test_1-2')");
        assert_eq!(result["save"], "Test_1-2.eu5");
        assert_eq!(fs::read(&slot).unwrap(), b"existing slot");
        drop(st);
        fs::remove_dir_all(tmp).unwrap();
    }

    fn parse_ws_frame(raw: &[u8]) -> Option<(bool, u8, bool, Vec<u8>, usize)> {
        if raw.len() < 2 {
            return None;
        }
        let fin = (raw[0] >> 7) & 1 == 1;
        let opcode = raw[0] & 0x0F;
        let masked = (raw[1] >> 7) & 1 == 1;
        let mut plen = (raw[1] & 0x7F) as usize;
        let mut idx = 2usize;
        if plen == 126 {
            if raw.len() < idx + 2 {
                return None;
            }
            plen = u16::from_be_bytes([raw[idx], raw[idx + 1]]) as usize;
            idx += 2;
        } else if plen == 127 {
            if raw.len() < idx + 8 {
                return None;
            }
            plen = u64::from_be_bytes(raw[idx..idx + 8].try_into().ok()?) as usize;
            idx += 8;
        }
        let mask = if masked {
            if raw.len() < idx + 4 {
                return None;
            }
            let m = [raw[idx], raw[idx + 1], raw[idx + 2], raw[idx + 3]];
            idx += 4;
            Some(m)
        } else {
            None
        };
        if raw.len() < idx + plen {
            return None;
        }
        let mut payload = raw[idx..idx + plen].to_vec();
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i % 4];
            }
        }
        Some((fin, opcode, masked, payload, idx + plen))
    }

    fn build_masked_client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(6 + payload.len());
        frame.push(0x80 | opcode);
        frame.push(0x80 | (payload.len() as u8));
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        frame
    }

    #[tokio::test]
    async fn ws_rfc6455_ping_pong_and_close_handshake_on_wire() {
        let tmp = std::env::temp_dir().join(format!(
            "eu5_ws_wire_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let db = Arc::new(StateDb::open(&tmp).unwrap());
        let (bus, _) = tokio::sync::broadcast::channel::<BusEvent>(32);
        let ack_waiter = Arc::new(BridgeAckWaiter::default());
        let policy = Arc::new(PolicyEngine::new(
            &tmp,
            None,
            None,
            db.clone(),
            bus.clone(),
            ack_waiter.clone(),
        ));
        let app_state = AppState {
            config: AppConfig {
                data_dir: tmp.clone(),
                ..AppConfig::default()
            },
            kb: Arc::new(KnowledgeBase::default()),
            db,
            policy,
            bus,
            ack_waiter,
            _watcher: Arc::new(None),
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, build_router(app_state)).await;
        });

        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let upgrade_req = format!(
            "GET /ws/events HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(upgrade_req.as_bytes()).await.unwrap();

        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let hdr_end = loop {
            let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut chunk))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0, "unexpected EOF before upgrade headers");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let hdr = String::from_utf8_lossy(&buf[..hdr_end]);
        assert!(hdr.starts_with("HTTP/1.1 101"), "expected 101, got: {hdr}");
        let mut rx = buf[hdr_end..].to_vec();

        // 1. Receive hello text frame
        let (fin, op, masked, payload, used) = loop {
            if let Some(f) = parse_ws_frame(&rx) {
                break f;
            }
            let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut chunk))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            rx.extend_from_slice(&chunk[..n]);
        };
        assert!(fin && op == 0x1 && !masked);
        assert!(String::from_utf8_lossy(&payload).contains("\"hello\""));
        rx.drain(..used);

        // 2. Send masked Ping -> assert single unmasked Pong with same payload
        stream
            .write_all(&build_masked_client_frame(0x9, b"ping"))
            .await
            .unwrap();
        let (fin, op, masked, payload, used) = loop {
            if let Some(f) = parse_ws_frame(&rx) {
                break f;
            }
            let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut chunk))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            rx.extend_from_slice(&chunk[..n]);
        };
        assert!(fin && op == 0xA && !masked && payload == b"ping");
        rx.drain(..used);

        // 3. Send masked Close(1000, "bye") -> assert echoed unmasked Close(1000, "bye") + EOF
        let mut close_payload = Vec::from(1000u16.to_be_bytes());
        close_payload.extend_from_slice(b"bye");
        stream
            .write_all(&build_masked_client_frame(0x8, &close_payload))
            .await
            .unwrap();

        let eof_res = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                rx.extend_from_slice(&chunk[..n]);
            }
        })
        .await;
        assert!(eof_res.is_ok(), "server did not close TCP after RFC 6455 Close");

        let (fin, op, masked, payload, used) = parse_ws_frame(&rx)
            .expect("server sent zero bytes or incomplete frame instead of RFC 6455 Close reply");
        assert!(fin, "Close frame must have FIN=1");
        assert_eq!(op, 0x8, "expected Close opcode 0x8");
        assert!(!masked, "server Close frame must be unmasked");
        assert_eq!(&payload[..2], &1000u16.to_be_bytes());
        assert_eq!(&payload[2..], b"bye");
        assert_eq!(used, rx.len(), "no trailing unexpected bytes/duplicate Pong expected");

        srv.abort();
        let _ = fs::remove_dir_all(&tmp);
    }
}
