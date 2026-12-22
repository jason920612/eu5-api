use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use utoipa::ToSchema;
use walkdir::WalkDir;

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct EngineDocsStatus {
    pub script_docs_present: bool,
    pub data_types_present: bool,
    pub docs_dir: String,
    pub data_types_dir: String,
    pub doc_files: Vec<String>,
    pub data_type_files: Vec<String>,
    pub effects_count: usize,
    pub triggers_count: usize,
    pub scopes_count: usize,
    pub event_targets_count: usize,
    pub gui_data_types_count: usize,
    pub instructions: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EngineDocEntry {
    pub name: String,
    pub kind: String,
    pub description: String,
    pub supported_scopes: Option<String>,
    pub supported_targets: Option<String>,
    pub traits: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GuiDataTypeEntry {
    pub signature: String,
    pub name: String,
    pub description: String,
    pub definition_type: Option<String>,
    pub return_type: Option<String>,
    pub source_file: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct EngineDocsIndex {
    pub status: EngineDocsStatus,
    pub effects: Vec<EngineDocEntry>,
    pub triggers: Vec<EngineDocEntry>,
    pub scopes: Vec<EngineDocEntry>,
    pub event_targets: Vec<EngineDocEntry>,
    pub gui_data_types: Vec<GuiDataTypeEntry>,
    pub data_type_counts: BTreeMap<String, usize>,
}

impl EngineDocsIndex {
    pub fn has_effect(&self, name: &str) -> bool {
        self.effects.iter().any(|e| e.name == name)
    }

    pub fn has_gui_func(&self, name: &str) -> bool {
        self.gui_data_types
            .iter()
            .any(|g| g.name == name || g.name.ends_with(&format!(".{name}")))
    }

    pub fn search_effects_or_triggers(&self, kind: &str, query: &str, limit: usize) -> Vec<&EngineDocEntry> {
        let q = query.to_lowercase();
        let src = match kind {
            "trigger" | "triggers" => &self.triggers,
            "scope" | "scopes" => &self.scopes,
            "event_target" | "event_targets" => &self.event_targets,
            _ => &self.effects,
        };
        src.iter()
            .filter(|e| {
                q.is_empty()
                    || e.name.to_lowercase().contains(&q)
                    || e.description.to_lowercase().contains(&q)
            })
            .take(limit)
            .collect()
    }

    pub fn search_gui_data_types(&self, query: &str, limit: usize) -> Vec<&GuiDataTypeEntry> {
        let q = query.to_lowercase();
        self.gui_data_types
            .iter()
            .filter(|g| {
                q.is_empty()
                    || g.name.to_lowercase().contains(&q)
                    || g.signature.to_lowercase().contains(&q)
                    || g.description.to_lowercase().contains(&q)
                    || g.return_type
                        .as_deref()
                        .map(|r| r.to_lowercase().contains(&q))
                        .unwrap_or(false)
            })
            .take(limit)
            .collect()
    }
}

pub fn scan_engine_docs(user_data_dir: &Path) -> EngineDocsIndex {
    let docs_dir = user_data_dir.join("docs");
    let dt_dir = user_data_dir.join("logs").join("data_types");

    let mut index = EngineDocsIndex::default();
    index.status.docs_dir = docs_dir.to_string_lossy().to_string();
    index.status.data_types_dir = dt_dir.to_string_lossy().to_string();

    if docs_dir.exists() {
        index.status.script_docs_present = true;
        for entry in WalkDir::new(&docs_dir).max_depth(2).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
            index.status.doc_files.push(name.clone());
            let Ok(bytes) = fs::read(p) else { continue };
            let text = String::from_utf8_lossy(&bytes);

            if name == "effects.log" {
                index.effects = parse_markdown_sections(&text, "## ", "effect");
            } else if name == "triggers.log" {
                index.triggers = parse_markdown_sections(&text, "## ", "trigger");
            } else if name == "event_targets.log" {
                index.event_targets = parse_event_targets(&text);
            } else if name == "event_scopes.log" {
                index.scopes = parse_event_scopes(&text);
            }
        }
        index.status.doc_files.sort();
    }

    if dt_dir.exists() {
        index.status.data_types_present = true;
        for entry in WalkDir::new(&dt_dir).max_depth(2).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
            index.status.data_type_files.push(name.clone());
            let Ok(bytes) = fs::read(p) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            let parsed = parse_data_types(&text, &name);
            index.data_type_counts.insert(name, parsed.len());
            index.gui_data_types.extend(parsed);
        }
        index.status.data_type_files.sort();
    }

    index.status.effects_count = index.effects.len();
    index.status.triggers_count = index.triggers.len();
    index.status.scopes_count = index.scopes.len();
    index.status.event_targets_count = index.event_targets.len();
    index.status.gui_data_types_count = index.gui_data_types.len();

    index.status.instructions = if index.status.script_docs_present && index.status.data_types_present {
        format!(
            "Loaded live EU5 docs: {} effects, {} triggers, {} scopes, {} event_targets, {} gui_data_types.",
            index.status.effects_count,
            index.status.triggers_count,
            index.status.scopes_count,
            index.status.event_targets_count,
            index.status.gui_data_types_count,
        )
    } else {
        "Launch EU5 with -debug_mode and dispatch `dump_engine_docs` (or run `script_docs` and `dump_data_types` in console) to populate full engine symbol tables.".to_string()
    };

    index
}

fn parse_markdown_sections(text: &str, heading: &str, kind: &str) -> Vec<EngineDocEntry> {
    let mut out = Vec::new();
    let mut current: Option<EngineDocEntry> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix(heading) {
            if let Some(entry) = current.take() {
                out.push(entry);
            }
            let name = rest.trim().to_string();
            if !name.is_empty() {
                current = Some(EngineDocEntry {
                    name,
                    kind: kind.to_string(),
                    description: String::new(),
                    supported_scopes: None,
                    supported_targets: None,
                    traits: None,
                });
            }
            continue;
        }
        if let Some(ref mut cur) = current {
            if let Some(rest) = line.strip_prefix("**Supported Scopes**:") {
                cur.supported_scopes = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("**Supported Targets**:") {
                cur.supported_targets = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("Traits:") {
                cur.traits = Some(rest.trim().to_string());
            } else if !line.is_empty() {
                if !cur.description.is_empty() {
                    cur.description.push('\n');
                }
                cur.description.push_str(line);
            }
        }
    }
    if let Some(entry) = current {
        out.push(entry);
    }
    out
}

fn parse_event_targets(text: &str) -> Vec<EngineDocEntry> {
    let mut out = Vec::new();
    let mut current: Option<EngineDocEntry> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("### ") {
            if let Some(entry) = current.take() {
                out.push(entry);
            }
            current = Some(EngineDocEntry {
                name: rest.trim().to_string(),
                kind: "event_target".to_string(),
                description: String::new(),
                supported_scopes: None,
                supported_targets: None,
                traits: None,
            });
            continue;
        }
        if let Some(ref mut cur) = current {
            if let Some(rest) = line.strip_prefix("Input Scopes:") {
                cur.supported_scopes = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("Output Scopes:") {
                cur.supported_targets = Some(rest.trim().to_string());
            } else if !line.is_empty() && line != "Unknown, add something in code registration" {
                if !cur.description.is_empty() {
                    cur.description.push('\n');
                }
                cur.description.push_str(line);
            }
        }
    }
    if let Some(entry) = current {
        out.push(entry);
    }
    out
}

fn parse_event_scopes(text: &str) -> Vec<EngineDocEntry> {
    let mut out = Vec::new();
    let mut current: Option<EngineDocEntry> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "Scope Types:" {
            continue;
        }
        if line.ends_with(':') && !line.contains(' ') {
            if let Some(entry) = current.take() {
                out.push(entry);
            }
            current = Some(EngineDocEntry {
                name: line.trim_end_matches(':').to_string(),
                kind: "scope".to_string(),
                description: String::new(),
                supported_scopes: None,
                supported_targets: None,
                traits: None,
            });
        } else if let Some(ref mut cur) = current {
            if !cur.description.is_empty() {
                cur.description.push_str("; ");
            }
            cur.description.push_str(line);
        }
    }
    if let Some(entry) = current {
        out.push(entry);
    }
    out
}

fn parse_data_types(text: &str, source_file: &str) -> Vec<GuiDataTypeEntry> {
    let mut out = Vec::new();
    for block in text.split("-----------------------") {
        let lines: Vec<&str> = block.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if lines.is_empty() {
            continue;
        }
        let signature = lines[0].to_string();
        if signature.starts_with("Description:") || signature.starts_with("Definition type:") {
            continue;
        }
        let name = signature
            .split_once('(')
            .map(|(l, _)| l.trim())
            .unwrap_or(signature.as_str())
            .to_string();
        let mut description = String::new();
        let mut definition_type = None;
        let mut return_type = None;

        for line in &lines[1..] {
            if let Some(rest) = line.strip_prefix("Description:") {
                description = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("Definition type:") {
                definition_type = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("Return type:") {
                return_type = Some(rest.trim().to_string());
            } else if !description.is_empty() {
                description.push(' ');
                description.push_str(line);
            }
        }

        out.push(GuiDataTypeEntry {
            signature,
            name,
            description,
            definition_type,
            return_type,
            source_file: source_file.to_string(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_eu5_effects_and_data_types() {
        let eff = "## abandon_location\nAbandons the target location!\n**Supported Scopes**: country  \n**Supported Targets**: location  \n";
        let list = parse_markdown_sections(eff, "## ", "effect");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "abandon_location");
        assert_eq!(list[0].supported_scopes.as_deref(), Some("country"));
        assert_eq!(list[0].supported_targets.as_deref(), Some("location"));

        let dt = "Country.GetCurrencyValue( Arg0 )\nDescription: Gets currency value\nDefinition type: Function\nReturn type: CFixedPoint\n-----------------------\n";
        let dlist = parse_data_types(dt, "data_types_uncategorized.txt");
        assert_eq!(dlist.len(), 1);
        assert_eq!(dlist[0].name, "Country.GetCurrencyValue");
        assert_eq!(dlist[0].return_type.as_deref(), Some("CFixedPoint"));
    }

    #[test]
    fn missing_dir_and_scopes_targets_search() {
        let missing = Path::new("nonexistent_eu5_docs_dir_xyz");
        let empty = scan_engine_docs(missing);
        assert!(!empty.status.script_docs_present);
        assert!(!empty.status.data_types_present);

        let tmp = std::env::temp_dir().join(format!("eu5_docs_test_{}", std::process::id()));
        let docs = tmp.join("docs");
        fs::create_dir_all(&docs).unwrap();
        fs::write(
            docs.join("event_targets.log"),
            "### cabinet_member\nUnknown, add something in code registration\nInput Scopes: cabinet\nOutput Scopes: character\n",
        )
        .unwrap();
        fs::write(
            docs.join("event_scopes.log"),
            "Scope Types:\n\ncountry:\nEvaluate Triggers: yes\nExecute Effects: yes\n",
        )
        .unwrap();

        let idx = scan_engine_docs(&tmp);
        assert!(idx.status.script_docs_present);
        assert_eq!(idx.event_targets.len(), 1);
        assert_eq!(idx.scopes.len(), 1);
        assert_eq!(idx.search_effects_or_triggers("event_target", "CABINET", 10).len(), 1);
        assert_eq!(idx.search_effects_or_triggers("scope", "country", 10).len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }
}
