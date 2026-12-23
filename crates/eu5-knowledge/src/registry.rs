use crate::formula::{compile_formula, FormulaDef};
use eu5_core::AppConfig;
use eu5_parser::docs::scan_engine_docs;
use eu5_parser::gui::scan_ui_catalog;
use eu5_parser::{
    parse_pdx_file, EngineDocsIndex, LocStore, ParseDiagnostic, PdxDocument, UiCatalog,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use utoipa::ToSchema;
use walkdir::WalkDir;

const ACTION_CATEGORIES: &[&str] = &[
    "generic_actions",
    "country_interactions",
    "cabinet_actions",
    "character_interactions",
    "decisions",
    "laws",
    "estate_privileges",
    "building_types",
];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DefineEntry {
    pub section: String,
    pub key: String,
    pub value: JsonValue,
    pub source_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ModifierTypeDef {
    pub id: String,
    pub name_zh: Option<String>,
    pub name_en: Option<String>,
    pub boolean: bool,
    pub percent: bool,
    pub already_percent: bool,
    pub decimals: Option<i64>,
    pub category: Option<String>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub format: Option<String>,
    pub source_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EntityRecord {
    pub id: String,
    pub category: String,
    pub layer: String,
    pub source_file: String,
    pub name_zh: Option<String>,
    pub name_en: Option<String>,
    pub desc_zh: Option<String>,
    pub desc_en: Option<String>,
    pub raw_json: JsonValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EntitySummary {
    pub id: String,
    pub category: String,
    pub name_zh: Option<String>,
    pub name_en: Option<String>,
    pub source_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CategorySummary {
    pub category: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeclarativeActionDef {
    pub kind: String,
    pub id: String,
    pub name_zh: Option<String>,
    pub name_en: Option<String>,
    pub source_file: String,
    pub player_automated_category: Option<String>,
    pub has_allow: bool,
    pub has_potential: bool,
    pub price: Option<JsonValue>,
    pub select_trigger_count: usize,
    pub select_triggers: Vec<JsonValue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct KnowledgeStats {
    pub game_version: Option<String>,
    pub install_dir: Option<String>,
    pub user_data_dir: Option<String>,
    pub common_files_parsed: usize,
    pub categories_count: usize,
    pub entities_count: usize,
    pub defines_sections: usize,
    pub defines_count: usize,
    pub modifiers_count: usize,
    pub formulas_count: usize,
    pub actions_catalog_count: usize,
    pub loc_primary_files: usize,
    pub loc_primary_keys: usize,
    pub loc_fallback_files: usize,
    pub loc_fallback_keys: usize,
    pub gui_files_scanned: usize,
    pub lateral_views_count: usize,
    pub open_view_calls_count: usize,
    pub jomini_functions_count: usize,
    pub input_actions_count: usize,
    pub parse_diagnostics_count: usize,
    pub enabled_dlcs: Vec<String>,
    pub enabled_mods: Vec<String>,
    pub load_time_ms: u128,
}

pub struct KnowledgeBase {
    pub stats: KnowledgeStats,
    pub loc: LocStore,
    pub categories: BTreeMap<String, BTreeMap<String, EntityRecord>>,
    pub defines: BTreeMap<String, BTreeMap<String, DefineEntry>>,
    pub modifiers: BTreeMap<String, ModifierTypeDef>,
    pub formulas: BTreeMap<String, FormulaDef>,
    pub actions_catalog: Vec<DeclarativeActionDef>,
    pub ui_catalog: UiCatalog,
    pub engine_docs: EngineDocsIndex,
    pub parse_diagnostics: Vec<ParseDiagnostic>,
}

impl Default for KnowledgeBase {
    fn default() -> Self {
        Self {
            stats: KnowledgeStats::default(),
            loc: LocStore::new("simp_chinese", "english"),
            categories: BTreeMap::new(),
            defines: BTreeMap::new(),
            modifiers: BTreeMap::new(),
            formulas: BTreeMap::new(),
            actions_catalog: Vec::new(),
            ui_catalog: UiCatalog::default(),
            engine_docs: EngineDocsIndex::default(),
            parse_diagnostics: Vec::new(),
        }
    }
}

struct ParsedCommonFile {
    layer: String,
    category: String,
    rel_path: String,
    doc: PdxDocument,
}

impl KnowledgeBase {
    pub fn load(config: &AppConfig) -> Self {
        let start = std::time::Instant::now();
        let mut kb = Self::default();
        kb.loc = LocStore::new(&config.primary_lang, &config.fallback_lang);

        let install_dir = config.resolved_install_dir();
        let user_data_dir = config.resolved_user_data_dir();

        kb.stats.install_dir = install_dir.as_ref().map(|p| p.to_string_lossy().to_string());
        kb.stats.user_data_dir = user_data_dir.as_ref().map(|p| p.to_string_lossy().to_string());

        if let Some(ref udir) = user_data_dir {
            kb.engine_docs = scan_engine_docs(udir);
            let (dlcs, mods) = read_playset_enabled(udir);
            kb.stats.enabled_dlcs = dlcs;
            kb.stats.enabled_mods = mods;
        }

        let Some(ref idir) = install_dir else {
            kb.stats.load_time_ms = start.elapsed().as_millis();
            return kb;
        };

        let game_dir = idir.join("game");
        kb.stats.game_version = detect_game_version(user_data_dir.as_deref(), &game_dir);

        // 1. Load localizations (primary + fallback) across all layers
        let mut loc_roots = vec![
            game_dir.join("loading_screen").join("localization"),
            game_dir.join("main_menu").join("localization"),
            game_dir.join("in_game").join("localization"),
            idir.join("jomini").join("in_game").join("localization"),
        ];
        // Enabled DLCs
        let enabled_dlc_set: HashSet<String> = kb
            .stats
            .enabled_dlcs
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        if let Ok(entries) = fs::read_dir(game_dir.join("dlc")) {
            for e in entries.filter_map(|e| e.ok()) {
                let name = e.file_name().to_string_lossy().to_lowercase();
                if enabled_dlc_set.contains(&name) {
                    for layer in ["loading_screen", "main_menu", "in_game"] {
                        loc_roots.push(e.path().join(layer).join("localization"));
                    }
                }
            }
        }
        for root in loc_roots {
            kb.loc.load_dir(&root.join(&config.primary_lang), true);
            kb.loc.load_dir(&root.join(&config.fallback_lang), false);
        }

        // 2. Collect all common/*.txt files in deterministic layer order
        let mut file_tasks: Vec<(String, String, PathBuf, PathBuf)> = Vec::new();
        for layer in ["loading_screen", "main_menu", "in_game"] {
            let common = game_dir.join(layer).join("common");
            collect_common_files(&common, &game_dir, layer, &mut file_tasks);
        }
        if let Ok(entries) = fs::read_dir(game_dir.join("dlc")) {
            for e in entries.filter_map(|e| e.ok()) {
                let name = e.file_name().to_string_lossy().to_lowercase();
                if enabled_dlc_set.contains(&name) {
                    for layer in ["loading_screen", "main_menu", "in_game"] {
                        let common = e.path().join(layer).join("common");
                        collect_common_files(&common, &game_dir, &format!("dlc:{name}/{layer}"), &mut file_tasks);
                    }
                }
            }
        }

        // 3. Parse all common/*.txt files in parallel via rayon
        let parsed: Vec<ParsedCommonFile> = file_tasks
            .par_iter()
            .filter_map(|(layer, category, full_path, base_dir)| {
                let doc = parse_pdx_file(full_path).ok()?;
                let rel_path = full_path
                    .strip_prefix(base_dir)
                    .unwrap_or(full_path)
                    .to_string_lossy()
                    .replace('\\', "/");
                Some(ParsedCommonFile {
                    layer: layer.clone(),
                    category: category.clone(),
                    rel_path,
                    doc,
                })
            })
            .collect();

        kb.stats.common_files_parsed = parsed.len();

        // 4. Populate registries in order
        for pf in parsed {
            if !pf.doc.diagnostics.is_empty() {
                kb.parse_diagnostics.extend(pf.doc.diagnostics.clone());
            }

            if pf.category == "defines" {
                for (section, _, val) in pf.doc.entries() {
                    if let Some(items) = val.as_block() {
                        let sec_map = kb.defines.entry(section.to_string()).or_default();
                        for it in items {
                            if let eu5_parser::NodeItem::Entry { key, value, .. } = it {
                                sec_map.insert(
                                    key.clone(),
                                    DefineEntry {
                                        section: section.to_string(),
                                        key: key.clone(),
                                        value: value.to_json_resolved(&pf.doc.constants),
                                        source_file: pf.rel_path.clone(),
                                    },
                                );
                            }
                        }
                    }
                }
                continue;
            }

            if pf.category == "modifier_type_definitions" {
                for (id, _, val) in pf.doc.entries() {
                    let gd = val.get_first("game_data");
                    kb.modifiers.insert(
                        id.to_string(),
                        ModifierTypeDef {
                            id: id.to_string(),
                            name_zh: kb.loc.get_clean_zh(id),
                            name_en: kb.loc.get_clean_en(id),
                            boolean: val.get_first("boolean").and_then(|v| v.as_bool()).unwrap_or(false),
                            percent: val.get_first("percent").and_then(|v| v.as_bool()).unwrap_or(false),
                            already_percent: val
                                .get_first("already_percent")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            decimals: val.get_first("decimals").and_then(|v| v.as_i64()),
                            category: gd
                                .and_then(|g| g.get_first("category"))
                                .and_then(|v| v.as_text())
                                .map(|s| s.to_string()),
                            min: gd.and_then(|g| g.get_first("min")).and_then(|v| v.as_f64()),
                            max: gd.and_then(|g| g.get_first("max")).and_then(|v| v.as_f64()),
                            format: gd
                                .and_then(|g| g.get_first("format"))
                                .and_then(|v| v.as_text())
                                .map(|s| s.to_string()),
                            source_file: pf.rel_path.clone(),
                        },
                    );
                }
            }

            if pf.category == "script_values" {
                for (id, _, val) in pf.doc.entries() {
                    let fdef = compile_formula(id, val, &pf.rel_path, &pf.doc.constants, &kb.loc);
                    kb.formulas.insert(id.to_string(), fdef);
                }
            }

            let is_action_cat = ACTION_CATEGORIES.contains(&pf.category.as_str());
            let cat_map = kb.categories.entry(pf.category.clone()).or_default();

            for (id, _, val) in pf.doc.entries() {
                let name_zh = kb.loc.get_clean_zh(id);
                let name_en = kb.loc.get_clean_en(id);
                let desc_key = format!("{id}_desc");
                let desc_zh = kb.loc.get_clean_zh(&desc_key);
                let desc_en = kb.loc.get_clean_en(&desc_key);
                let raw_json = val.to_json_resolved(&pf.doc.constants);

                if is_action_cat {
                    let select_triggers: Vec<JsonValue> = val
                        .get_all("select_trigger")
                        .into_iter()
                        .map(|st| st.to_json_resolved(&pf.doc.constants))
                        .collect();
                    let action_def = DeclarativeActionDef {
                        kind: pf.category.clone(),
                        id: id.to_string(),
                        name_zh: name_zh.clone(),
                        name_en: name_en.clone(),
                        source_file: pf.rel_path.clone(),
                        player_automated_category: val
                            .get_first("player_automated_category")
                            .and_then(|v| v.as_text())
                            .map(|s| s.to_string()),
                        has_allow: val.get_first("allow").is_some(),
                        has_potential: val.get_first("potential").is_some()
                            || val.get_first("country_potential").is_some(),
                        price: val
                            .get_first("price")
                            .map(|v| v.to_json_resolved(&pf.doc.constants)),
                        select_trigger_count: select_triggers.len(),
                        select_triggers,
                    };
                    kb.actions_catalog.push(action_def);
                }

                cat_map.insert(
                    id.to_string(),
                    EntityRecord {
                        id: id.to_string(),
                        category: pf.category.clone(),
                        layer: pf.layer.clone(),
                        source_file: pf.rel_path.clone(),
                        name_zh,
                        name_en,
                        desc_zh,
                        desc_en,
                        raw_json,
                    },
                );
            }
        }

        // Deduplicate actions catalog keeping latest override
        let mut action_dedup: BTreeMap<(String, String), DeclarativeActionDef> = BTreeMap::new();
        for a in kb.actions_catalog.drain(..) {
            action_dedup.insert((a.kind.clone(), a.id.clone()), a);
        }
        kb.actions_catalog = action_dedup.into_values().collect();

        // 5. Scan GUI catalog & input profile
        kb.ui_catalog = scan_ui_catalog(&game_dir);

        // 6. Populate summary stats
        kb.stats.categories_count = kb.categories.len();
        kb.stats.entities_count = kb.categories.values().map(|m| m.len()).sum();
        kb.stats.defines_sections = kb.defines.len();
        kb.stats.defines_count = kb.defines.values().map(|m| m.len()).sum();
        kb.stats.modifiers_count = kb.modifiers.len();
        kb.stats.formulas_count = kb.formulas.len();
        kb.stats.actions_catalog_count = kb.actions_catalog.len();
        kb.stats.loc_primary_files = kb.loc.primary_files;
        kb.stats.loc_primary_keys = kb.loc.primary.len();
        kb.stats.loc_fallback_files = kb.loc.fallback_files;
        kb.stats.loc_fallback_keys = kb.loc.fallback.len();
        kb.stats.gui_files_scanned = kb.ui_catalog.gui_files_scanned;
        kb.stats.lateral_views_count = kb.ui_catalog.lateral_views.len();
        kb.stats.open_view_calls_count = kb.ui_catalog.open_view_calls.len();
        kb.stats.jomini_functions_count = kb.ui_catalog.jomini_functions.len();
        kb.stats.input_actions_count = kb.ui_catalog.input_actions.len();
        kb.stats.parse_diagnostics_count = kb.parse_diagnostics.len();
        kb.stats.load_time_ms = start.elapsed().as_millis();

        kb
    }

    pub fn list_categories(&self) -> Vec<CategorySummary> {
        self.categories
            .iter()
            .map(|(cat, map)| CategorySummary {
                category: cat.clone(),
                count: map.len(),
            })
            .collect()
    }

    pub fn get_entity(&self, category: &str, id: &str) -> Option<&EntityRecord> {
        self.categories.get(category)?.get(id)
    }

    pub fn search(
        &self,
        query: &str,
        category: Option<&str>,
        limit: usize,
    ) -> Vec<EntitySummary> {
        let q = query.to_lowercase();
        let mut out = Vec::new();
        let cats: Vec<(&String, &BTreeMap<String, EntityRecord>)> = match category {
            Some(c) => self
                .categories
                .get_key_value(c)
                .into_iter()
                .collect(),
            None => self.categories.iter().collect(),
        };

        for (cat, map) in cats {
            for rec in map.values() {
                if q.is_empty()
                    || rec.id.to_lowercase().contains(&q)
                    || rec
                        .name_zh
                        .as_deref()
                        .map(|s| s.to_lowercase().contains(&q))
                        .unwrap_or(false)
                    || rec
                        .name_en
                        .as_deref()
                        .map(|s| s.to_lowercase().contains(&q))
                        .unwrap_or(false)
                {
                    out.push(EntitySummary {
                        id: rec.id.clone(),
                        category: cat.clone(),
                        name_zh: rec.name_zh.clone(),
                        name_en: rec.name_en.clone(),
                        source_file: rec.source_file.clone(),
                    });
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
        out
    }

    pub fn query_defines(
        &self,
        section: Option<&str>,
        query: Option<&str>,
        limit: usize,
    ) -> Vec<&DefineEntry> {
        let q = query.map(|s| s.to_lowercase());
        let mut out = Vec::new();
        for (sec, map) in &self.defines {
            if let Some(s) = section {
                if !sec.eq_ignore_ascii_case(s) {
                    continue;
                }
            }
            for entry in map.values() {
                if let Some(ref ql) = q {
                    if !entry.key.to_lowercase().contains(ql)
                        && !sec.to_lowercase().contains(ql)
                    {
                        continue;
                    }
                }
                out.push(entry);
                if out.len() >= limit {
                    return out;
                }
            }
        }
        out
    }

    pub fn resolve_define_f64(&self, define_ref: &str) -> Option<f64> {
        let bare = define_ref.strip_prefix("define:").unwrap_or(define_ref);
        let (sec, key) = bare.split_once('|')?;
        let entry = self.defines.get(sec)?.get(key)?;
        match &entry.value {
            JsonValue::Number(n) => n.as_f64(),
            JsonValue::String(s) => s.parse::<f64>().ok(),
            _ => None,
        }
    }
}

fn collect_common_files(
    common_dir: &Path,
    base_dir: &Path,
    layer: &str,
    out: &mut Vec<(String, String, PathBuf, PathBuf)>,
) {
    if !common_dir.exists() {
        return;
    }
    for entry in WalkDir::new(common_dir).into_iter().filter_map(|e| e.ok()) {
        let p = entry.path();
        if !p.is_file() || p.extension().and_then(|s| s.to_str()) != Some("txt") {
            continue;
        }
        let Ok(rel) = p.strip_prefix(common_dir) else {
            continue;
        };
        let Some(first_comp) = rel.components().next() else {
            continue;
        };
        let category = first_comp.as_os_str().to_string_lossy().to_string();
        out.push((layer.to_string(), category, p.to_path_buf(), base_dir.to_path_buf()));
    }
}

fn read_playset_enabled(user_data_dir: &Path) -> (Vec<String>, Vec<String>) {
    let Ok(raw) = fs::read_to_string(user_data_dir.join("playsets.json")) else {
        return Default::default();
    };
    let Ok(json) = serde_json::from_str::<JsonValue>(raw.trim_start_matches('\u{feff}')) else {
        return Default::default();
    };
    active_playset_enabled(&json)
}

fn enabled_mod_id(entry: &JsonValue) -> Option<&str> {
    if entry.get("isEnabled").and_then(JsonValue::as_bool) == Some(false) {
        return None;
    }
    if let Some(id) = entry.as_str().or_else(|| entry.get("id")?.as_str()) {
        if !id.trim().is_empty() {
            return Some(id.trim());
        }
    }
    // EU5 can persist a local mod as only a path with a trailing slash.
    ["path", "dir"].into_iter().find_map(|key| {
        let path = entry.get(key)?.as_str()?.trim().trim_end_matches(['/', '\\']);
        let name = path.rsplit(['/', '\\']).next()?;
        (!matches!(name, "" | "." | "..")).then_some(name)
    })
}

fn active_playset_enabled(json: &JsonValue) -> (Vec<String>, Vec<String>) {
    let mut dlcs = Vec::new();
    let mut mods = Vec::new();
    let Some(playsets) = json.get("playsets").and_then(|v| v.as_array()) else {
        return (dlcs, mods);
    };
    let Some(active) = playsets
        .iter()
        .find(|ps| ps.get("isActive").and_then(|v| v.as_bool()) == Some(true))
    else {
        return (dlcs, mods);
    };
    if let Some(arr) = active.get("DLC").and_then(|v| v.as_array()) {
        for d in arr {
            if d.get("isEnabled").and_then(|v| v.as_bool()) == Some(true) {
                if let Some(id) = d.get("paradoxAppId").and_then(|v| v.as_str()) {
                    dlcs.push(id.to_string());
                }
            }
        }
    }
    if let Some(arr) = active.get("orderedListMods").and_then(|v| v.as_array()) {
        mods.extend(arr.iter().filter_map(enabled_mod_id).map(str::to_owned));
    }
    (dlcs, mods)
}

fn detect_game_version(user_data_dir: Option<&Path>, game_dir: &Path) -> Option<String> {
    if let Some(udir) = user_data_dir {
        let rev = udir.join("logs").join("code_revisions.log");
        if let Ok(raw) = fs::read_to_string(rev) {
            if let Some(line) = raw.lines().find(|l| l.contains("clausewitz_release_tag:")) {
                let tag = line
                    .split("clausewitz_release_tag:")
                    .nth(1)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                if let Some(saves_dir) = Some(udir.join("save games")) {
                    if let Ok(rd) = fs::read_dir(saves_dir) {
                        let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
                        for e in rd.filter_map(|e| e.ok()) {
                            let p = e.path();
                            if p.extension().and_then(|s| s.to_str()) == Some("eu5") {
                                if let Ok(m) = e.metadata().and_then(|m| m.modified()) {
                                    if newest.as_ref().map(|(t, _)| m > *t).unwrap_or(true) {
                                        newest = Some((m, p));
                                    }
                                }
                            }
                        }
                        if let Some((_, sp)) = newest {
                            if let Ok(sum) = eu5_parser::read_save_summary(&sp) {
                                if let Some(v) = sum.game_version_hint {
                                    return Some(v);
                                }
                            }
                        }
                    }
                }
                if tag.is_some() {
                    return tag;
                }
            }
        }
    }
    let rev_file = game_dir.join("loading_screen").join("caesar_rev.txt");
    fs::read_to_string(rev_file)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_playset_reads_local_mod_paths_and_skips_disabled_mods() {
        let json = serde_json::json!({"playsets": [
            {"isActive": false, "orderedListMods": ["inactive"]},
            {"isActive": true,
             "DLC": [{"isEnabled": true, "paradoxAppId": "dlc1"}],
             "orderedListMods": [
                {"path": "C:/mods/eu5-bridge-mod/", "isEnabled": true},
                {"dir": "D:\\mods\\extra\\"},
                {"id": "explicit", "path": "/mods/other"},
                {"id": "", "path": "", "dir": "/mods/fallback"},
                "legacy",
                {"id": "disabled", "isEnabled": false},
                {"path": "/mods/disabled/", "isEnabled": false},
                {"path": "/"}, {}, null
             ]}
        ]});
        let (dlcs, mods) = active_playset_enabled(&json);
        assert_eq!(dlcs, ["dlc1"]);
        assert_eq!(mods, ["eu5-bridge-mod", "extra", "explicit", "fallback", "legacy"]);
    }

    #[test]
    fn registry_search_defines_and_resolve() {
        let mut kb = KnowledgeBase::default();
        kb.categories.entry("building_types".into()).or_default().insert(
            "market_village".into(),
            EntityRecord {
                id: "market_village".into(),
                category: "building_types".into(),
                layer: "in_game".into(),
                source_file: "b.txt".into(),
                name_zh: Some("市集村落".into()),
                name_en: Some("Market Village".into()),
                desc_zh: None,
                desc_en: None,
                raw_json: serde_json::json!({"max_levels": "rural_building_cap"}),
            },
        );
        kb.defines.entry("NGame".into()).or_default().insert(
            "HOUR_TICK".into(),
            DefineEntry {
                section: "NGame".into(),
                key: "HOUR_TICK".into(),
                value: serde_json::json!(2),
                source_file: "00_defines.txt".into(),
            },
        );
        kb.defines.entry("NGame".into()).or_default().insert(
            "STR_NUM".into(),
            DefineEntry {
                section: "NGame".into(),
                key: "STR_NUM".into(),
                value: serde_json::json!("3.5"),
                source_file: "00_defines.txt".into(),
            },
        );

        assert_eq!(kb.search("市集", None, 10).len(), 1);
        assert_eq!(kb.search("market village", Some("building_types"), 10).len(), 1);
        assert_eq!(kb.search("market", Some("other_cat"), 10).len(), 0);
        assert_eq!(kb.query_defines(Some("ngame"), Some("hour"), 10).len(), 1);
        assert_eq!(kb.resolve_define_f64("define:NGame|HOUR_TICK"), Some(2.0));
        assert_eq!(kb.resolve_define_f64("NGame|STR_NUM"), Some(3.5));
        assert_eq!(kb.resolve_define_f64("NGame|MISSING"), None);
    }
}
