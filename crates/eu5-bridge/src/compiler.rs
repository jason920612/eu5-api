use eu5_core::ActionDomain;
use eu5_knowledge::KnowledgeBase;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::path::Path;
use utoipa::ToSchema;

/// Valid no-op Jomini script written back to `run/eu5_api_poll.txt` while idle so
/// EU5 never logs `console_failure: Effect is empty. Check error log` on every tick.
pub const IDLE_POLL_SCRIPT: &str = "\u{FEFF}if = { limit = { always = no } }\n";

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionKind {
    OpenView {
        view: String,
        #[serde(default)]
        params: Option<String>,
    },
    RunEffect {
        script: String,
        #[serde(default)]
        visualize_view: Option<String>,
        #[serde(default)]
        visualize_params: Option<String>,
    },
    GuiFunction {
        expression: String,
    },
    DumpEngineDocs,
    BridgePing,
    ControlTime {
        #[serde(default)]
        pause: Option<bool>,
        #[serde(default)]
        speed: Option<u8>,
    },
    SaveSnapshot {
        #[serde(default)]
        name: Option<String>,
    },
    LoadSnapshot {
        name: String,
    },
    QueryLiveState {
        #[serde(default)]
        expression_or_script: Option<String>,
    },
    LiveQuery {
        query_type: String,
        #[serde(default)]
        target: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    ConstructBuilding {
        location: String,
        building_type: String,
    },
    UpgradeRgo {
        location: String,
    },
    ConstructRoad {
        road_type: String,
        from: String,
        to: String,
    },
    UpgradeLocationRank {
        location: String,
        rank: String,
    },
    CreateColonialCharter {
        province_definition: String,
    },
    RaiseAllLevies {
        unit_type: String,
    },
    DeclareWar {
        target: String,
        #[serde(default)]
        cb: Option<String>,
    },
    CreateMarket {
        location: String,
    },
    RunMonths {
        months: u32,
    },
    SetAutoEvent {
        enabled: bool,
    },
    DestroyBuilding {
        location: String,
        building_type: String,
    },
    AssignCabinet {
        action_id: String,
        #[serde(default)]
        target_location: Option<String>,
        #[serde(default)]
        target_province_def: Option<String>,
    },
    ResearchAdvance {
        advance_id: String,
    },
    SetAgePreference {
        focus: String,
    },
    GrantEstatePrivilege {
        privilege_id: String,
    },
    RevokeEstatePrivilege {
        privilege_id: String,
    },
    EnactPolicy {
        policy_id: String,
    },
    AddReform {
        reform_id: String,
    },
    ChangeSocietalValue {
        value_type: String,
        delta: f64,
    },
    SetAutomatedSystem {
        system: String,
        activate: bool,
    },
    TakeEstateLoan {
        #[serde(default)]
        amount: Option<f64>,
        #[serde(default)]
        interest: Option<f64>,
        #[serde(default)]
        months: Option<u32>,
    },
    AddSpyNetwork {
        target: String,
        #[serde(default)]
        value: Option<f64>,
    },
    AddCasusBelli {
        target: String,
        cb: String,
    },
    AddRival {
        target: String,
    },
    CreateRelation {
        target: String,
        relation_type: String,
    },
    ArrangeRoyalMarriage {
        #[serde(default)]
        target: Option<String>,
    },
    WhitePeace {
        target: String,
    },
    AnnexCountry {
        target: String,
        #[serde(default)]
        reason: Option<String>,
    },
    AbandonColonialCharter {
        province_definition: String,
    },
    ExecuteDeclarativeAction {
        category: String,
        id: String,
        #[serde(default)]
        target_scope: Option<String>,
    },
}

impl ActionKind {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::OpenView { .. } => "open_view",
            Self::RunEffect { .. } => "run_effect",
            Self::GuiFunction { .. } => "gui_function",
            Self::DumpEngineDocs => "dump_engine_docs",
            Self::BridgePing => "bridge_ping",
            Self::ControlTime { .. } => "control_time",
            Self::SaveSnapshot { .. } => "save_snapshot",
            Self::LoadSnapshot { .. } => "load_snapshot",
            Self::QueryLiveState { .. } => "query_live_state",
            Self::LiveQuery { .. } => "live_query",
            Self::ConstructBuilding { .. } => "construct_building",
            Self::UpgradeRgo { .. } => "upgrade_rgo",
            Self::ConstructRoad { .. } => "construct_road",
            Self::UpgradeLocationRank { .. } => "upgrade_location_rank",
            Self::CreateColonialCharter { .. } => "create_colonial_charter",
            Self::RaiseAllLevies { .. } => "raise_all_levies",
            Self::DeclareWar { .. } => "declare_war",
            Self::CreateMarket { .. } => "create_market",
            Self::RunMonths { .. } => "run_months",
            Self::SetAutoEvent { .. } => "set_auto_event",
            Self::DestroyBuilding { .. } => "destroy_building",
            Self::AssignCabinet { .. } => "assign_cabinet",
            Self::ResearchAdvance { .. } => "research_advance",
            Self::SetAgePreference { .. } => "set_age_preference",
            Self::GrantEstatePrivilege { .. } => "grant_estate_privilege",
            Self::RevokeEstatePrivilege { .. } => "revoke_estate_privilege",
            Self::EnactPolicy { .. } => "enact_policy",
            Self::AddReform { .. } => "add_reform",
            Self::ChangeSocietalValue { .. } => "change_societal_value",
            Self::SetAutomatedSystem { .. } => "set_automated_system",
            Self::TakeEstateLoan { .. } => "take_estate_loan",
            Self::AddSpyNetwork { .. } => "add_spy_network",
            Self::AddCasusBelli { .. } => "add_casus_belli",
            Self::AddRival { .. } => "add_rival",
            Self::CreateRelation { .. } => "create_relation",
            Self::ArrangeRoyalMarriage { .. } => "arrange_royal_marriage",
            Self::WhitePeace { .. } => "white_peace",
            Self::AnnexCountry { .. } => "annex_country",
            Self::AbandonColonialCharter { .. } => "abandon_colonial_charter",
            Self::ExecuteDeclarativeAction { .. } => "execute_declarative_action",
        }
    }

    pub fn is_high_risk(&self) -> bool {
        match self {
            Self::LoadSnapshot { .. }
            | Self::DeclareWar { .. }
            | Self::AnnexCountry { .. }
            | Self::DestroyBuilding { .. }
            | Self::WhitePeace { .. } => true,
            Self::RunEffect { script, .. } => {
                let l = script.to_lowercase();
                l.contains("declare_war")
                    || l.contains("bankrupt")
                    || l.contains("annex")
                    || l.contains("disband")
            }
            Self::ExecuteDeclarativeAction { id, .. } => {
                let l = id.to_lowercase();
                l.contains("declare_war") || l.contains("annex") || l.contains("bankrupt")
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ActionRequest {
    pub domain: ActionDomain,
    pub kind: ActionKind,
    pub intent: String,
    #[serde(default)]
    pub formula_refs: Vec<String>,
    #[serde(default)]
    pub expected_delta: Option<JsonValue>,
    #[serde(default)]
    pub visualize: Option<bool>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CompiledPayload {
    pub req_id: String,
    /// Key emitted by EU5 in `@@EU5API_ACK.req_id` (equals `req_id` for `poll_script`, or `seq_<N>` for `poll_var_gui`).
    pub ack_key: String,
    /// Route used for dispatch: "poll_script", "poll_var_gui" (zero hot-reload, zero flags), or "gui_hot_reload".
    pub route: String,
    pub gui_expression: String,
    pub dispatch_gui_content: Option<String>,
    pub run_script_content: Option<String>,
    pub expects_ack: bool,
    pub snapshot_name: Option<String>,
    pub validation_warnings: Vec<String>,
    pub bridge_mod_installed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BridgeStatus {
    pub mod_installed: bool,
    pub mod_dir: Option<String>,
    pub run_dir_exists: bool,
    pub protocol: String,
    pub zero_mouse_hijack: bool,
    pub zero_screen_clutter: bool,
}

pub fn bridge_status(user_data_dir: Option<&Path>, bridge_mod_dir: Option<&Path>) -> BridgeStatus {
    let mod_installed = bridge_mod_dir
        .map(|d| d.join(".metadata").join("metadata.json").exists())
        .unwrap_or(false);
    let run_dir_exists = user_data_dir
        .map(|d| d.join("run").exists())
        .unwrap_or(false);
    BridgeStatus {
        mod_installed,
        mod_dir: bridge_mod_dir.map(|d| d.to_string_lossy().to_string()),
        run_dir_exists,
        protocol: "jomini_zero_hotreload_v4.0".to_string(),
        zero_mouse_hijack: true,
        zero_screen_clutter: true,
    }
}

fn sanitize_single_quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

fn sanitize_ident(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

fn snapshot_stem(name: &str) -> String {
    let stem = match name.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("eu5") => stem,
        _ => name,
    };
    sanitize_ident(stem)
}

fn build_open_view_expr(view: &str, params: Option<&str>) -> String {
    let v = sanitize_single_quoted(view);
    match params {
        Some(p) if !p.trim().is_empty() => {
            format!("OpenLateralViewWithParams('{}', '{}')", v, sanitize_single_quoted(p))
        }
        _ => format!("OpenLateralView('{}')", v),
    }
}

fn view_name_to_id(view: &str) -> (u32, Option<String>) {
    match view.to_ascii_lowercase().as_str() {
        "economy" => (1, None),
        "production" => (2, None),
        "government" => (3, None),
        "diplomacy" => (4, None),
        "military" => (5, None),
        "trade" => (6, None),
        "society" => (7, None),
        "geopolitics" => (8, None),
        "advances" => (9, None),
        "cabinet" => (10, None),
        other => (1, Some(format!("View '{other}' is not mapped in static v3.1 view table (1..10); defaulting to economy (1)."))),
    }
}

fn seq_from_req_id(req_id: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in req_id.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    (h % 999_999) + 1
}

fn wrap_idempotent_poll(req_id: &str, body: &str) -> String {
    // Reuse a SINGLE global variable (`eu5_api_last_seq`) and guard `global_var:` inside
    // `has_global_variable` so EU5 emits 0 validator warnings even on the very first call.
    let seq = seq_from_req_id(req_id);
    format!(
        "# Generated by eu5-api v3.2 (req_id={req_id}, seq={seq})\n\
if = {{\n\
\tlimit = {{ NOT = {{ has_global_variable = eu5_api_last_seq }} }}\n\
\tset_global_variable = {{ name = eu5_api_last_seq value = {seq} }}\n\
{body}\n\
}}\n\
else_if = {{\n\
\tlimit = {{ NOT = {{ global_var:eu5_api_last_seq = {seq} }} }}\n\
\tset_global_variable = {{ name = eu5_api_last_seq value = {seq} }}\n\
{body}\n\
}}\n"
    )
}

fn build_dispatch_gui(req_id: &str, one_shot_exprs: &[String]) -> String {
    let mut states = String::new();
    for (idx, expr) in one_shot_exprs.iter().enumerate() {
        let state_name = if idx == 0 {
            "eu5_api_once".to_string()
        } else {
            format!("eu5_api_step_{idx}")
        };
        let next_name = if idx + 1 < one_shot_exprs.len() {
            format!("eu5_api_step_{}", idx + 1)
        } else {
            "eu5_api_tick".to_string()
        };
        let toc = if idx == 0 {
            "\t\t\ttrigger_on_create = yes\n"
        } else {
            ""
        };
        states.push_str(&format!(
            "\t\tstate = {{\n\
\t\t\tname = {state_name}\n\
{toc}\t\t\tduration = 0.08\n\
\t\t\ton_finish = \"[{expr}]\"\n\
\t\t\tnext = {next_name}\n\
\t\t}}\n"
        ));
    }
    format!(
        "# Fallback hot-reload dispatch slot (req_id={req_id})\n\
types Eu5ApiDispatchTypes\n\
{{\n\
\ttype eu5_api_dispatch_slot = widget {{\n\
\t\tname = \"eu5_api_dispatch_{req_id}\"\n\
\t\tsize = {{ 0 0 }}\n\
\t\talwaystransparent = yes\n\
\t\tvisible = yes\n\
{states}\t\tstate = {{\n\
\t\t\tname = eu5_api_tick\n\
\t\t\tduration = 1.0\n\
\t\t\ton_finish = \"[ExecuteConsoleCommand('run eu5_api_poll.txt')]\"\n\
\t\t\tnext = eu5_api_tick\n\
\t\t}}\n\
\t}}\n\
}}\n"
    )
}

fn validate_effect_symbols(script: &str, kb: &KnowledgeBase, warnings: &mut Vec<String>) {
    if script.contains("save_scope_as") {
        warnings.push(
            "Custom `save_scope_as` in raw run_effect can permanently pollute EU5's in-RAM Jomini event-target validator! Prefer `prev` or built-in scopes.".to_string(),
        );
    }
    if !kb.engine_docs.status.script_docs_present {
        return;
    }
    for line in script.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('}') {
            continue;
        }
        if let Some((lhs, _)) = trimmed.split_once('=') {
            let sym = lhs.trim();
            if sym.is_empty()
                || matches!(
                    sym,
                    "if" | "else_if" | "else" | "limit" | "name" | "value" | "type" | "target"
                )
            {
                continue;
            }
            if !kb.engine_docs.has_effect(sym) && !kb.engine_docs.scopes.iter().any(|s| s.name == sym)
            {
                warnings.push(format!(
                    "Effect symbol '{}' was not found in loaded EU5 script_docs (effects.log).",
                    sym
                ));
            }
        }
    }
}

fn validate_gui_function(expr: &str, kb: &KnowledgeBase, warnings: &mut Vec<String>) {
    if let Some((fname, _)) = expr.split_once('(') {
        let fname = fname.trim();
        let in_scanned = kb.ui_catalog.jomini_functions.contains_key(fname);
        let in_docs = kb.engine_docs.has_gui_func(fname);
        if !in_scanned
            && !in_docs
            && (!kb.ui_catalog.jomini_functions.is_empty() || kb.engine_docs.status.data_types_present)
        {
            warnings.push(format!(
                "GUI function '{}' not found in scanned .gui files or dump_data_types.",
                fname
            ));
        }
    }
}

fn location_row_fields(scope_expr: &str) -> String {
    // Kept strictly < 750 bytes (even with CJK names) to stay well below EU5 test_log's ~1024B buffer limit.
    format!(
        "\\\"tag\\\":\\\"[{scope_expr}.GetTag]\\\",\
\\\"key\\\":\\\"[{scope_expr}.GetKey]\\\",\
\\\"name\\\":\\\"[{scope_expr}.GetNameWithNoTooltip]\\\",\
\\\"rank\\\":\\\"[{scope_expr}.GetRank.GetNameWithNoTooltip]\\\",\
\\\"province\\\":\\\"[{scope_expr}.GetProvince.GetNameWithNoTooltip]\\\",\
\\\"prov_def_tag\\\":\\\"[{scope_expr}.GetProvinceDefinition.GetTag]\\\",\
\\\"dev\\\":\\\"[{scope_expr}.GetDevelopment]\\\",\
\\\"control\\\":\\\"[{scope_expr}.GetControl]\\\",\
\\\"max_control\\\":\\\"[{scope_expr}.GetMaxControl]\\\",\
\\\"proximity\\\":\\\"[{scope_expr}.GetProximityToOwnerCapital]\\\",\
\\\"prosperity\\\":\\\"[{scope_expr}.GetProsperity]\\\",\
\\\"tax_base\\\":\\\"[{scope_expr}.GetTotalTaxBase]\\\",\
\\\"raw_material\\\":\\\"[{scope_expr}.GetRawMaterial.GetKey]\\\",\
\\\"rgo_workers\\\":\\\"[{scope_expr}.GetEffectiveRGOWorkers]\\\",\
\\\"can_upgrade_rgo\\\":\\\"[{scope_expr}.CanUpgradeRGO]\\\",\
\\\"market\\\":\\\"[{scope_expr}.GetMarket.GetNameWithNoTooltip]\\\",\
\\\"market_access\\\":\\\"[{scope_expr}.GetMarketAccess]\\\",\
\\\"fort_level\\\":\\\"[{scope_expr}.GetFortLevel]\\\",\
\\\"is_capital\\\":\\\"[{scope_expr}.IsCapital]\\\",\
\\\"pop\\\":\\\"[{scope_expr}.GetTotalPopulation]\\\",\
\\\"pop_num\\\":\\\"[{scope_expr}.GetTotalPopulationNum]\\\",\
\\\"pop_growth\\\":\\\"[{scope_expr}.GetPopGrowth]\\\""
    )
}

fn build_live_query_script(req_id: &str, query_type: &str, target: Option<&str>, limit: Option<u32>) -> (String, Vec<String>) {
    let mut warnings = Vec::new();
    let max_n = limit.unwrap_or(25).clamp(1, 100);
    let body = match query_type {
        "overview" => {
            format!(
                "\tevery_estate = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"estate\\\",\\\"name\\\":\\\"[THIS.GetEstate.GetNameWithNoTooltip]\\\",\\\"satisfaction\\\":\\\"[THIS.GetEstate.GetSatisfaction]\\\",\\\"target_satisfaction\\\":\\\"[THIS.GetEstate.GetTargetSatisfaction]\\\",\\\"monthly_satis_change\\\":\\\"[THIS.GetEstate.GetMonthlySatisfactionChange]\\\",\\\"power\\\":\\\"[THIS.GetEstate.GetRelativePower]\\\",\\\"gold\\\":\\\"[THIS.GetEstate.GetGold]\\\",\\\"last_month_tax\\\":\\\"[THIS.GetEstate.GetLastMonthsTax]\\\",\\\"taxable_income\\\":\\\"[THIS.GetEstate.GetTaxableIncome]\\\"}}}}\"\n\
\t}}\n\
\tevery_cabinet = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"cabinet\\\",\\\"character\\\":\\\"[THIS.GetCabinet.GetCharacter.GetNameWithNoTooltip]\\\",\\\"action\\\":\\\"[THIS.GetCabinet.GetAction.GetNameWithNoTooltip]\\\",\\\"progress\\\":\\\"[THIS.GetCabinet.GetActionProgress]\\\",\\\"days_left\\\":\\\"[THIS.GetCabinet.GetDaysUntilFullyImplementedInDays]\\\",\\\"skill\\\":\\\"[THIS.GetCabinet.GetEffectiveSkill]\\\"}}}}\"\n\
\t}}\n\
\tevery_owned_building = {{\n\
\t\tlimit = {{ building_levels_under_construction > 0 }}\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"active_construction\\\",\\\"location\\\":\\\"[THIS.GetBuilding.GetLocation.GetNameWithNoTooltip]\\\",\\\"location_tag\\\":\\\"[THIS.GetBuilding.GetLocation.GetTag]\\\",\\\"building\\\":\\\"[THIS.GetBuilding.GetNameWithNoTooltip]\\\",\\\"level\\\":\\\"[THIS.GetBuilding.GetLevel]\\\",\\\"under_construction\\\":\\\"[THIS.GetBuilding.GetLevelsUnderConstruction]\\\"}}}}\"\n\
\t}}\n\
\tevery_current_war = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"active_war\\\",\\\"name\\\":\\\"[THIS.GetWar.GetNameWithNoTooltip]\\\",\\\"war_score\\\":\\\"[THIS.GetWar.GetWarScore]\\\",\\\"attacker\\\":\\\"[THIS.GetWar.GetAttackerWarLeader.GetTag]\\\",\\\"defender\\\":\\\"[THIS.GetWar.GetDefenderWarLeader.GetTag]\\\"}}}}\"\n\
\t}}\n\
\tevery_active_disaster = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"active_disaster\\\",\\\"name\\\":\\\"[THIS.GetDisaster.GetNameWithNoTooltip]\\\"}}}}\"\n\
\t}}\n\
\tevery_colonial_charter = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"colonial_charter\\\",\\\"destination\\\":\\\"[THIS.GetColonialCharter.GetDestination]\\\",\\\"eta\\\":\\\"[THIS.GetColonialCharter.GetCompletionETAShort]\\\",\\\"bottleneck\\\":\\\"[THIS.GetColonialCharter.GetBottleneckLabel]\\\",\\\"migration\\\":\\\"[THIS.GetColonialCharter.GetMonthlyMigration]\\\",\\\"maintenance\\\":\\\"[THIS.GetColonialCharter.GetMonthlyMaintenance]\\\"}}}}\"\n\
\t}}\n\
\tevery_current_law = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"law\\\",\\\"name\\\":\\\"[THIS.GetLaw.GetNameWithNoTooltip]\\\"}}}}\"\n\
\t}}\n\
\tevery_known_institution = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"institution\\\",\\\"name\\\":\\\"[THIS.GetInstitution.GetNameWithNoTooltip]\\\"}}}}\"\n\
\t}}\n\
\tordered_character = {{\n\
\t\tmax = 6\n\
\t\tcheck_range_bounds = no\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"character\\\",\\\"name\\\":\\\"[THIS.GetCharacter.GetNameWithNoTooltip]\\\",\\\"age\\\":\\\"[THIS.GetCharacter.GetAgeInYears]\\\",\\\"adm\\\":\\\"[THIS.GetCharacter.GetAbility('adm')]\\\",\\\"dip\\\":\\\"[THIS.GetCharacter.GetAbility('dip')]\\\",\\\"mil\\\":\\\"[THIS.GetCharacter.GetAbility('mil')]\\\"}}}}\"\n\
\t}}\n\
\tset_local_variable = {{ name = sv_cent value = societal_value:centralization_vs_decentralization }}\n\
\tset_local_variable = {{ name = sv_aris value = societal_value:aristocracy_vs_plutocracy }}\n\
\tset_local_variable = {{ name = sv_trad value = societal_value:traditionalist_vs_innovative }}\n\
\tset_local_variable = {{ name = sv_spir value = societal_value:spiritualist_vs_humanist }}\n\
\tset_local_variable = {{ name = sv_serf value = societal_value:serfdom_vs_free_subjects }}\n\
\tset_local_variable = {{ name = sv_merc value = societal_value:mercantilism_vs_free_trade }}\n\
\tset_local_variable = {{ name = sv_bell value = societal_value:belligerent_vs_conciliatory }}\n\
\tset_local_variable = {{ name = sv_qual value = societal_value:quality_vs_quantity }}\n\
\tset_local_variable = {{ name = eu5_can_monarchy value = 0 }}\n\
\tif = {{\n\
\t\tlimit = {{ government_type = government_type:tribe at_war = no has_any_active_disaster = no is_during_bankruptcy = no societal_value:aristocracy_vs_plutocracy < -25 societal_value:centralization_vs_decentralization < 0 government_power > 80 stability > 0 NOT = {{ exists = union }} }}\n\
\t\tset_local_variable = {{ name = eu5_can_monarchy value = 1 }}\n\
\t}}\n\
\tset_local_variable = {{ name = eu5_can_iro value = 0 }}\n\
\tif = {{\n\
\t\tlimit = {{ can_form = formable_country:IRO_f }}\n\
\t\tset_local_variable = {{ name = eu5_can_iro value = 1 }}\n\
\t}}\n\
\tset_local_variable = {{ name = my_def_str value = defensive_alliance_strength }}\n\
\tset_local_variable = {{ name = my_levy_sz value = country_total_army_levy_size }}\n\
\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"overview_meta\\\",\\\"est_income\\\":\\\"[GetPlayer.GetEstimatedMonthlyIncome]\\\",\\\"est_trade_tax\\\":\\\"[GetPlayer.GetEstimatedMonthlyIncomeTradeAndTax]\\\",\\\"est_balance_trade\\\":\\\"[GetPlayer.GetEstimatedMonthlyIncomeAccountedForTradeBalance]\\\",\\\"research_active\\\":\\\"[GetPlayer.GetCurrentResearch.IsActive]\\\",\\\"research_name\\\":\\\"[GetPlayer.GetCurrentResearch.GetAdvance.GetNameWithNoTooltip]\\\",\\\"research_progress\\\":\\\"[GetPlayer.GetCurrentResearch.GetProgress]\\\",\\\"research_stored_progress\\\":\\\"[GetPlayer.GetCurrentResearch.GetStoredProgress]\\\",\\\"research_eta\\\":\\\"[GetPlayer.GetCurrentResearch.GetETA]\\\",\\\"sailors\\\":\\\"[GetPlayer.GetCurrencyValue('sailors')]\\\",\\\"max_sailors\\\":\\\"[GetPlayer.GetMaxSailorValue]\\\"}}}}\"\n\
\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"overview_meta\\\",\\\"capital_tag\\\":\\\"[GetPlayer.GetCapital.GetTag]\\\",\\\"capital_key\\\":\\\"[GetPlayer.GetCapital.GetKey]\\\",\\\"capital_name\\\":\\\"[GetPlayer.GetCapital.GetNameWithNoTooltip]\\\",\\\"capital_rank\\\":\\\"[GetPlayer.GetCapital.GetRank.GetNameWithNoTooltip]\\\",\\\"capital_dev\\\":\\\"[GetPlayer.GetCapital.GetDevelopment]\\\",\\\"capital_control\\\":\\\"[GetPlayer.GetCapital.GetControl]\\\",\\\"capital_ma\\\":\\\"[GetPlayer.GetCapital.GetMarketAccess]\\\",\\\"capital_tax_base\\\":\\\"[GetPlayer.GetCapital.GetTotalTaxBase]\\\",\\\"capital_raw\\\":\\\"[GetPlayer.GetCapital.GetRawMaterial.GetKey]\\\"}}}}\"\n\
\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"overview_meta\\\",\\\"societal_values\\\":{{\\\"centralization_vs_decentralization\\\":\\\"[SCOPE.GetLocalVariable('sv_cent').GetValue]\\\",\\\"aristocracy_vs_plutocracy\\\":\\\"[SCOPE.GetLocalVariable('sv_aris').GetValue]\\\",\\\"traditionalist_vs_innovative\\\":\\\"[SCOPE.GetLocalVariable('sv_trad').GetValue]\\\",\\\"spiritualist_vs_humanist\\\":\\\"[SCOPE.GetLocalVariable('sv_spir').GetValue]\\\",\\\"serfdom_vs_free_subjects\\\":\\\"[SCOPE.GetLocalVariable('sv_serf').GetValue]\\\",\\\"mercantilism_vs_free_trade\\\":\\\"[SCOPE.GetLocalVariable('sv_merc').GetValue]\\\",\\\"belligerent_vs_conciliatory\\\":\\\"[SCOPE.GetLocalVariable('sv_bell').GetValue]\\\",\\\"quality_vs_quantity\\\":\\\"[SCOPE.GetLocalVariable('sv_qual').GetValue]\\\"}},\\\"can_reform_monarchy\\\":\\\"[SCOPE.GetLocalVariable('eu5_can_monarchy').GetValue]\\\",\\\"can_form_iro\\\":\\\"[SCOPE.GetLocalVariable('eu5_can_iro').GetValue]\\\",\\\"my_defensive_alliance_strength\\\":\\\"[SCOPE.GetLocalVariable('my_def_str').GetValue]\\\",\\\"my_army_levy_size\\\":\\\"[SCOPE.GetLocalVariable('my_levy_sz').GetValue]\\\"}}}}\"\n\
\tif = {{\n\
\t\tlimit = {{ always = no has_local_variable = sv_cent has_local_variable = sv_aris has_local_variable = sv_trad has_local_variable = sv_spir has_local_variable = sv_serf has_local_variable = sv_merc has_local_variable = sv_bell has_local_variable = sv_qual has_local_variable = eu5_can_monarchy has_local_variable = eu5_can_iro has_local_variable = my_def_str has_local_variable = my_levy_sz }}\n\
\t}}\n\
\tif = {{\n\
\t\tlimit = {{ has_ruler = yes }}\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"overview_meta\\\",\\\"ruler\\\":\\\"[GetPlayer.GetGovernment.GetFullRulerName]\\\"}}}}\"\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"query\\\":\\\"overview\\\",\\\"tag\\\":\\\"[GetPlayer.GetTag]\\\",\\\"name\\\":\\\"[GetPlayer.GetNameWithNoTooltip]\\\",\\\"date\\\":\\\"[GetDateString]\\\",\\\"year\\\":[GetCurrentYear],\\\"is_paused\\\":\\\"[IsGamePaused]\\\",\\\"is_paused_by_game\\\":\\\"[IsGamePausedByGame]\\\",\\\"is_paused_by_player\\\":\\\"[IsGamePausedByPlayer]\\\",\\\"is_showing_dialog\\\":\\\"[IsShowingDialog]\\\",\\\"speed\\\":\\\"[GetCurrentGameSpeed]\\\",\\\"gp_rank\\\":\\\"[GetPlayer.GetGreatPowerRank]\\\",\\\"gov_type\\\":\\\"[GetPlayer.GetGovernment.GetGovernmentType.GetNameWithNoTooltip]\\\",\\\"ruler\\\":\\\"\\\",\\\"owned_locations\\\":\\\"[GetPlayer.GetOwnedLocationCount]\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"tribal_cohesion\\\":\\\"[GetPlayer.GetCurrencyValue('tribal_cohesion')]\\\",\\\"diplomats\\\":\\\"[GetPlayer.GetDiplomacy.GetNumOfDiplomats]\\\",\\\"max_diplomats\\\":\\\"[GetPlayer.GetDiplomacy.GetMaxNumOfDiplomats]\\\",\\\"income\\\":\\\"[GetPlayer.GetIncomeValue]\\\",\\\"pop\\\":\\\"[GetPlayer.GetTotalPopulationNoLink]\\\",\\\"stability\\\":\\\"[GetPlayer.GetCurrencyValue('stability')]\\\",\\\"prestige\\\":\\\"[GetPlayer.GetCurrencyValue('prestige')]\\\",\\\"legitimacy\\\":\\\"[GetPlayer.GetCurrencyValue('legitimacy')]\\\",\\\"inflation\\\":\\\"[GetPlayer.GetCurrencyValue('inflation')]\\\",\\\"war_exhaustion\\\":\\\"[GetPlayer.GetCurrencyValue('war_exhaustion')]\\\",\\\"manpower\\\":\\\"[GetPlayer.GetCurrencyValue('manpower')]\\\",\\\"max_manpower\\\":\\\"[GetPlayer.GetMaxManpowerValue]\\\",\\\"army_size\\\":\\\"[GetPlayer.GetArmySize]\\\",\\\"navy_size\\\":\\\"[GetPlayer.GetNavySizeValue]\\\",\\\"levy_power\\\":\\\"[GetPlayer.GetArmyLevyPowerValue]\\\" }}\""
            )
        }
        "locations" => {
            let fields = location_row_fields("THIS.GetLocation");
            format!(
                "\tordered_owned_location = {{\n\
\t\torder_by = development\n\
\t\tmax = {max_n}\n\
\t\tcheck_range_bounds = no\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"location\\\",{fields}}}}}\"\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"query\\\":\\\"locations\\\",\\\"tag\\\":\\\"[GetPlayer.GetTag]\\\",\\\"date\\\":\\\"[GetDateString]\\\",\\\"limit\\\":{max_n} }}\""
            )
        }
        "location_detail" => {
            let raw_target = target.unwrap_or("capital");
            let safe_target = sanitize_ident(raw_target);
            let scope_open = if safe_target.is_empty() || safe_target.eq_ignore_ascii_case("capital") {
                "capital".to_string()
            } else {
                format!("location:{safe_target}")
            };
            let loc_fields = location_row_fields("THIS.GetLocation");
            let nbr_fields = "\\\"tag\\\":\\\"[THIS.GetLocation.GetTag]\\\",\\\"key\\\":\\\"[THIS.GetLocation.GetKey]\\\",\\\"name\\\":\\\"[THIS.GetLocation.GetNameWithNoTooltip]\\\",\\\"owner_tag\\\":\\\"[THIS.GetLocation.GetOwner.GetTag]\\\",\\\"controller_tag\\\":\\\"[THIS.GetLocation.GetController.GetTag]\\\",\\\"rank\\\":\\\"[THIS.GetLocation.GetRank.GetNameWithNoTooltip]\\\",\\\"dev\\\":\\\"[THIS.GetLocation.GetDevelopment]\\\",\\\"pop\\\":\\\"[THIS.GetLocation.GetTotalPopulation]\\\",\\\"topography\\\":\\\"[THIS.GetLocation.GetTopography.GetNameWithNoTooltip]\\\",\\\"prov_def\\\":\\\"[THIS.GetLocation.GetProvinceDefinition.GetNameWithNoTooltip]\\\",\\\"prov_def_tag\\\":\\\"[THIS.GetLocation.GetProvinceDefinition.GetTag]\\\",\\\"control\\\":\\\"[THIS.GetLocation.GetControl]\\\",\\\"raw_material\\\":\\\"[THIS.GetLocation.GetRawMaterial.GetKey]\\\",\\\"fort_level\\\":\\\"[THIS.GetLocation.GetFortLevel]\\\",\\\"market_access\\\":\\\"[THIS.GetLocation.GetMarketAccess]\\\",\\\"prosperity\\\":\\\"[THIS.GetLocation.GetProsperity]\\\"";
            let sib_fields = "\\\"tag\\\":\\\"[THIS.GetLocation.GetTag]\\\",\\\"name\\\":\\\"[THIS.GetLocation.GetNameWithNoTooltip]\\\",\\\"owner_tag\\\":\\\"[THIS.GetLocation.GetOwner.GetTag]\\\",\\\"rank\\\":\\\"[THIS.GetLocation.GetRank.GetNameWithNoTooltip]\\\",\\\"dev\\\":\\\"[THIS.GetLocation.GetDevelopment]\\\",\\\"raw_material\\\":\\\"[THIS.GetLocation.GetRawMaterial.GetKey]\\\",\\\"control\\\":\\\"[THIS.GetLocation.GetControl]\\\"";
            format!(
                "\t{scope_open} = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"target_location\\\",{loc_fields}}}}}\"\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"target_location_meta\\\",\\\"area\\\":\\\"[THIS.GetLocation.GetArea.GetNameWithNoTooltip]\\\",\\\"region\\\":\\\"[THIS.GetLocation.GetRegion.GetNameWithNoTooltip]\\\",\\\"topography\\\":\\\"[THIS.GetLocation.GetTopography.GetNameWithNoTooltip]\\\",\\\"climate\\\":\\\"[THIS.GetLocation.GetClimate.GetNameWithNoTooltip]\\\",\\\"prov_def\\\":\\\"[THIS.GetLocation.GetProvinceDefinition.GetNameWithNoTooltip]\\\",\\\"province_food\\\":\\\"[THIS.GetLocation.GetProvince.GetFood]\\\",\\\"province_monthly_food\\\":\\\"[THIS.GetLocation.GetProvince.GetMonthlyFood]\\\",\\\"province_food_pct\\\":\\\"[THIS.GetLocation.GetProvince.GetFoodCapacityPercent]\\\",\\\"province_avg_control\\\":\\\"[THIS.GetLocation.GetProvince.GetAverageControl]\\\",\\\"province_avg_dev\\\":\\\"[THIS.GetLocation.GetProvince.GetAverageDevelopment]\\\",\\\"market_center_tag\\\":\\\"[THIS.GetLocation.GetMarket.GetCenterLocation.GetTag]\\\",\\\"market_traded\\\":\\\"[THIS.GetLocation.GetMarket.GetTotalValueTraded]\\\",\\\"market_prod\\\":\\\"[THIS.GetLocation.GetMarket.GetTotalProductionValue]\\\"}}}}\"\n\
\t\tevery_buildings_in_location = {{\n\
\t\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"building\\\",\\\"name\\\":\\\"[THIS.GetBuilding.GetNameWithNoTooltip]\\\",\\\"level\\\":\\\"[THIS.GetBuilding.GetLevel]\\\",\\\"max_level\\\":\\\"[THIS.GetBuilding.GetMaxLevel]\\\",\\\"under_construction\\\":\\\"[THIS.GetBuilding.GetLevelsUnderConstruction]\\\",\\\"is_under_construction\\\":\\\"[THIS.GetBuilding.IsUnderConstruction]\\\",\\\"profit\\\":\\\"[THIS.GetBuilding.GetProfit]\\\",\\\"employment\\\":\\\"[THIS.GetBuilding.CalcEmploymentPercent]\\\",\\\"upkeep\\\":\\\"[THIS.GetBuilding.GetUpkeepPerLevel]\\\"}}}}\"\n\
\t\t}}\n\
\t\tevery_neighbor_location = {{\n\
\t\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"neighbor_location\\\",{nbr_fields}}}}}\"\n\
\t\t}}\n\
\t\tprovince = {{\n\
\t\t\tevery_location_in_province = {{\n\
\t\t\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"province_sibling\\\",{sib_fields}}}}}\"\n\
\t\t\t}}\n\
\t\t}}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"query\\\":\\\"location_detail\\\",\\\"target\\\":\\\"{safe_target}\\\",\\\"tag\\\":\\\"[GetPlayer.GetTag]\\\",\\\"date\\\":\\\"[GetDateString]\\\" }}\""
            )
        }
        "strategic" => {
            format!(
                "\tevery_market_present_in_country = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"market\\\",\\\"name\\\":\\\"[THIS.GetMarket.GetNameWithNoTooltip]\\\",\\\"center_tag\\\":\\\"[THIS.GetMarket.GetCenterLocation.GetTag]\\\",\\\"center_key\\\":\\\"[THIS.GetMarket.GetCenterLocation.GetKey]\\\",\\\"total_traded\\\":\\\"[THIS.GetMarket.GetTotalValueTraded]\\\",\\\"total_prod\\\":\\\"[THIS.GetMarket.GetTotalProductionValue]\\\",\\\"merchant_cap\\\":\\\"[THIS.GetMarket.GetMerchantTotalCapacityInMarket]\\\"}}}}\"\n\
\t}}\n\
\tevery_neighbor_country = {{\n\
\t\tset_local_variable = {{ name = nb_truce value = 0 }}\n\
\t\tif = {{ limit = {{ has_truce_with = root }} set_local_variable = {{ name = nb_truce value = 1 }} }}\n\
\t\tset_local_variable = {{ name = nb_war value = 0 }}\n\
\t\tif = {{ limit = {{ is_at_war_with = root }} set_local_variable = {{ name = nb_war value = 1 }} }}\n\
\t\tset_local_variable = {{ name = nb_ally value = 0 }}\n\
\t\tif = {{ limit = {{ has_mutual_scripted_relation = {{ type = relation_type:alliance target = root }} }} set_local_variable = {{ name = nb_ally value = 1 }} }}\n\
\t\tset_local_variable = {{ name = nb_cb value = 0 }}\n\
\t\tif = {{ limit = {{ root = {{ has_casus_belli_on = prev }} }} set_local_variable = {{ name = nb_cb value = 1 }} }}\n\
\t\tset_local_variable = {{ name = nb_can_war value = 0 }}\n\
\t\tif = {{ limit = {{ root = {{ can_declare_war_on = prev }} }} set_local_variable = {{ name = nb_can_war value = 1 }} }}\n\
\t\tset_local_variable = {{ name = nb_def_str value = defensive_alliance_strength }}\n\
\t\tset_local_variable = {{ name = nb_levy_sz value = country_total_army_levy_size }}\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"neighbor_country\\\",\\\"tag\\\":\\\"[THIS.GetCountry.GetTag]\\\",\\\"name\\\":\\\"[THIS.GetCountry.GetNameWithNoTooltip]\\\",\\\"gp_rank\\\":\\\"[THIS.GetCountry.GetGreatPowerRank]\\\",\\\"owned_locations\\\":\\\"[THIS.GetCountry.GetOwnedLocationCount]\\\",\\\"pop\\\":\\\"[THIS.GetCountry.GetTotalPopulationNoLink]\\\",\\\"gold\\\":\\\"[THIS.GetCountry.GetCurrencyValue('gold')]\\\",\\\"army_size\\\":\\\"[THIS.GetCountry.GetArmySize]\\\",\\\"navy_size\\\":\\\"[THIS.GetCountry.GetNavySizeValue]\\\",\\\"levy_power\\\":\\\"[THIS.GetCountry.GetArmyLevyPowerValue]\\\",\\\"has_truce\\\":\\\"[SCOPE.GetLocalVariable('nb_truce').GetValue]\\\",\\\"at_war\\\":\\\"[SCOPE.GetLocalVariable('nb_war').GetValue]\\\",\\\"is_ally\\\":\\\"[SCOPE.GetLocalVariable('nb_ally').GetValue]\\\",\\\"we_have_cb\\\":\\\"[SCOPE.GetLocalVariable('nb_cb').GetValue]\\\",\\\"can_declare_war\\\":\\\"[SCOPE.GetLocalVariable('nb_can_war').GetValue]\\\",\\\"defensive_alliance_strength\\\":\\\"[SCOPE.GetLocalVariable('nb_def_str').GetValue]\\\",\\\"army_levy_size\\\":\\\"[SCOPE.GetLocalVariable('nb_levy_sz').GetValue]\\\"}}}}\"\n\
\t\tif = {{ limit = {{ always = no has_local_variable = nb_truce has_local_variable = nb_war has_local_variable = nb_ally has_local_variable = nb_cb has_local_variable = nb_can_war has_local_variable = nb_def_str has_local_variable = nb_levy_sz }} }}\n\
\t}}\n\
\tevery_subject = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"subject\\\",\\\"tag\\\":\\\"[THIS.GetCountry.GetTag]\\\",\\\"name\\\":\\\"[THIS.GetCountry.GetNameWithNoTooltip]\\\",\\\"pop\\\":\\\"[THIS.GetCountry.GetTotalPopulationNoLink]\\\",\\\"owned_locations\\\":\\\"[THIS.GetCountry.GetOwnedLocationCount]\\\",\\\"army_size\\\":\\\"[THIS.GetCountry.GetArmySize]\\\"}}}}\"\n\
\t}}\n\
\tevery_rival = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"rival\\\",\\\"tag\\\":\\\"[THIS.GetCountry.GetTag]\\\",\\\"name\\\":\\\"[THIS.GetCountry.GetNameWithNoTooltip]\\\",\\\"pop\\\":\\\"[THIS.GetCountry.GetTotalPopulationNoLink]\\\",\\\"army_size\\\":\\\"[THIS.GetCountry.GetArmySize]\\\",\\\"navy_size\\\":\\\"[THIS.GetCountry.GetNavySizeValue]\\\"}}}}\"\n\
\t}}\n\
\tevery_current_war = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"war\\\",\\\"name\\\":\\\"[THIS.GetWar.GetNameWithNoTooltip]\\\",\\\"start_date\\\":\\\"[THIS.GetWar.GetStartDate]\\\",\\\"war_score\\\":\\\"[THIS.GetWar.GetWarScore]\\\",\\\"attacker_leader\\\":\\\"[THIS.GetWar.GetAttackerWarLeader.GetTag]\\\",\\\"defender_leader\\\":\\\"[THIS.GetWar.GetDefenderWarLeader.GetTag]\\\",\\\"attacker_count\\\":\\\"[THIS.GetWar.GetAttackerCount]\\\",\\\"defender_count\\\":\\\"[THIS.GetWar.GetDefenderCount]\\\",\\\"attacker_losses\\\":\\\"[THIS.GetWar.GetAttackerLosses]\\\",\\\"defender_losses\\\":\\\"[THIS.GetWar.GetDefenderLosses]\\\"}}}}\"\n\
\t}}\n\
\tevery_army = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"army\\\",\\\"name\\\":\\\"[THIS.GetUnit.GetNameWithNoTooltip]\\\",\\\"location\\\":\\\"[THIS.GetUnit.GetLocation.GetNameWithNoTooltip]\\\",\\\"location_tag\\\":\\\"[THIS.GetUnit.GetLocation.GetTag]\\\",\\\"province\\\":\\\"[THIS.GetUnit.GetLocation.GetProvince.GetNameWithNoTooltip]\\\",\\\"strength\\\":\\\"[THIS.GetUnit.GetVisualStrengthShort]\\\",\\\"morale\\\":\\\"[THIS.GetUnit.GetMoralePercent]\\\"}}}}\"\n\
\t}}\n\
\tevery_navy = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"navy\\\",\\\"name\\\":\\\"[THIS.GetUnit.GetNameWithNoTooltip]\\\",\\\"location\\\":\\\"[THIS.GetUnit.GetLocation.GetNameWithNoTooltip]\\\",\\\"location_tag\\\":\\\"[THIS.GetUnit.GetLocation.GetTag]\\\",\\\"strength\\\":\\\"[THIS.GetUnit.GetVisualStrengthShort]\\\",\\\"morale\\\":\\\"[THIS.GetUnit.GetMoralePercent]\\\"}}}}\"\n\
\t}}\n\
\tevery_international_organizations_member_of = {{\n\
\t\tdebug_log = \"@@EU5API_ROW:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"item\\\":{{\\\"kind\\\":\\\"international_org\\\",\\\"name\\\":\\\"[THIS.GetInternationalOrganization.GetNameWithNoTooltip]\\\"}}}}\"\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"query\\\":\\\"strategic\\\",\\\"tag\\\":\\\"[GetPlayer.GetTag]\\\",\\\"date\\\":\\\"[GetDateString]\\\" }}\""
            )
        }
        other => {
            warnings.push(format!("Unknown live query_type '{other}'; defaulting to overview."));
            return build_live_query_script(req_id, "overview", None, None);
        }
    };
    (body, warnings)
}

pub fn compile_action(
    req_id: &str,
    req: &ActionRequest,
    visualize: bool,
    kb: &KnowledgeBase,
    mod_installed: bool,
) -> CompiledPayload {
    let mut warnings = Vec::new();
    let seq = seq_from_req_id(req_id);
    let mut ack_key = req_id.to_string();
    let mut route = "poll_script".to_string();
    let mut gui_exprs: Vec<String> = Vec::new();
    let mut run_script = None;
    let mut expects_ack = false;
    let mut snapshot_name = None;

    match &req.kind {
        ActionKind::OpenView { view, params } => {
            route = "poll_var_gui".to_string();
            ack_key = format!("seq_{seq}");
            let safe_view = sanitize_ident(view);
            let (view_id, warn) = view_name_to_id(&safe_view);
            if let Some(w) = warn {
                warnings.push(w);
            }
            if params.as_deref().map(|p| !p.trim().is_empty()).unwrap_or(false) {
                warnings.push("Static zero-flag v3.1 open_view ignores custom params to avoid dynamic flags.".to_string());
            }
            let body = format!(
                "\tset_global_variable = {{ name = eu5_api_req_id value = {seq} }}\n\
\tset_global_variable = {{ name = eu5_api_want_view_id value = {view_id} }}"
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            gui_exprs.push(build_open_view_expr(&safe_view, params.as_deref()));
            expects_ack = true;
        }
        ActionKind::RunEffect {
            script,
            visualize_view,
            visualize_params,
        } => {
            validate_effect_symbols(script, kb, &mut warnings);
            let indented = script
                .lines()
                .map(|l| format!("\t{l}"))
                .collect::<Vec<_>>()
                .join("\n");
            let mut body = indented;
            if visualize {
                if let Some(view) = visualize_view {
                    let safe_view = sanitize_ident(view);
                    let (view_id, warn) = view_name_to_id(&safe_view);
                    if let Some(w) = warn {
                        warnings.push(w);
                    }
                    body.push_str(&format!(
                        "\n\tset_global_variable = {{ name = eu5_api_req_id value = {seq} }}\n\
\tset_global_variable = {{ name = eu5_api_want_view_id value = {view_id} }}"
                    ));
                    gui_exprs.push(build_open_view_expr(&safe_view, visualize_params.as_deref()));
                    route = "poll_var_gui".to_string();
                }
            }
            let ack = format!(
                "\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"run_effect\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &format!("{body}\n{ack}")));
            expects_ack = true;
        }
        ActionKind::GuiFunction { expression } => {
            route = "gui_hot_reload".to_string();
            let trimmed = expression.trim().to_string();
            validate_gui_function(&trimmed, kb, &mut warnings);
            warnings.push(
                "Arbitrary gui_function uses fallback gui_hot_reload (requires -filewatcher/-develop). Prefer open_view/control_time/save_snapshot/load_snapshot for zero-hot-reload.".to_string(),
            );
            gui_exprs.push(trimmed);
        }
        ActionKind::DumpEngineDocs => {
            route = "poll_var_gui".to_string();
            ack_key = format!("seq_{seq}");
            let body = format!(
                "\tset_global_variable = {{ name = eu5_api_req_id value = {seq} }}\n\
\tset_global_variable = {{ name = eu5_api_want_docs value = 1 }}"
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            gui_exprs.push("ExecuteConsoleCommands('script_docs;dump_data_types')".to_string());
            expects_ack = true;
        }
        ActionKind::BridgePing => {
            route = "poll_script".to_string();
            let ack = format!(
                "\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"pong\\\":true,\\\"protocol\\\":\\\"v3.1\\\",\\\"tag\\\":\\\"[GetPlayer.GetTag]\\\",\\\"date\\\":\\\"[GetDateString]\\\",\\\"is_paused\\\":\\\"[IsGamePaused]\\\",\\\"speed\\\":\\\"[GetCurrentGameSpeed]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &ack));
            expects_ack = true;
        }
        ActionKind::ControlTime { pause, speed } => {
            route = "poll_var_gui".to_string();
            ack_key = format!("seq_{seq}");
            let mut body = format!(
                "\tset_global_variable = {{ name = eu5_api_req_id value = {seq} }}"
            );
            if let Some(spd) = speed {
                let clamped = (*spd).clamp(1, 5);
                body.push_str(&format!(
                    "\n\tset_global_variable = {{ name = eu5_api_want_speed value = {clamped} }}"
                ));
                gui_exprs.push(format!("OnSetGameSpeed('(int32){clamped}')"));
            }
            match pause {
                Some(true) => {
                    body.push_str("\n\tremove_global_variable = eu5_api_want_unpause");
                    body.push_str("\n\tset_global_variable = { name = eu5_api_want_pause value = 1 }");
                    gui_exprs.push("pause=true(idempotent)".to_string());
                }
                Some(false) => {
                    body.push_str("\n\tremove_global_variable = eu5_api_want_pause");
                    body.push_str("\n\tset_global_variable = { name = eu5_api_want_unpause value = 1 }");
                    gui_exprs.push("pause=false(idempotent)".to_string());
                }
                None if speed.is_none() => {
                    body.push_str("\n\tset_global_variable = { name = eu5_api_want_pause value = 1 }");
                    gui_exprs.push("pause=true(default)".to_string());
                }
                None => {}
            }
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::SaveSnapshot { name } => {
            route = "poll_var_gui".to_string();
            ack_key = format!("seq_{seq}");
            let safe = name
                .as_deref()
                .map(snapshot_stem)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "eu5_api_probe".to_string());
            let body = format!(
                "\tset_global_variable = {{ name = eu5_api_req_id value = {seq} }}\n\
\tset_global_variable = {{ name = eu5_api_want_save value = 1 }}"
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            gui_exprs.push("ExecuteConsoleCommand('save eu5_api_snapshot')".to_string());
            snapshot_name = Some(format!("{safe}.eu5"));
            expects_ack = true;
        }
        ActionKind::LoadSnapshot { name } => {
            route = "poll_var_gui".to_string();
            ack_key = format!("seq_{seq}");
            let safe = snapshot_stem(name);
            let body = format!(
                "\tset_global_variable = {{ name = eu5_api_req_id value = {seq} }}\n\
\tset_global_variable = {{ name = eu5_api_want_load value = 1 }}"
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            gui_exprs.push("ExecuteConsoleCommand('load eu5_api_load_slot')".to_string());
            snapshot_name = (!safe.is_empty()).then(|| format!("{safe}.eu5"));
            expects_ack = true;
        }
        ActionKind::QueryLiveState {
            expression_or_script,
        } => {
            route = "poll_script".to_string();
            let body = if let Some(custom) = expression_or_script {
                validate_effect_symbols(custom, kb, &mut warnings);
                format!(
                    "\t{custom}\n\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"query_live_state\\\"}}\""
                )
            } else {
                format!(
                    "\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"tag\\\":\\\"[GetPlayer.GetTag]\\\",\\\"name\\\":\\\"[GetPlayer.GetNameWithNoTooltip]\\\",\\\"date\\\":\\\"[GetDateString]\\\",\\\"year\\\":[GetCurrentYear],\\\"is_paused\\\":\\\"[IsGamePaused]\\\",\\\"is_paused_by_game\\\":\\\"[IsGamePausedByGame]\\\",\\\"is_paused_by_player\\\":\\\"[IsGamePausedByPlayer]\\\",\\\"is_showing_dialog\\\":\\\"[IsShowingDialog]\\\",\\\"speed\\\":\\\"[GetCurrentGameSpeed]\\\",\\\"income\\\":\\\"[GetPlayer.GetIncomeValue]\\\",\\\"pop\\\":\\\"[GetPlayer.GetTotalPopulationNoLink]\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"stability\\\":\\\"[GetPlayer.GetCurrencyValue('stability')]\\\",\\\"prestige\\\":\\\"[GetPlayer.GetCurrencyValue('prestige')]\\\",\\\"manpower\\\":\\\"[GetPlayer.GetCurrencyValue('manpower')]\\\"}}\""
                )
            };
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::LiveQuery {
            query_type,
            target,
            limit,
        } => {
            route = "poll_script".to_string();
            let (body, mut qw) = build_live_query_script(req_id, query_type, target.as_deref(), *limit);
            warnings.append(&mut qw);
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::ConstructBuilding {
            location,
            building_type,
        } => {
            route = "poll_script".to_string();
            let loc = sanitize_ident(location);
            let bt = sanitize_ident(building_type);
            if kb.get_entity("building_types", &bt).is_none() && !kb.categories.is_empty() {
                warnings.push(format!("Building type '{bt}' not found in reflected building_types."));
            }
            let body = format!(
                "\tlocation:{loc} = {{\n\
\t\tconstruct_building = {{\n\
\t\t\tbuilding_type = building_type:{bt}\n\
\t\t\tcost_multiplier = 1\n\
\t\t\tinstant = no\n\
\t\t\towner = root\n\
\t\t\tpayer = root\n\
\t\t}}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"construct_building\\\",\\\"location\\\":\\\"{loc}\\\",\\\"building_type\\\":\\\"{bt}\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::UpgradeRgo { location } => {
            route = "poll_script".to_string();
            let loc = sanitize_ident(location);
            let body = format!(
                "\tlocation:{loc} = {{\n\
\t\tconstruct_rgo_upgrade = yes\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"upgrade_rgo\\\",\\\"location\\\":\\\"{loc}\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::ConstructRoad {
            road_type,
            from,
            to,
        } => {
            route = "poll_script".to_string();
            let rt = sanitize_ident(road_type);
            let f = sanitize_ident(from);
            let t = sanitize_ident(to);
            if kb.get_entity("road_types", &rt).is_none() && !kb.categories.is_empty() {
                warnings.push(format!("Road type '{rt}' not found in reflected road_types."));
            }
            let body = format!(
                "\tconstruct_road = {{\n\
\t\troad_type = road_type:{rt}\n\
\t\tfrom = location:{f}\n\
\t\tto = location:{t}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"construct_road\\\",\\\"road_type\\\":\\\"{rt}\\\",\\\"from\\\":\\\"{f}\\\",\\\"to\\\":\\\"{t}\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::UpgradeLocationRank { location, rank } => {
            route = "poll_script".to_string();
            let loc = sanitize_ident(location);
            let rk = sanitize_ident(rank);
            let body = format!(
                "\tlocation:{loc} = {{\n\
\t\tconstruct_location_rank = location_rank:{rk}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"upgrade_location_rank\\\",\\\"location\\\":\\\"{loc}\\\",\\\"rank\\\":\\\"{rk}\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::CreateColonialCharter { province_definition } => {
            route = "poll_script".to_string();
            let pd = sanitize_ident(province_definition);
            let body = format!(
                "\tcreate_colonial_charter = {{ target = province_definition:{pd} }}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"create_colonial_charter\\\",\\\"province_definition\\\":\\\"{pd}\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::RaiseAllLevies { unit_type } => {
            route = "poll_script".to_string();
            let ut = if unit_type.eq_ignore_ascii_case("navy") { "navy" } else { "army" };
            let assist = if ut == "army" {
                "\tevery_army = { move_to_assist_on_adjacent_combat = yes }\n"
            } else {
                ""
            };
            let body = format!(
                "\traise_all_levies = {{ type = {ut} }}\n\
{assist}\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"raise_all_levies\\\",\\\"unit_type\\\":\\\"{ut}\\\",\\\"army_size\\\":\\\"[GetPlayer.GetArmySize]\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::DeclareWar { target, cb } => {
            route = "poll_script".to_string();
            let tgt = sanitize_ident(target).to_ascii_uppercase();
            let body = if let Some(cb_raw) = cb {
                let cbt = sanitize_ident(cb_raw);
                format!(
                    "\tif = {{\n\
\t\tlimit = {{ exists = c:{tgt} NOT = {{ is_at_war_with = c:{tgt} }} }}\n\
\t\tdeclare_war_with_cb = {{\n\
\t\t\ttarget = c:{tgt}\n\
\t\t\ttype = casus_belli:{cbt}\n\
\t\t\tapply_declaration_costs = yes\n\
\t\t}}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"declare_war\\\",\\\"target\\\":\\\"{tgt}\\\",\\\"cb\\\":\\\"{cbt}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
                )
            } else {
                format!(
                    "\tif = {{\n\
\t\tlimit = {{ exists = c:{tgt} NOT = {{ is_at_war_with = c:{tgt} }} }}\n\
\t\tdeclare_war = c:{tgt}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"declare_war\\\",\\\"target\\\":\\\"{tgt}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
                )
            };
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::CreateMarket { location } => {
            route = "poll_script".to_string();
            let loc = sanitize_ident(location);
            let body = format!(
                "\tcreate_market = {{\n\
\t\tbuilder = root\n\
\t\tlocation = location:{loc}\n\
\t\tprice = price:create_market\n\
\t\tinstant = no\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"create_market\\\",\\\"location\\\":\\\"{loc}\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::RunMonths { months } => {
            route = "poll_var_gui".to_string();
            ack_key = format!("seq_{seq}");
            let bucket = if *months <= 6 { 3 } else if *months <= 24 { 12 } else { 60 };
            let body = format!(
                "\tset_global_variable = {{ name = eu5_api_req_id value = {seq} }}\n\
\tset_global_variable = {{ name = eu5_api_want_run_months value = {bucket} }}"
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            gui_exprs.push(format!("ExecuteConsoleCommand('run_months {bucket}')"));
            expects_ack = true;
        }
        ActionKind::SetAutoEvent { enabled } => {
            route = "poll_script".to_string();
            let toggle = if *enabled {
                "\tset_global_variable = { name = eu5_api_auto_event value = 1 }"
            } else {
                "\tremove_global_variable = eu5_api_auto_event"
            };
            let body = format!(
                "{toggle}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"set_auto_event\\\",\\\"enabled\\\":{enabled}}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::DestroyBuilding {
            location,
            building_type,
        } => {
            route = "poll_script".to_string();
            let loc = sanitize_ident(location);
            let bt = sanitize_ident(building_type);
            let body = format!(
                "\tlocation:{loc} = {{ destroy_building = building_type:{bt} }}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"destroy_building\\\",\\\"location\\\":\\\"{loc}\\\",\\\"building_type\\\":\\\"{bt}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::AssignCabinet {
            action_id,
            target_location,
            target_province_def,
        } => {
            route = "poll_script".to_string();
            let aid = sanitize_ident(action_id);
            let target_clause = if let Some(pd) = target_province_def.as_deref().map(sanitize_ident).filter(|s| !s.is_empty()) {
                format!(" target = province_definition:{pd}")
            } else if let Some(loc) = target_location.as_deref().map(sanitize_ident).filter(|s| !s.is_empty()) {
                format!(" target = location:{loc}.province")
            } else {
                String::new()
            };
            // Uses `prev` and temporary scope — ZERO custom save_scope_as!
            let body = if aid == "appease_estate" {
                format!(
                    "\tif = {{\n\
\t\tlimit = {{ any_estate = {{ satisfaction < 0.5 }} }}\n\
\t\trandom_estate = {{\n\
\t\t\tlimit = {{ satisfaction < 0.5 }}\n\
\t\t\tsave_temporary_scope_as = eu5_api_est\n\
\t\t}}\n\
\t\trandom_character = {{\n\
\t\t\tlimit = {{ can_serve_in_cabinet_of = root }}\n\
\t\t\troot = {{\n\
\t\t\t\trandom_cabinet = {{\n\
\t\t\t\t\tlimit = {{ NOT = {{ has_cabinet_action = yes }} }}\n\
\t\t\t\t\tadd_to_cabinet = prev\n\
\t\t\t\t\tset_cabinet_action = {{ type = cabinet_action:appease_estate target = scope:eu5_api_est }}\n\
\t\t\t\t}}\n\
\t\t\t}}\n\
\t\t}}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"assign_cabinet\\\",\\\"action_id\\\":\\\"{aid}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
                )
            } else {
                format!(
                    "\trandom_character = {{\n\
\t\tlimit = {{ can_serve_in_cabinet_of = root }}\n\
\t\troot = {{\n\
\t\t\trandom_cabinet = {{\n\
\t\t\t\tlimit = {{ NOT = {{ has_cabinet_action = yes }} }}\n\
\t\t\t\tadd_to_cabinet = prev\n\
\t\t\t\tset_cabinet_action = {{ type = cabinet_action:{aid}{target_clause} }}\n\
\t\t\t}}\n\
\t\t}}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"assign_cabinet\\\",\\\"action_id\\\":\\\"{aid}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
                )
            };
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::ResearchAdvance { advance_id } => {
            route = "poll_script".to_string();
            let aid = sanitize_ident(advance_id);
            let body = format!(
                "\tresearch_advance = advance_type:{aid}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"research_advance\\\",\\\"advance_id\\\":\\\"{aid}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::SetAgePreference { focus } => {
            route = "poll_script".to_string();
            let f = match focus.trim().to_ascii_lowercase().as_str() {
                "dip" | "diplomatic" | "diplomacy" => "dip",
                "mil" | "military" => "mil",
                _ => "adm",
            };
            let body = format!(
                "\tset_age_preference = {f}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"set_age_preference\\\",\\\"focus\\\":\\\"{f}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::GrantEstatePrivilege { privilege_id } => {
            route = "poll_script".to_string();
            let pid = sanitize_ident(privilege_id);
            let body = format!(
                "\tgrant_estate_privilege = estate_privilege:{pid}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"grant_estate_privilege\\\",\\\"privilege_id\\\":\\\"{pid}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::RevokeEstatePrivilege { privilege_id } => {
            route = "poll_script".to_string();
            let pid = sanitize_ident(privilege_id);
            let body = format!(
                "\trevoke_estate_privilege = estate_privilege:{pid}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"revoke_estate_privilege\\\",\\\"privilege_id\\\":\\\"{pid}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::EnactPolicy { policy_id } => {
            route = "poll_script".to_string();
            let pid = sanitize_ident(policy_id);
            let body = format!(
                "\tadd_policy = policy:{pid}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"enact_policy\\\",\\\"policy_id\\\":\\\"{pid}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::AddReform { reform_id } => {
            route = "poll_script".to_string();
            let rid = sanitize_ident(reform_id);
            let body = format!(
                "\tadd_reform = government_reform:{rid}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"add_reform\\\",\\\"reform_id\\\":\\\"{rid}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::ChangeSocietalValue { value_type, delta } => {
            route = "poll_script".to_string();
            let vt = sanitize_ident(value_type);
            let d = delta.clamp(-100.0, 100.0);
            let body = format!(
                "\tchange_societal_value = {{ type = {vt} value = {d} }}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"change_societal_value\\\",\\\"value_type\\\":\\\"{vt}\\\",\\\"delta\\\":{d},\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::SetAutomatedSystem { system, activate } => {
            route = "poll_script".to_string();
            let sys = sanitize_ident(system).to_ascii_lowercase();
            let flag = if *activate { "yes" } else { "no" };
            let body = format!(
                "\tset_automated_system = {{ system = {sys} activate = {flag} }}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"set_automated_system\\\",\\\"system\\\":\\\"{sys}\\\",\\\"activate\\\":{activate}}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::TakeEstateLoan {
            amount,
            interest,
            months,
        } => {
            route = "poll_script".to_string();
            let amt = amount.unwrap_or(50.0).clamp(1.0, 100000.0);
            let intr = interest.unwrap_or(0.05).clamp(0.01, 0.5);
            let mo = months.unwrap_or(60).clamp(6, 240);
            let body = format!(
                "\tcreate_estate_loan = {{ amount = {amt} interest = {intr} months = {mo} }}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"take_estate_loan\\\",\\\"gold\\\":\\\"[GetPlayer.GetCurrencyValue('gold')]\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::AddSpyNetwork { target, value } => {
            route = "poll_script".to_string();
            let tgt = sanitize_ident(target).to_ascii_uppercase();
            let val = value.unwrap_or(10.0).clamp(-100.0, 100.0);
            let body = format!(
                "\tadd_spy_network = {{ target = c:{tgt} value = {val} }}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"add_spy_network\\\",\\\"target\\\":\\\"{tgt}\\\",\\\"value\\\":{val},\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::AddCasusBelli { target, cb } => {
            route = "poll_script".to_string();
            let tgt = sanitize_ident(target).to_ascii_uppercase();
            let cbt = sanitize_ident(cb);
            let body = format!(
                "\tadd_casus_belli = {{ target = c:{tgt} type = casus_belli:{cbt} }}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"add_casus_belli\\\",\\\"target\\\":\\\"{tgt}\\\",\\\"cb\\\":\\\"{cbt}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::AddRival { target } => {
            route = "poll_script".to_string();
            let tgt = sanitize_ident(target).to_ascii_uppercase();
            let body = format!(
                "\tadd_rival = c:{tgt}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"add_rival\\\",\\\"target\\\":\\\"{tgt}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::CreateRelation {
            target,
            relation_type,
        } => {
            route = "poll_script".to_string();
            let tgt = sanitize_ident(target).to_ascii_uppercase();
            let rt = sanitize_ident(relation_type);
            let body = format!(
                "\tif = {{\n\
\t\tlimit = {{ exists = c:{tgt} NOT = {{ this = c:{tgt} }} }}\n\
\t\tcreate_relation = {{ first = this second = c:{tgt} type = relation_type:{rt} }}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"create_relation\\\",\\\"target\\\":\\\"{tgt}\\\",\\\"relation_type\\\":\\\"{rt}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::ArrangeRoyalMarriage { target } => {
            route = "poll_script".to_string();
            let tgt_opt = target
                .as_deref()
                .map(|s| sanitize_ident(s).to_ascii_uppercase())
                .filter(|s| !s.is_empty() && s != "DOMESTIC");
            let body = if let Some(tgt) = tgt_opt {
                format!(
                    "\tif = {{\n\
\t\tlimit = {{ exists = c:{tgt} NOT = {{ this = c:{tgt} }} }}\n\
\t\trandom_character = {{\n\
\t\t\tlimit = {{ is_eligible_for_royal_marriage = yes is_married = no }}\n\
\t\t\tsave_temporary_scope_as = eu5_api_royal_self\n\
\t\t}}\n\
\t\tif = {{\n\
\t\t\tlimit = {{ exists = scope:eu5_api_royal_self }}\n\
\t\t\tc:{tgt} = {{\n\
\t\t\t\trandom_character = {{\n\
\t\t\t\t\tlimit = {{ is_eligible_for_royal_marriage = yes is_married = no can_marry_character = scope:eu5_api_royal_self }}\n\
\t\t\t\t\tmarry_character = scope:eu5_api_royal_self\n\
\t\t\t\t}}\n\
\t\t\t}}\n\
\t\t}}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"arrange_royal_marriage\\\",\\\"target\\\":\\\"{tgt}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
                )
            } else {
                format!(
                    "\trandom_character = {{\n\
\t\tlimit = {{ OR = {{ is_ruler = yes is_heir = yes }} is_adult = yes is_married = no }}\n\
\t\tsave_temporary_scope_as = eu5_api_royal_self\n\
\t}}\n\
\tif = {{\n\
\t\tlimit = {{ exists = scope:eu5_api_royal_self }}\n\
\t\trandom_character = {{\n\
\t\t\tlimit = {{ is_adult = yes is_married = no can_marry_character = scope:eu5_api_royal_self }}\n\
\t\t\tmarry_character = scope:eu5_api_royal_self\n\
\t\t}}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"arrange_royal_marriage\\\",\\\"target\\\":\\\"DOMESTIC\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
                )
            };
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::WhitePeace { target } => {
            route = "poll_script".to_string();
            let tgt = sanitize_ident(target).to_ascii_uppercase();
            let body = format!(
                "\tif = {{\n\
\t\tlimit = {{ exists = c:{tgt} }}\n\
\t\trandom_current_war = {{\n\
\t\t\tlimit = {{ any_war_participant = {{ this = c:{tgt} }} }}\n\
\t\t\tsave_temporary_scope_as = eu5_api_war\n\
\t\t}}\n\
\t\tif = {{\n\
\t\t\tlimit = {{ exists = scope:eu5_api_war }}\n\
\t\t\twhite_peace = scope:eu5_api_war\n\
\t\t}}\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"white_peace\\\",\\\"target\\\":\\\"{tgt}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::AnnexCountry { target, reason } => {
            route = "poll_script".to_string();
            let tgt = sanitize_ident(target).to_ascii_uppercase();
            let rsn = match reason.as_deref().unwrap_or("Diplomatic") {
                "CivilWar" => "CivilWar",
                "MilitaryConquest" => "MilitaryConquest",
                _ => "Diplomatic",
            };
            let body = format!(
                "\tannex_country = {{ country = c:{tgt} reason = {rsn} }}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"annex_country\\\",\\\"target\\\":\\\"{tgt}\\\",\\\"reason\\\":\\\"{rsn}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::AbandonColonialCharter {
            province_definition,
        } => {
            route = "poll_script".to_string();
            let pd = sanitize_ident(province_definition);
            let body = format!(
                "\tevery_colonial_charter = {{\n\
\t\tlimit = {{ colonial_charter_province_definition = province_definition:{pd} }}\n\
\t\tabandon_colonial_charter = this\n\
\t}}\n\
\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"abandon_colonial_charter\\\",\\\"province_definition\\\":\\\"{pd}\\\",\\\"date\\\":\\\"[GetDateString]\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(req_id, &body));
            expects_ack = true;
        }
        ActionKind::ExecuteDeclarativeAction {
            category,
            id,
            target_scope,
        } => {
            let exists = kb
                .actions_catalog
                .iter()
                .any(|a| a.kind == *category && a.id == *id);
            if !exists && !kb.actions_catalog.is_empty() {
                warnings.push(format!(
                    "Declarative action '{category}/{id}' not found in reflected actions_catalog."
                ));
            }
            let target_info = target_scope.clone().unwrap_or_else(|| "player".to_string());
            let ack = format!(
                "\tdebug_log = \"@@EU5API_ACK:{{\\\"req_id\\\":\\\"{req_id}\\\",\\\"ok\\\":true,\\\"kind\\\":\\\"declarative_action\\\",\\\"category\\\":\\\"{category}\\\",\\\"id\\\":\\\"{id}\\\",\\\"target\\\":\\\"{target_info}\\\"}}\""
            );
            run_script = Some(wrap_idempotent_poll(
                req_id,
                &format!("\t# Declarative action request: {category}/{id} target={target_info}\n{ack}"),
            ));
            expects_ack = true;
            warnings.push(format!(
                "Prepared validated declarative action envelope for '{category}/{id}'. Bind its exact execution effect once confirmed for your scope."
            ));
        }
    }

    let gui_expression = if gui_exprs.is_empty() {
        "run eu5_api_poll.txt".to_string()
    } else {
        gui_exprs.join(";")
    };
    let dispatch_gui_content = if route == "gui_hot_reload" {
        Some(build_dispatch_gui(req_id, &gui_exprs))
    } else {
        None
    };

fn route_sdk_logs_to_test_log(script: String) -> String {
    let mut out = String::with_capacity(script.len() + 256);
    for line in script.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("debug_log = \"@@EU5API_") {
            let indent_len = line.len() - trimmed.len();
            let indent = &line[..indent_len];
            let has_nl = rest.ends_with('\n');
            let body = rest.trim_end_matches(&['\r', '\n'][..]);
            out.push_str(indent);
            out.push_str("test_log = { name = eu5_api text = \"@@EU5API_");
            out.push_str(body);
            out.push_str(" }");
            if has_nl {
                out.push('\n');
            }
        } else {
            out.push_str(line);
        }
    }
    out
}

    let out = CompiledPayload {
        req_id: req_id.to_string(),
        ack_key,
        route,
        gui_expression,
        dispatch_gui_content,
        run_script_content: run_script.map(route_sdk_logs_to_test_log),
        expects_ack,
        snapshot_name,
        validation_warnings: warnings,
        bridge_mod_installed: mod_installed,
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_zero_hotreload_v3_and_ping_without_mouse() {
        let kb = KnowledgeBase::default();
        let req = ActionRequest {
            domain: ActionDomain::Navigation,
            kind: ActionKind::OpenView {
                view: "economy".into(),
                params: None,
            },
            intent: "Show economy panel".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: Some(true),
            dry_run: true,
        };
        let compiled = compile_action("test1", &req, true, &kb, false);
        assert_eq!(compiled.route, "poll_var_gui");
        assert!(compiled.dispatch_gui_content.is_none());
        assert!(compiled.expects_ack);
        let script = compiled.run_script_content.unwrap();
        assert!(script.contains("eu5_api_want_view_id value = 1") && !script.contains("flag:"));
        assert!(compiled.ack_key.starts_with("seq_"));

        let ping = ActionRequest {
            domain: ActionDomain::Script,
            kind: ActionKind::BridgePing,
            intent: "Handshake".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: Some(false),
            dry_run: true,
        };
        let pc = compile_action("p1", &ping, false, &kb, false);
        assert_eq!(pc.route, "poll_script");
        assert!(pc.run_script_content.unwrap().contains("@@EU5API_ACK"));
    }

    #[test]
    fn compiles_all_kinds_sanitizes_clamps_and_live_queries() {
        let mut kb = KnowledgeBase::default();
        kb.engine_docs.status.script_docs_present = true;
        kb.engine_docs.status.data_types_present = true;
        kb.ui_catalog.jomini_functions.insert("OpenLateralView".into(), 1);

        // OpenView sanitizes identifiers & sets var
        let ov = ActionRequest {
            domain: ActionDomain::Navigation,
            kind: ActionKind::OpenView {
                view: "econ'omy".into(),
                params: Some("a='b'".into()),
            },
            intent: "escape".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: Some(true),
            dry_run: true,
        };
        let c_ov = compile_action("e1", &ov, true, &kb, false);
        assert_eq!(c_ov.route, "poll_var_gui");
        let s_ov = c_ov.run_script_content.unwrap();
        assert!(s_ov.contains("eu5_api_want_view_id value = 1") && !s_ov.contains("flag:"));

        // ControlTime clamps speed 0->1 and 99->5, uses idempotent vars
        let ct0 = ActionRequest {
            domain: ActionDomain::Time,
            kind: ActionKind::ControlTime { pause: Some(true), speed: Some(0) },
            intent: "pause".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: None,
            dry_run: true,
        };
        let c_ct0 = compile_action("t0", &ct0, false, &kb, false);
        assert_eq!(c_ct0.route, "poll_var_gui");
        let s_ct0 = c_ct0.run_script_content.unwrap();
        assert!(s_ct0.contains("eu5_api_want_pause") && s_ct0.contains("value = 1"));
        assert!(c_ct0.dispatch_gui_content.is_none());

        let ct99 = ActionRequest {
            domain: ActionDomain::Time,
            kind: ActionKind::ControlTime { pause: Some(false), speed: Some(99) },
            intent: "fast".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: None,
            dry_run: true,
        };
        let s_ct99 = compile_action("t99", &ct99, false, &kb, false).run_script_content.unwrap();
        assert!(s_ct99.contains("eu5_api_want_unpause") && s_ct99.contains("value = 5"));

        // SaveSnapshot & LoadSnapshot strip path traversal characters; LoadSnapshot is high-risk
        let sv = ActionRequest {
            domain: ActionDomain::Script,
            kind: ActionKind::SaveSnapshot { name: Some("../../evil".into()) },
            intent: "snap".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: None,
            dry_run: true,
        };
        let c_sv = compile_action("s1", &sv, false, &kb, false);
        assert_eq!(c_sv.route, "poll_var_gui");
        assert_eq!(c_sv.snapshot_name.as_deref(), Some("evil.eu5"));

        let ld = ActionRequest {
            domain: ActionDomain::Script,
            kind: ActionKind::LoadSnapshot { name: "../foo;bar".into() },
            intent: "load".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: None,
            dry_run: true,
        };
        assert!(ld.kind.is_high_risk());
        let c_ld = compile_action("l1", &ld, false, &kb, false);
        assert_eq!(c_ld.route, "poll_var_gui");
        assert_eq!(c_ld.snapshot_name.as_deref(), Some("foobar.eu5"));

        // ConstructBuilding, UpgradeRgo, ConstructRoad
        let cb = compile_action(
            "b1",
            &ActionRequest {
                domain: ActionDomain::Buildings,
                kind: ActionKind::ConstructBuilding { location: "london;evil".into(), building_type: "tools_guild".into() },
                intent: "build".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let cbs = cb.run_script_content.unwrap();
        assert!(cbs.contains("location:londonevil") && cbs.contains("building_type:tools_guild") && cbs.contains("instant = no"));

        let rgo = compile_action(
            "rgo1",
            &ActionRequest {
                domain: ActionDomain::Economy,
                kind: ActionKind::UpgradeRgo { location: "bristol".into() },
                intent: "rgo".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        assert!(rgo.run_script_content.unwrap().contains("construct_rgo_upgrade = yes"));

        let rd = compile_action(
            "rd1",
            &ActionRequest {
                domain: ActionDomain::Economy,
                kind: ActionKind::ConstructRoad { road_type: "gravel_road".into(), from: "london".into(), to: "oxford".into() },
                intent: "road".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        assert!(rd.run_script_content.unwrap().contains("construct_road = {"));

        // LiveQuery presets never emit error_log
        for qt in ["overview", "locations", "location_detail", "strategic"] {
            let lq = compile_action(
                "lq1",
                &ActionRequest {
                    domain: ActionDomain::Navigation,
                    kind: ActionKind::LiveQuery { query_type: qt.into(), target: Some("london".into()), limit: Some(15) },
                    intent: qt.into(),
                    formula_refs: vec![],
                    expected_delta: None,
                    visualize: None,
                    dry_run: true,
                },
                false,
                &kb,
                false,
            );
            let s = lq.run_script_content.unwrap();
            assert!(!s.contains("error_log"), "SDK telemetry must never pollute error_log");
            assert!(s.contains("@@EU5API_ROW:") && s.contains("@@EU5API_ACK:"));
        }

        // GuiFunction keeps fallback warning
        let gf = compile_action(
            "g1",
            &ActionRequest {
                domain: ActionDomain::Navigation,
                kind: ActionKind::GuiFunction { expression: "NoSuchFunc(1)".into() },
                intent: "gf".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        assert_eq!(gf.route, "gui_hot_reload");
        assert!(gf.dispatch_gui_content.is_some());
        assert!(gf.validation_warnings.iter().any(|w| w.contains("zero-hot-reload")));

        // v4.0 typed domain actions compile cleanly with zero custom save_scope_as
        let v4_cases = vec![
            ActionKind::AssignCabinet {
                action_id: "stabilize_country".into(),
                target_location: None,
                target_province_def: None,
            },
            ActionKind::ResearchAdvance { advance_id: "written_alphabet".into() },
            ActionKind::SetAgePreference { focus: "adm".into() },
            ActionKind::GrantEstatePrivilege { privilege_id: "nobles_land_rights".into() },
            ActionKind::RevokeEstatePrivilege { privilege_id: "nobles_land_rights".into() },
            ActionKind::EnactPolicy { policy_id: "heir_same_religion".into() },
            ActionKind::AddReform { reform_id: "daimyo".into() },
            ActionKind::ChangeSocietalValue { value_type: "traditionalist_vs_innovative".into(), delta: 5.0 },
            ActionKind::SetAutomatedSystem { system: "trade".into(), activate: true },
            ActionKind::TakeEstateLoan { amount: Some(50.0), interest: Some(0.05), months: Some(60) },
            ActionKind::AddSpyNetwork { target: "gyo".into(), value: Some(10.0) },
            ActionKind::AddCasusBelli { target: "gyo".into(), cb: "cb_beaver_wars".into() },
            ActionKind::AddRival { target: "gyo".into() },
            ActionKind::CreateRelation { target: "gyo".into(), relation_type: "alliance".into() },
            ActionKind::ArrangeRoyalMarriage { target: Some("ony".into()) },
            ActionKind::ArrangeRoyalMarriage { target: None },
            ActionKind::CreateColonialCharter { province_definition: "wyoming_province".into() },
            ActionKind::AssignCabinet {
                action_id: "appease_estate".into(),
                target_location: None,
                target_province_def: None,
            },
            ActionKind::WhitePeace { target: "gyo".into() },
            ActionKind::AnnexCountry { target: "gyo".into(), reason: Some("Diplomatic".into()) },
            ActionKind::DestroyBuilding { location: "tsikahiotsisto".into(), building_type: "market_village".into() },
            ActionKind::AbandonColonialCharter { province_definition: "wyoming_province".into() },
        ];
        for (i, kind) in v4_cases.into_iter().enumerate() {
            let c = compile_action(
                &format!("v4_{i}"),
                &ActionRequest {
                    domain: ActionDomain::Script,
                    kind,
                    intent: "v4".into(),
                    formula_refs: vec![],
                    expected_delta: None,
                    visualize: None,
                    dry_run: true,
                },
                false,
                &kb,
                false,
            );
            let s = c.run_script_content.expect("v4 action must compile script");
            assert!(!s.contains("save_scope_as"), "v4 typed action must never emit save_scope_as: {s}");
            assert!(s.contains("@@EU5API_ACK:"));
        }

        // Targeted syntax regressions: colonial charter block, appease_estate guard, royal marriage
        let cc = compile_action(
            "reg_cc",
            &ActionRequest {
                domain: ActionDomain::Economy,
                kind: ActionKind::CreateColonialCharter { province_definition: "wyoming_province".into() },
                intent: "cc".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let cc_s = cc.run_script_content.unwrap();
        assert!(cc_s.contains("create_colonial_charter = { target = province_definition:wyoming_province }"), "{cc_s}");

        let ap = compile_action(
            "reg_ap",
            &ActionRequest {
                domain: ActionDomain::Economy,
                kind: ActionKind::AssignCabinet {
                    action_id: "appease_estate".into(),
                    target_location: None,
                    target_province_def: None,
                },
                intent: "ap".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let ap_s = ap.run_script_content.unwrap();
        assert!(ap_s.contains("any_estate = { satisfaction < 0.5 }"), "{ap_s}");
        assert!(ap_s.contains("save_temporary_scope_as = eu5_api_est"), "{ap_s}");
        assert!(ap_s.contains("target = scope:eu5_api_est"), "{ap_s}");
        assert!(!ap_s.contains("save_scope_as"), "{ap_s}");

        let rm = compile_action(
            "reg_rm",
            &ActionRequest {
                domain: ActionDomain::Diplomacy,
                kind: ActionKind::ArrangeRoyalMarriage { target: Some("ony".into()) },
                intent: "rm".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let rm_s = rm.run_script_content.unwrap();
        assert!(rm_s.contains("marry_character = scope:eu5_api_royal_self"), "{rm_s}");
        assert!(!rm_s.contains("save_scope_as"), "{rm_s}");

        let rm_dom = compile_action(
            "reg_rm_dom",
            &ActionRequest {
                domain: ActionDomain::Diplomacy,
                kind: ActionKind::ArrangeRoyalMarriage { target: None },
                intent: "rm_dom".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let rm_dom_s = rm_dom.run_script_content.unwrap();
        assert!(rm_dom_s.contains("marry_character = scope:eu5_api_royal_self"), "{rm_dom_s}");
        assert!(!rm_dom_s.contains("save_scope_as"), "{rm_dom_s}");

        let ov_q = compile_action(
            "reg_ov_sv",
            &ActionRequest {
                domain: ActionDomain::Script,
                kind: ActionKind::LiveQuery {
                    query_type: "overview".into(),
                    target: None,
                    limit: None,
                },
                intent: "ov".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let ov_s = ov_q.run_script_content.unwrap();
        assert!(ov_s.contains("societal_value:aristocracy_vs_plutocracy"), "{ov_s}");
        assert!(ov_s.contains("SCOPE.GetLocalVariable('sv_aris').GetValue"), "{ov_s}");
        assert!(ov_s.contains("eu5_can_monarchy"), "{ov_s}");
        assert!(ov_s.contains("has_ruler = yes"), "{ov_s}");
        assert!(ov_s.contains("GetFullRulerName"), "{ov_s}");
        assert!(ov_s.contains("\\\"ruler\\\":\\\"\\\""), "{ov_s}");
        assert!(ov_s.contains("my_def_str"), "{ov_s}");
        assert!(ov_s.contains("my_levy_sz"), "{ov_s}");
        assert!(!ov_s.contains("save_scope_as"), "{ov_s}");

        let st_q = compile_action(
            "reg_st_nbr",
            &ActionRequest {
                domain: ActionDomain::Script,
                kind: ActionKind::LiveQuery {
                    query_type: "strategic".into(),
                    target: None,
                    limit: None,
                },
                intent: "st".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let st_s = st_q.run_script_content.unwrap();
        assert!(st_s.contains("has_truce_with = root"), "{st_s}");
        assert!(st_s.contains("is_at_war_with = root"), "{st_s}");
        assert!(st_s.contains("has_casus_belli_on = prev"), "{st_s}");
        assert!(st_s.contains("can_declare_war_on = prev"), "{st_s}");
        assert!(st_s.contains("defensive_alliance_strength"), "{st_s}");
        assert!(st_s.contains("country_total_army_levy_size"), "{st_s}");
        assert!(!st_s.contains("save_scope_as"), "{st_s}");

        let dw = compile_action(
            "reg_dw",
            &ActionRequest {
                domain: ActionDomain::Military,
                kind: ActionKind::DeclareWar { target: "aco".into(), cb: Some("cb_conquest".into()) },
                intent: "dw".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let dw_s = dw.run_script_content.unwrap();
        assert!(dw_s.contains("NOT = { is_at_war_with = c:ACO }"), "{dw_s}");

        let rl = compile_action(
            "reg_rl",
            &ActionRequest {
                domain: ActionDomain::Military,
                kind: ActionKind::RaiseAllLevies { unit_type: "army".into() },
                intent: "rl".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let rl_s = rl.run_script_content.unwrap();
        assert!(rl_s.contains("move_to_assist_on_adjacent_combat = yes"), "{rl_s}");

        let wp = compile_action(
            "reg_wp",
            &ActionRequest {
                domain: ActionDomain::Military,
                kind: ActionKind::WhitePeace { target: "ony".into() },
                intent: "wp".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        let wp_s = wp.run_script_content.unwrap();
        assert!(wp_s.contains("random_current_war"), "{wp_s}");
        assert!(wp_s.contains("save_temporary_scope_as = eu5_api_war"), "{wp_s}");
        assert!(wp_s.contains("white_peace = scope:eu5_api_war"), "{wp_s}");
        assert!(!wp_s.contains("save_scope_as"), "{wp_s}");
        assert!(!wp_s.contains("white_peace = this"), "{wp_s}");

        // Raw run_effect with save_scope_as must emit safety warning
        let bad = compile_action(
            "bad_scope",
            &ActionRequest {
                domain: ActionDomain::Script,
                kind: ActionKind::RunEffect {
                    script: "random_character = { save_scope_as = c1 }".into(),
                    visualize_view: None,
                    visualize_params: None,
                },
                intent: "bad".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: true,
            },
            false,
            &kb,
            false,
        );
        assert!(bad.validation_warnings.iter().any(|w| w.contains("save_scope_as")));
    }
}
