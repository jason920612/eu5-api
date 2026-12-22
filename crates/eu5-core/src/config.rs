use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const EU5_SUBPATH: &str = "steamapps/common/Europa Universalis V";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub install_dir: Option<PathBuf>,
    #[serde(default)]
    pub user_data_dir: Option<PathBuf>,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default = "default_bind_addr")]
    pub bind_addr: String,
    #[serde(default = "default_primary_lang")]
    pub primary_lang: String,
    #[serde(default = "default_fallback_lang")]
    pub fallback_lang: String,
    #[serde(default)]
    pub bridge_mod_dir: Option<PathBuf>,
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("./data")
}

fn default_bind_addr() -> String {
    "127.0.0.1:7555".to_string()
}

fn default_primary_lang() -> String {
    "simp_chinese".to_string()
}

fn default_fallback_lang() -> String {
    "english".to_string()
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            install_dir: None,
            user_data_dir: None,
            data_dir: default_data_dir(),
            bind_addr: default_bind_addr(),
            primary_lang: default_primary_lang(),
            fallback_lang: default_fallback_lang(),
            bridge_mod_dir: None,
        }
    }
}

impl AppConfig {
    pub fn load_or_default(path: Option<&Path>) -> Self {
        let candidate = path
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("eu5-api.toml"));
        if candidate.exists() {
            if let Ok(raw) = fs::read_to_string(&candidate) {
                if let Ok(cfg) = toml::from_str::<AppConfig>(&raw) {
                    return cfg;
                }
            }
        }
        Self::default()
    }

    pub fn resolved_install_dir(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.install_dir {
            if p.exists() {
                return Some(p.clone());
            }
        }
        auto_detect_install_dir()
    }

    pub fn resolved_user_data_dir(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.user_data_dir {
            if p.exists() {
                return Some(p.clone());
            }
        }
        auto_detect_user_data_dir()
    }

    pub fn resolved_bridge_mod_dir(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.bridge_mod_dir {
            return Some(p.clone());
        }
        self.resolved_user_data_dir()
            .map(|u| u.join("mod").join("eu5-bridge-mod"))
    }
}

pub fn auto_detect_install_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();

    // Check Steam libraryfolders.vdf on Windows
    let vdf_paths = [
        r"C:\Program Files (x86)\Steam\steamapps\libraryfolders.vdf",
        r"C:\Program Files\Steam\steamapps\libraryfolders.vdf",
        r"D:\Steam\steamapps\libraryfolders.vdf",
        r"E:\Steam\steamapps\libraryfolders.vdf",
    ];
    for vdf in &vdf_paths {
        let p = Path::new(vdf);
        if p.exists() {
            if let Ok(content) = fs::read_to_string(p) {
                for line in content.lines() {
                    if let Some(idx) = line.find("\"path\"") {
                        let rest = &line[idx + 6..];
                        if let Some(q1) = rest.find('"') {
                            let rest2 = &rest[q1 + 1..];
                            if let Some(q2) = rest2.find('"') {
                                let lib = rest2[..q2].replace("\\\\", "\\");
                                candidates.push(PathBuf::from(lib).join(EU5_SUBPATH));
                            }
                        }
                    }
                }
            }
        }
    }

    // Fallback drive scan
    for drive in ['C', 'D', 'E', 'F', 'G'] {
        for base in [
            format!(r"{}:\SteamLibrary", drive),
            format!(r"{}:\Program Files (x86)\Steam", drive),
            format!(r"{}:\Games\Steam", drive),
            format!(r"{}:\Steam", drive),
        ] {
            candidates.push(PathBuf::from(base).join(EU5_SUBPATH));
        }
    }

    candidates.into_iter().find(|p| p.join("game").exists())
}

pub fn auto_detect_user_data_dir() -> Option<PathBuf> {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(&profile)
            .join("Documents")
            .join("Paradox Interactive")
            .join("Europa Universalis V");
        if p.exists() {
            return Some(p);
        }
        // OneDrive fallback
        let p2 = PathBuf::from(&profile)
            .join("OneDrive")
            .join("Documents")
            .join("Paradox Interactive")
            .join("Europa Universalis V");
        if p2.exists() {
            return Some(p2);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let p = PathBuf::from(home)
            .join(".local/share/Paradox Interactive/Europa Universalis V");
        if p.exists() {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_fallbacks() {
        let def = AppConfig::default();
        assert_eq!(def.bind_addr, "127.0.0.1:7555");
        assert_eq!(def.primary_lang, "simp_chinese");
        assert_eq!(def.fallback_lang, "english");
        assert_eq!(def.data_dir, PathBuf::from("./data"));

        let missing = Path::new("nonexistent_eu5_api_config_12345.toml");
        let loaded = AppConfig::load_or_default(Some(missing));
        assert_eq!(loaded.bind_addr, "127.0.0.1:7555");

        let tmp_dir = std::env::temp_dir().join(format!("eu5_core_cfg_{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp_dir);

        // Malformed TOML falls back cleanly
        let bad_path = tmp_dir.join("bad.toml");
        fs::write(&bad_path, "bind_addr = [unclosed").unwrap();
        let bad_cfg = AppConfig::load_or_default(Some(&bad_path));
        assert_eq!(bad_cfg.bind_addr, "127.0.0.1:7555");

        // Explicit valid TOML loads fields
        let ok_path = tmp_dir.join("ok.toml");
        fs::write(
            &ok_path,
            "bind_addr = \"127.0.0.1:9999\"\nprimary_lang = \"english\"\n",
        )
        .unwrap();
        let ok_cfg = AppConfig::load_or_default(Some(&ok_path));
        assert_eq!(ok_cfg.bind_addr, "127.0.0.1:9999");
        assert_eq!(ok_cfg.primary_lang, "english");
        assert_eq!(ok_cfg.fallback_lang, "english");

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
