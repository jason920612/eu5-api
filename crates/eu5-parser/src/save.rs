use crate::pdx::parse_pdx_str;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::Path;
use utoipa::ToSchema;
use zip::ZipArchive;

static UUID_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})")
        .unwrap()
});
static VERSION_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b1\.\d+\.\d+\b").unwrap());
static DATE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"_(\d{4})_(\d{2})_(\d{2})_").unwrap());

/// Pluggable token table interface for future SAV0303 binary gamestate melting.
pub trait TokenResolver: Send + Sync {
    fn resolve(&self, token_id: u16) -> Option<&str>;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Decoded EU5 SAV0303 `string_lookup` table implementing `TokenResolver`.
#[derive(Debug, Clone)]
pub struct StringLookupTable {
    pub entries: Vec<String>,
    pub header_marker: Option<u16>,
    pub structured: bool,
}

impl TokenResolver for StringLookupTable {
    fn resolve(&self, token_id: u16) -> Option<&str> {
        self.entries.get(token_id as usize).map(|s| s.as_str())
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SaveHeaderInfo {
    pub filename: String,
    pub path: String,
    pub size_bytes: u64,
    pub modified_at: Option<String>,
    pub format: String,
    pub is_plaintext: bool,
    pub meta_len: usize,
    pub campaign_id: Option<String>,
    pub game_date_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ZipEntryStat {
    pub name: String,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SaveSummary {
    pub header: SaveHeaderInfo,
    pub game_version_hint: Option<String>,
    pub top_level_sections: Vec<String>,
    pub zip_entries: Vec<ZipEntryStat>,
    pub string_lookup_count: usize,
    pub string_lookup_samples: Vec<String>,
    pub token_melting_available: bool,
    pub note: String,
}

pub fn inspect_save_header(path: &Path) -> std::io::Result<SaveHeaderInfo> {
    let meta = fs::metadata(path)?;
    let size_bytes = meta.len();
    let modified_at = meta.modified().ok().map(|t| {
        let dt: chrono::DateTime<chrono::Utc> = t.into();
        dt.to_rfc3339()
    });
    let mut f = File::open(path)?;
    let mut buf = [0u8; 64];
    let n = f.read(&mut buf)?;
    let hdr_str = String::from_utf8_lossy(&buf[..n]);

    let (format, is_plaintext, meta_len) = parse_sav_header(&hdr_str);
    let filename = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let campaign_id = UUID_RE.captures(&filename).map(|c| c[1].to_string());
    let game_date_hint = DATE_RE
        .captures(&filename)
        .map(|c| format!("{}.{}.{}", &c[1], &c[2], &c[3]));

    Ok(SaveHeaderInfo {
        filename,
        path: path.to_string_lossy().to_string(),
        size_bytes,
        modified_at,
        format,
        is_plaintext,
        meta_len,
        campaign_id,
        game_date_hint,
    })
}

fn parse_sav_header(hdr_str: &str) -> (String, bool, usize) {
    let first_line = hdr_str.lines().next().unwrap_or("");
    if first_line.starts_with("SAV") && first_line.len() >= 23 {
        let fmt = first_line[..7].to_string();
        let mode = &first_line[5..7];
        let is_plain = mode == "00";
        let meta_len = usize::from_str_radix(&first_line[15..23], 16).unwrap_or(0);
        (fmt, is_plain, meta_len)
    } else {
        ("UNKNOWN".to_string(), false, 0)
    }
}

pub fn read_save_summary(path: &Path) -> std::io::Result<SaveSummary> {
    let header = inspect_save_header(path)?;
    if header.is_plaintext {
        // Read only first 256 KB so huge 300 MB+ SAV0300 saves inspect instantaneously
        let mut f = File::open(path)?;
        let cap = 256 * 1024;
        let mut buf = vec![0u8; cap.min(header.size_bytes as usize)];
        let n = f.read(&mut buf)?;
        buf.truncate(n);
        let first_nl = buf.iter().position(|&b| b == b'\n').unwrap_or(31);
        let body_start = (first_nl + 1).min(buf.len());
        let text = String::from_utf8_lossy(&buf[body_start..]);
        let doc = parse_pdx_str(&text, header.filename.clone());
        let sections: Vec<String> = doc
            .entries()
            .map(|(k, _, _)| k.to_string())
            .take(200)
            .collect();
        let meta_val = doc.entries().find(|(k, _, _)| *k == "metadata").map(|(_, _, v)| v);
        let version_hint = meta_val
            .and_then(|m| m.get_first("version"))
            .and_then(|v| v.as_text())
            .map(|s| s.to_string())
            .or_else(|| VERSION_RE.find(&text).map(|m| m.as_str().to_string()));
        let mut header_out = header;
        if header_out.game_date_hint.is_none() {
            header_out.game_date_hint = meta_val
                .and_then(|m| m.get_first("date"))
                .and_then(|v| v.as_text())
                .map(|s| s.to_string());
        }
        if header_out.campaign_id.is_none() {
            header_out.campaign_id = meta_val
                .and_then(|m| m.get_first("playthrough_id"))
                .and_then(|v| v.as_text())
                .map(|s| s.to_string());
        }
        return Ok(SaveSummary {
            header: header_out,
            game_version_hint: version_hint,
            top_level_sections: sections,
            zip_entries: Vec::new(),
            string_lookup_count: 0,
            string_lookup_samples: Vec::new(),
            token_melting_available: true,
            note: "Plaintext SAV0300 save indexed (streaming header preview; use ?path=metadata.date or top-level section for direct query).".to_string(),
        });
    }

    let bytes = fs::read(path)?;
    let first_nl = bytes.iter().position(|&b| b == b'\n').unwrap_or(31);
    let body_start = (first_nl + 1).min(bytes.len());

    // SAV0303 packed binary + ZIP container
    let zip_offset = (body_start + header.meta_len).min(bytes.len());
    let meta_slice = &bytes[body_start..zip_offset];
    let meta_ascii = String::from_utf8_lossy(meta_slice);
    let game_version_hint = VERSION_RE.find(&meta_ascii).map(|m| m.as_str().to_string());

    let mut zip_entries = Vec::new();
    let mut string_lookup_count = 0usize;
    let mut string_lookup_samples = Vec::new();

    if zip_offset < bytes.len() {
        if let Ok(mut archive) = ZipArchive::new(Cursor::new(&bytes[zip_offset..])) {
            for i in 0..archive.len() {
                if let Ok(entry) = archive.by_index(i) {
                    zip_entries.push(ZipEntryStat {
                        name: entry.name().to_string(),
                        compressed_bytes: entry.compressed_size(),
                        uncompressed_bytes: entry.size(),
                    });
                }
            }
            if let Ok(mut sl_entry) = archive.by_name("string_lookup") {
                let mut sl_bytes = Vec::new();
                if sl_entry.read_to_end(&mut sl_bytes).is_ok() {
                    let strings = extract_string_lookup(&sl_bytes);
                    string_lookup_count = strings.len();
                    string_lookup_samples = strings.into_iter().take(40).collect();
                }
            }
        }
    }

    Ok(SaveSummary {
        header,
        game_version_hint,
        top_level_sections: Vec::new(),
        zip_entries,
        string_lookup_count,
        string_lookup_samples,
        token_melting_available: false,
        note: "Binary SAV0303 container inspected. Launch EU5 with -debug_mode for plaintext SAV0300 saves with full path querying, or supply a version-matched TokenResolver.".to_string(),
    })
}

pub fn query_save_path(path: &Path, dot_path: &str) -> Result<JsonValue, String> {
    let header = inspect_save_header(path).map_err(|e| e.to_string())?;
    if !header.is_plaintext {
        return Err(format!(
            "Save '{}' is binary format ({}); launch EU5 with -debug_mode for plaintext SAV0300 saves to query arbitrary paths.",
            header.filename, header.format
        ));
    }
    // Fast path for metadata.* without reading a 300 MB+ save file into RAM
    let text = if dot_path.starts_with("metadata") {
        let mut f = File::open(path).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; (512 * 1024).min(header.size_bytes as usize)];
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        buf.truncate(n);
        let first_nl = buf.iter().position(|&b| b == b'\n').unwrap_or(31);
        let body_start = (first_nl + 1).min(buf.len());
        String::from_utf8_lossy(&buf[body_start..]).into_owned()
    } else {
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        let first_nl = bytes.iter().position(|&b| b == b'\n').unwrap_or(31);
        let body_start = (first_nl + 1).min(bytes.len());
        String::from_utf8_lossy(&bytes[body_start..]).into_owned()
    };
    let doc = parse_pdx_str(&text, header.filename);
    let root = crate::pdx::PdxValue::Block(doc.items);
    let hits: Vec<JsonValue> = root
        .query_path(dot_path)
        .into_iter()
        .take(50)
        .map(|v| v.to_json())
        .collect();
    Ok(JsonValue::Array(hits))
}

/// Parse EU5 1.4.10 `string_lookup` bytes.
/// Attempts the exact structured v1 layout (`[0x01][u16 LE count][u16 LE marker][u16 LE len + UTF-8]...`)
/// first; falls back to heuristic scanning if the layout does not match exactly.
pub fn parse_string_lookup(bytes: &[u8]) -> StringLookupTable {
    if bytes.len() >= 5 && bytes[0] == 0x01 {
        let count = u16::from_le_bytes([bytes[1], bytes[2]]) as usize;
        let marker = u16::from_le_bytes([bytes[3], bytes[4]]);
        let mut pos = 5usize;
        let mut entries = Vec::with_capacity(count);
        let mut ok = true;
        for _ in 0..count {
            if pos + 2 > bytes.len() {
                ok = false;
                break;
            }
            let len = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
            pos += 2;
            if pos + len > bytes.len() {
                ok = false;
                break;
            }
            match std::str::from_utf8(&bytes[pos..pos + len]) {
                Ok(s) => entries.push(s.to_string()),
                Err(_) => {
                    ok = false;
                    break;
                }
            }
            pos += len;
        }
        if ok && pos == bytes.len() {
            return StringLookupTable {
                entries,
                header_marker: Some(marker),
                structured: true,
            };
        }
    }

    // Heuristic fallback for unknown/corrupt layouts
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        let len = u16::from_le_bytes([bytes[i], bytes[i + 1]]) as usize;
        if len >= 2 && len <= 128 && i + 2 + len <= bytes.len() {
            let slice = &bytes[i + 2..i + 2 + len];
            if slice.iter().all(|&b| b.is_ascii_graphic() || b == b' ') {
                if let Ok(s) = std::str::from_utf8(slice) {
                    if s.bytes().any(|b| b.is_ascii_alphabetic()) {
                        out.push(s.to_string());
                        i += 2 + len;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    StringLookupTable {
        entries: out,
        header_marker: None,
        structured: false,
    }
}

fn extract_string_lookup(bytes: &[u8]) -> Vec<String> {
    parse_string_lookup(bytes).entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sav03_headers() {
        let (fmt, plain, meta) = parse_sav_header("SAV0303a3b5b44f00062af000000000\n");
        assert_eq!(fmt, "SAV0303");
        assert!(!plain);
        assert_eq!(meta, 0x0006_2af0);

        let (fmt2, plain2, meta2) = parse_sav_header("SAV0300a3b5b44f0000100000000000\n");
        assert_eq!(fmt2, "SAV0300");
        assert!(plain2);
        assert_eq!(meta2, 0x1000);
    }

    #[test]
    fn roundtrips_plaintext_sav0300_and_rejects_binary_or_corrupt() {
        let tmp = std::env::temp_dir().join(format!("eu5_save_test_{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();

        let plain_path = tmp.join("SP_TEY_1389_09_04_11111111-2222-3333-4444-555555555555.eu5");
        let plain_data = "SAV0300ac478c930000002000000000\nmetadata={\n\tdate=1389.9.4\n\tversion=\"1.4.10\"\n\tplaythrough_id=\"11111111-2222-3333-4444-555555555555\"\n}\nextra={\n\tgold=123\n}\n";
        fs::write(&plain_path, plain_data).unwrap();

        let sum = read_save_summary(&plain_path).unwrap();
        assert!(sum.header.is_plaintext);
        assert_eq!(sum.game_version_hint.as_deref(), Some("1.4.10"));
        assert_eq!(sum.header.game_date_hint.as_deref(), Some("1389.09.04"));
        assert_eq!(query_save_path(&plain_path, "metadata.date").unwrap(), serde_json::json!(["1389.9.4"]));
        assert_eq!(query_save_path(&plain_path, "extra.gold").unwrap(), serde_json::json!([123]));

        let bin_path = tmp.join("binary.eu5");
        fs::write(&bin_path, "SAV0303a3b5b44f0000000000000000\n").unwrap();
        assert!(query_save_path(&bin_path, "metadata.date").is_err());

        let bad_path = tmp.join("short.eu5");
        fs::write(&bad_path, "NO").unwrap();
        let bad_hdr = inspect_save_header(&bad_path).unwrap();
        assert_eq!(bad_hdr.format, "UNKNOWN");
        assert!(!bad_hdr.is_plaintext);

        let _ = fs::remove_dir_all(&tmp);
    }

    fn encode_len_prefixed(s: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(2 + s.len());
        out.extend_from_slice(&(s.len() as u16).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out
    }

    #[test]
    fn parses_synthetic_sav0303_zip_and_string_lookup() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        use zip::ZipWriter;

        let tmp = std::env::temp_dir().join(format!("eu5_sav0303_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let save_path = tmp.join("SP_TEY_1389_09_04_synthetic.eu5");
        let mut meta = Vec::new();
        meta.extend_from_slice(&[0xFF, 0x00, 0x01]);
        meta.extend_from_slice(b"version=\"1.4.10\"");
        meta.extend_from_slice(&[0x00, 0xFE]);

        let mut sl = Vec::new();
        sl.extend_from_slice(&[0x00, 0x01, 0xFF]);
        sl.extend_from_slice(&encode_len_prefixed("teypana"));
        sl.extend_from_slice(&[0x01, 0x00, b'x']); // len=1 too short
        sl.extend_from_slice(&encode_len_prefixed("tools_guild"));
        sl.extend_from_slice(&[0x00, 0x00]); // zero len
        sl.extend_from_slice(&encode_len_prefixed("guild_max_level"));

        let gamestate = b"\x01\x02\x03\x04BINARY_GAMESTATE_PAYLOAD";

        let mut zip_buf = Vec::new();
        {
            let mut zw = ZipWriter::new(Cursor::new(&mut zip_buf));
            let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("gamestate", opts).unwrap();
            zw.write_all(gamestate).unwrap();
            zw.start_file("string_lookup", opts).unwrap();
            zw.write_all(&sl).unwrap();
            zw.finish().unwrap();
        }

        let header_line = format!("SAV0303a3b5b44f{:08x}00000000\n", meta.len());
        let mut file_bytes = Vec::new();
        file_bytes.extend_from_slice(header_line.as_bytes());
        file_bytes.extend_from_slice(&meta);
        file_bytes.extend_from_slice(&zip_buf);
        fs::write(&save_path, &file_bytes).unwrap();

        let sum = read_save_summary(&save_path).unwrap();
        assert_eq!(sum.header.format, "SAV0303");
        assert!(!sum.header.is_plaintext);
        assert_eq!(sum.header.meta_len, meta.len());
        assert_eq!(sum.game_version_hint.as_deref(), Some("1.4.10"));
        assert!(!sum.token_melting_available);
        assert_eq!(sum.zip_entries.len(), 2);
        let gs_entry = sum.zip_entries.iter().find(|e| e.name == "gamestate").unwrap();
        assert_eq!(gs_entry.uncompressed_bytes, gamestate.len() as u64);
        let sl_entry = sum.zip_entries.iter().find(|e| e.name == "string_lookup").unwrap();
        assert_eq!(sl_entry.uncompressed_bytes, sl.len() as u64);
        assert_eq!(sum.string_lookup_count, 3);
        assert!(sum.string_lookup_samples.contains(&"teypana".to_string()));
        assert!(sum.string_lookup_samples.contains(&"tools_guild".to_string()));
        assert!(sum.string_lookup_samples.contains(&"guild_max_level".to_string()));

        let err = query_save_path(&save_path, "metadata.date").unwrap_err();
        assert!(err.contains("binary format"), "unexpected err: {err}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn handles_corrupt_sav0303_zip_and_oob_meta_len() {
        let tmp = std::env::temp_dir().join(format!("eu5_sav0303_corrupt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let corrupt_zip = tmp.join("corrupt_zip.eu5");
        fs::write(&corrupt_zip, b"SAV0303a3b5b44f0000000400000000\nABCDNOT_A_ZIP_ARCHIVE").unwrap();
        let sum1 = read_save_summary(&corrupt_zip).unwrap();
        assert_eq!(sum1.header.format, "SAV0303");
        assert!(sum1.zip_entries.is_empty());
        assert_eq!(sum1.string_lookup_count, 0);

        let oob_meta = tmp.join("oob_meta.eu5");
        fs::write(&oob_meta, b"SAV0303a3b5b44f0fffffff00000000\nversion=\"1.4.10\"").unwrap();
        let sum2 = read_save_summary(&oob_meta).unwrap();
        assert_eq!(sum2.header.format, "SAV0303");
        assert_eq!(sum2.header.meta_len, 0x0FFF_FFFF);
        assert_eq!(sum2.game_version_hint.as_deref(), Some("1.4.10"));
        assert!(sum2.zip_entries.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn extract_string_lookup_edge_cases() {
        assert!(extract_string_lookup(&[]).is_empty());
        assert!(extract_string_lookup(&[0x05]).is_empty());

        let mut buf = Vec::new();
        buf.extend_from_slice(&encode_len_prefixed("a")); // len=1 rejected
        buf.extend_from_slice(&(200u16).to_le_bytes()); // len=200 > 128 rejected
        buf.extend_from_slice(&encode_len_prefixed("1234")); // digits-only rejected
        buf.extend_from_slice(&(4u16).to_le_bytes());
        buf.extend_from_slice("中文".as_bytes()); // non-ASCII rejected
        buf.extend_from_slice(&encode_len_prefixed("ialophaybo")); // valid
        let out = extract_string_lookup(&buf);
        assert_eq!(out, vec!["ialophaybo".to_string()]);
    }

    #[test]
    fn token_resolver_trait_contract() {
        use std::collections::HashMap;

        struct MapResolver(HashMap<u16, String>);
        impl TokenResolver for MapResolver {
            fn resolve(&self, token_id: u16) -> Option<&str> {
                self.0.get(&token_id).map(|s| s.as_str())
            }
            fn len(&self) -> usize {
                self.0.len()
            }
        }

        let empty = MapResolver(HashMap::new());
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.resolve(1), None);

        let mut m = HashMap::new();
        m.insert(42, "tools_guild".to_string());
        let filled = MapResolver(m);
        assert!(!filled.is_empty());
        assert_eq!(filled.len(), 1);
        assert_eq!(filled.resolve(42), Some("tools_guild"));
        assert_eq!(filled.resolve(99), None);
    }

    #[test]
    fn parses_structured_v1_string_lookup_and_implements_token_resolver() {
        let long_ascii = "x".repeat(160);
        let items = ["a", "泰帕纳", "1389", long_ascii.as_str()];
        let mut buf = Vec::new();
        buf.push(0x01);
        buf.extend_from_slice(&(items.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0x0440u16.to_le_bytes());
        for s in items {
            buf.extend_from_slice(&encode_len_prefixed(s));
        }

        let table = parse_string_lookup(&buf);
        assert!(table.structured);
        assert_eq!(table.header_marker, Some(0x0440));
        assert_eq!(table.len(), 4);
        assert!(!table.is_empty());
        assert_eq!(table.resolve(0), Some("a"));
        assert_eq!(table.resolve(1), Some("泰帕纳"));
        assert_eq!(table.resolve(2), Some("1389"));
        assert_eq!(table.resolve(3), Some(long_ascii.as_str()));
        assert_eq!(table.resolve(4), None);
    }

    #[test]
    fn inspects_real_local_sav0303_read_only_if_present() {
        let Some(real_path) = std::env::var_os("EU5_SAMPLE_SAVE_PATH") else {
            return;
        };
        let real_path = Path::new(&real_path);
        if !real_path.exists() {
            return;
        }

        let sum = read_save_summary(real_path).unwrap();
        assert_eq!(sum.header.format, "SAV0303");
        assert!(!sum.header.is_plaintext);
        assert_eq!(sum.header.meta_len, 404_216);
        assert_eq!(sum.game_version_hint.as_deref(), Some("1.4.10"));
        assert_eq!(sum.string_lookup_count, 55_411);
        assert_eq!(
            &sum.string_lookup_samples[..6],
            &[
                "current_age",
                "age_2_renaissance",
                "speed",
                "random_seed",
                "random_count",
                "variables"
            ]
        );
        let gs_stat = sum.zip_entries.iter().find(|e| e.name == "gamestate").unwrap();
        assert_eq!(gs_stat.uncompressed_bytes, 199_579_849);
        let sl_stat = sum.zip_entries.iter().find(|e| e.name == "string_lookup").unwrap();
        assert_eq!(sl_stat.uncompressed_bytes, 1_055_996);

        // Read-only in-memory verification of structured StringLookupTable + first 4 gamestate tokens
        let bytes = fs::read(real_path).unwrap();
        let first_nl = bytes.iter().position(|&b| b == b'\n').unwrap();
        let zip_offset = first_nl + 1 + sum.header.meta_len;
        let mut archive = ZipArchive::new(Cursor::new(&bytes[zip_offset..])).unwrap();

        let mut sl_bytes = Vec::new();
        archive.by_name("string_lookup").unwrap().read_to_end(&mut sl_bytes).unwrap();
        let table = parse_string_lookup(&sl_bytes);
        assert!(table.structured);
        assert_eq!(table.header_marker, Some(0x0440));
        assert_eq!(table.len(), 55_411);

        let mut gs_head = vec![0u8; sum.header.meta_len + 64];
        archive.by_name("gamestate").unwrap().read_exact(&mut gs_head).unwrap();
        let d = &gs_head[sum.header.meta_len..];

        // 0x0d5a <idx:u8> 0x0001 0x0d40 <idx:u8> -> current_age = age_2_renaissance
        assert_eq!(&d[0..2], &[0x5a, 0x0d]);
        assert_eq!(table.resolve(d[2] as u16), Some("current_age"));
        assert_eq!(&d[3..5], &[0x01, 0x00]);
        assert_eq!(&d[5..7], &[0x40, 0x0d]);
        assert_eq!(table.resolve(d[7] as u16), Some("age_2_renaissance"));

        // 0x0d5a <idx:u8> 0x0001 0x000c <i32 LE> -> speed = 3
        assert_eq!(&d[8..10], &[0x5a, 0x0d]);
        assert_eq!(table.resolve(d[10] as u16), Some("speed"));
        assert_eq!(&d[11..15], &[0x01, 0x00, 0x0c, 0x00]);
        assert_eq!(i32::from_le_bytes(d[15..19].try_into().unwrap()), 3);

        // 0x0d5a <idx:u8> 0x0001 0x0014 <u32 LE> -> random_seed = 1769041311
        assert_eq!(&d[19..21], &[0x5a, 0x0d]);
        assert_eq!(table.resolve(d[21] as u16), Some("random_seed"));
        assert_eq!(&d[22..26], &[0x01, 0x00, 0x14, 0x00]);
        assert_eq!(u32::from_le_bytes(d[26..30].try_into().unwrap()), 1_769_041_311);

        // 0x0d5a <idx:u8> 0x0001 0x000c <i32 LE> -> random_count > 0
        assert_eq!(&d[30..32], &[0x5a, 0x0d]);
        assert_eq!(table.resolve(d[32] as u16), Some("random_count"));
        assert_eq!(&d[33..37], &[0x01, 0x00, 0x0c, 0x00]);
        let rand_cnt = i32::from_le_bytes(d[37..41].try_into().unwrap());
        assert_eq!(rand_cnt, 44_853_031);

        // Full arbitrary dot-path query still returns explicit Err without static token table
        assert!(query_save_path(real_path, "metadata.date").is_err());
    }
}
