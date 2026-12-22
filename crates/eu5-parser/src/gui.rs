use crate::pdx::parse_pdx_file;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use utoipa::ToSchema;
use walkdir::WalkDir;

static OPEN_LV_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"OpenLateralView(?:WithParams|WithFilter)?\s*\(\s*'([^']+)'(?:\s*,\s*'([^']*)')?"#)
        .unwrap()
});
static ATTR_EXPR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?m)^\s*(onclick|on_action|on_start|on_finish|on_rightclick)\s*=\s*"\[([^\]]+)\]""#)
        .unwrap()
});
static FUNC_CALL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"([A-Za-z_][A-Za-z0-9_\.]*)\s*\(").unwrap());
static NAME_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"(?m)^\s*name\s*=\s*"([^"]+)""#).unwrap());
static DATACONTEXT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"datacontext\s*=\s*"\[([^\]]+)\]""#).unwrap());
static SGUI_REF_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"GetScriptedGui\s*\(\s*'([^']+)'\s*\)"#).unwrap());
static EXEC_CONSOLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"ExecuteConsoleCommand\s*\(\s*'([^']+)'\s*\)"#).unwrap());

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LateralViewDef {
    pub id: String,
    pub file: String,
    pub layer: String,
    pub named_widgets_count: usize,
    pub sample_widgets: Vec<String>,
    pub sample_datacontexts: Vec<String>,
    pub functions_used: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LateralViewCall {
    pub view: String,
    pub params: Option<String>,
    pub source_file: String,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GuiExpressionRef {
    pub kind: String,
    pub expression: String,
    pub functions: Vec<String>,
    pub source_file: String,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InputActionDef {
    pub name: String,
    pub text_key: Option<String>,
    pub scancodes: Vec<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UiCatalog {
    pub gui_files_scanned: usize,
    pub lateral_views: Vec<LateralViewDef>,
    pub open_view_calls: Vec<LateralViewCall>,
    pub scripted_gui_refs: Vec<String>,
    pub console_command_refs: Vec<String>,
    pub jomini_functions: BTreeMap<String, usize>,
    pub expression_samples: Vec<GuiExpressionRef>,
    pub input_actions: Vec<InputActionDef>,
}

pub fn scan_ui_catalog(game_dir: &Path) -> UiCatalog {
    let mut catalog = UiCatalog::default();
    let mut sgui_set = BTreeSet::new();
    let mut console_set = BTreeSet::new();
    let mut view_call_set = BTreeSet::new();

    for layer in ["in_game", "main_menu", "loading_screen"] {
        let gui_root = game_dir.join(layer).join("gui");
        if !gui_root.exists() {
            continue;
        }
        for entry in WalkDir::new(&gui_root).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if !p.is_file() || p.extension().and_then(|s| s.to_str()) != Some("gui") {
                continue;
            }
            catalog.gui_files_scanned += 1;
            let rel = p
                .strip_prefix(game_dir)
                .unwrap_or(p)
                .to_string_lossy()
                .replace('\\', "/");
            let Ok(bytes) = fs::read(p) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);

            let mut funcs_in_file = BTreeSet::new();
            let mut widgets_in_file = BTreeSet::new();
            let mut dc_in_file = BTreeSet::new();

            for (idx, line) in text.lines().enumerate() {
                let trimmed = line.trim_start();
                if trimmed.starts_with('#') {
                    continue;
                }
                let line_no = idx + 1;

                for caps in OPEN_LV_RE.captures_iter(line) {
                    let view = caps[1].to_string();
                    let params = caps.get(2).map(|m| m.as_str().to_string());
                    let dedup = (view.clone(), params.clone());
                    if view_call_set.insert(dedup) {
                        catalog.open_view_calls.push(LateralViewCall {
                            view,
                            params,
                            source_file: rel.clone(),
                            line: line_no,
                        });
                    }
                }

                for caps in SGUI_REF_RE.captures_iter(line) {
                    sgui_set.insert(caps[1].to_string());
                }

                for caps in EXEC_CONSOLE_RE.captures_iter(line) {
                    console_set.insert(caps[1].to_string());
                }

                if let Some(caps) = ATTR_EXPR_RE.captures(line) {
                    let kind = caps[1].to_string();
                    let expr = caps[2].trim().to_string();
                    let mut called = Vec::new();
                    for fc in FUNC_CALL_RE.captures_iter(&expr) {
                        let fname = fc[1].to_string();
                        *catalog.jomini_functions.entry(fname.clone()).or_insert(0) += 1;
                        funcs_in_file.insert(fname.clone());
                        if !called.contains(&fname) {
                            called.push(fname);
                        }
                    }
                    if catalog.expression_samples.len() < 400 {
                        catalog.expression_samples.push(GuiExpressionRef {
                            kind,
                            expression: expr,
                            functions: called,
                            source_file: rel.clone(),
                            line: line_no,
                        });
                    }
                }

                if let Some(caps) = NAME_RE.captures(line) {
                    widgets_in_file.insert(caps[1].to_string());
                }
                if let Some(caps) = DATACONTEXT_RE.captures(line) {
                    dc_in_file.insert(caps[1].trim().to_string());
                }
            }

            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                if stem.ends_with("lateralview") || stem.ends_with("_view") {
                    let id = stem
                        .strip_suffix("_lateralview")
                        .unwrap_or(stem)
                        .to_string();
                    catalog.lateral_views.push(LateralViewDef {
                        id,
                        file: rel,
                        layer: layer.to_string(),
                        named_widgets_count: widgets_in_file.len(),
                        sample_widgets: widgets_in_file.into_iter().take(20).collect(),
                        sample_datacontexts: dc_in_file.into_iter().take(15).collect(),
                        functions_used: funcs_in_file.into_iter().take(30).collect(),
                    });
                }
            }
        }
    }

    catalog.scripted_gui_refs = sgui_set.into_iter().collect();
    catalog.console_command_refs = console_set.into_iter().collect();
    catalog.lateral_views.sort_by(|a, b| a.id.cmp(&b.id));
    catalog.open_view_calls.sort_by(|a, b| a.view.cmp(&b.view));

    let profile_path = game_dir
        .join("loading_screen")
        .join("input_profile")
        .join("default.profile");
    if profile_path.exists() {
        catalog.input_actions = parse_input_profile(&profile_path);
    }

    catalog
}

pub fn parse_input_profile(path: &Path) -> Vec<InputActionDef> {
    let Ok(doc) = parse_pdx_file(path) else {
        return Vec::new();
    };
    let mut actions = Vec::new();
    for (key, _, val) in doc.entries() {
        if key != "input_action" {
            continue;
        }
        let Some(name) = val.get_first("name").and_then(|v| v.as_text()) else {
            continue;
        };
        let text_key = val
            .get_first("text")
            .and_then(|v| v.as_text())
            .map(|s| s.to_string());
        let scancodes = val
            .get_all("scancode")
            .into_iter()
            .filter_map(|v| v.as_i64())
            .collect();
        actions.push(InputActionDef {
            name: name.to_string(),
            text_key,
            scancodes,
        });
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_gui_views_ignores_comments_and_parses_input_profile() {
        let tmp = std::env::temp_dir().join(format!("eu5_gui_test_{}", std::process::id()));
        let gui_dir = tmp.join("in_game").join("gui");
        let prof_dir = tmp.join("loading_screen").join("input_profile");
        fs::create_dir_all(&gui_dir).unwrap();
        fs::create_dir_all(&prof_dir).unwrap();

        let sample_gui = "\
# onclick = \"[OpenLateralView('commented_out')]\"\n\
widget = {\n\
\tname = \"economy_root\"\n\
\tdatacontext = \"[GetPlayer]\"\n\
\tonclick = \"[OpenLateralViewWithParams('government', 'tabcontent = cabinet')]\"\n\
\ton_start = \"[GetScriptedGui('my_sgui').Execute(GuiScope.End)]\"\n\
\ton_finish = \"[ExecuteConsoleCommand('script_docs')]\"\n\
}\n";
        fs::write(gui_dir.join("economy_lateralview.gui"), sample_gui).unwrap();

        let sample_prof = "\
version=4\n\
input_action={\n\
\tname=\"close_window\"\n\
\ttext=\"SETTING_CLOSE\"\n\
\tscancode=41\n\
\tscancode=42\n\
}\n";
        fs::write(prof_dir.join("default.profile"), sample_prof).unwrap();

        let cat = scan_ui_catalog(&tmp);
        assert_eq!(cat.gui_files_scanned, 1);
        assert_eq!(cat.lateral_views.len(), 1);
        assert_eq!(cat.lateral_views[0].id, "economy");
        assert_eq!(cat.open_view_calls.len(), 1);
        assert_eq!(cat.open_view_calls[0].view, "government");
        assert_eq!(cat.scripted_gui_refs, vec!["my_sgui".to_string()]);
        assert_eq!(cat.console_command_refs, vec!["script_docs".to_string()]);
        assert_eq!(cat.input_actions.len(), 1);
        assert_eq!(cat.input_actions[0].scancodes, vec![41, 42]);

        let _ = fs::remove_dir_all(&tmp);
    }
}
