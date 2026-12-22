use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

static LOC_LINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"^\s*([^\s:#]+)(?::\d*)?\s+"(.*)"\s*(?:#.*)?$"#).unwrap());
static HASH_TAG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"#([A-Za-z_][A-Za-z0-9_]*|!)").unwrap());
static ICON_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"@[a-zA-Z0-9_]+!").unwrap());

#[derive(Debug, Default, Clone)]
pub struct LocStore {
    pub primary_lang: String,
    pub fallback_lang: String,
    pub primary: HashMap<String, String>,
    pub fallback: HashMap<String, String>,
    pub primary_files: usize,
    pub fallback_files: usize,
}

impl LocStore {
    pub fn new(primary_lang: impl Into<String>, fallback_lang: impl Into<String>) -> Self {
        Self {
            primary_lang: primary_lang.into(),
            fallback_lang: fallback_lang.into(),
            ..Default::default()
        }
    }

    pub fn load_dir(&mut self, dir: &Path, is_primary: bool) {
        if !dir.exists() {
            return;
        }
        let target = if is_primary {
            &mut self.primary
        } else {
            &mut self.fallback
        };
        let mut count = 0usize;
        for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("yml") {
                if let Ok(bytes) = fs::read(p) {
                    let text = String::from_utf8_lossy(&bytes);
                    parse_loc_into(&text, target);
                    count += 1;
                }
            }
        }
        if is_primary {
            self.primary_files += count;
        } else {
            self.fallback_files += count;
        }
    }

    pub fn get_zh(&self, key: &str) -> Option<&str> {
        self.primary.get(key).map(|s| s.as_str())
    }

    pub fn get_en(&self, key: &str) -> Option<&str> {
        self.fallback.get(key).map(|s| s.as_str())
    }

    pub fn get_best(&self, key: &str) -> Option<&str> {
        self.get_zh(key).or_else(|| self.get_en(key))
    }

    pub fn get_clean_zh(&self, key: &str) -> Option<String> {
        self.get_zh(key).map(clean_markup)
    }

    pub fn get_clean_en(&self, key: &str) -> Option<String> {
        self.get_en(key).map(clean_markup)
    }

    pub fn get_clean_best(&self, key: &str) -> Option<String> {
        self.get_best(key).map(clean_markup)
    }
}

pub fn parse_loc_into(content: &str, out: &mut HashMap<String, String>) {
    let text = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Skip header like `l_simp_chinese:`
        if trimmed.starts_with("l_") && trimmed.ends_with(':') && !trimmed.contains(' ') {
            continue;
        }
        if let Some(caps) = LOC_LINE_RE.captures(line) {
            let key = caps[1].to_string();
            let raw_val = &caps[2];
            let val = raw_val
                .replace("\\\"", "\"")
                .replace("\\n", "\n")
                .replace("\\t", "\t");
            out.insert(key, val);
        }
    }
}

pub fn clean_markup(input: &str) -> String {
    let s = HASH_TAG_RE.replace_all(input, "");
    let s = ICON_TAG_RE.replace_all(&s, "");
    s.replace("|V", "")
        .replace("|G", "")
        .replace("|R", "")
        .replace("|Y", "")
        .replace("|W", "")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_hash_tags_inside_quotes() {
        let src = "\u{FEFF}l_simp_chinese:\n test_key:0 \"这是 #G绿色#W 文本\" # trailing comment\n";
        let mut map = HashMap::new();
        parse_loc_into(src, &mut map);
        assert_eq!(map.get("test_key").map(|s| s.as_str()), Some("这是 #G绿色#W 文本"));
        assert_eq!(clean_markup("这是 #G绿色#W 文本"), "这是 绿色 文本");
    }

    #[test]
    fn handles_version_digits_escapes_icons_and_fallback() {
        let src = "l_simp_chinese:\n k1:1 \"第一行\\n第二行 \\\"引文\\\" @gold_icon! #V100|V\"\n";
        let mut store = LocStore::new("simp_chinese", "english");
        parse_loc_into(src, &mut store.primary);
        store.fallback.insert("k2".into(), "Fallback EN".into());

        assert_eq!(store.get_zh("k1").unwrap(), "第一行\n第二行 \"引文\" @gold_icon! #V100|V");
        assert_eq!(clean_markup(store.get_zh("k1").unwrap()), "第一行\n第二行 \"引文\"");
        assert_eq!(store.get_best("k2"), Some("Fallback EN"));
        assert_eq!(store.get_zh("k2"), None);
    }
}
