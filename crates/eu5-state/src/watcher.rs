use crate::db::{SnapshotRecord, StateDb};
use chrono::Utc;
use eu5_core::BusEvent;
use eu5_parser::{inspect_save_header, SaveHeaderInfo};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{broadcast, oneshot};

pub const BRIDGE_ACK_PREFIX: &str = "@@EU5API_ACK:";
pub const BRIDGE_ROW_PREFIX: &str = "@@EU5API_ROW:";
pub const BRIDGE_EVT_PREFIX: &str = "@@EU5API_EVT:";

const MAX_ROWS_PER_REQUEST: usize = 1000;

const GAME_LOG_MAX_READ_BYTES: u64 = 1024 * 1024;
const DEBUG_CHUNK_BYTES: usize = 256 * 1024;
const DEBUG_MAX_BYTES_PER_TICK: u64 = 16 * 1024 * 1024;
const DEBUG_MAX_LAG_BEFORE_SKIP: u64 = 32 * 1024 * 1024;
const DEBUG_SKIP_TAIL_WINDOW: u64 = 2 * 1024 * 1024;
const DEBUG_MAX_CARRY_BYTES: usize = 16 * 1024;

#[derive(Default)]
pub struct BridgeAckWaiter {
    pending: Mutex<HashMap<String, oneshot::Sender<JsonValue>>>,
    rows: Mutex<HashMap<String, Vec<JsonValue>>>,
}

impl BridgeAckWaiter {
    pub fn register(&self, req_id: String) -> oneshot::Receiver<JsonValue> {
        let (tx, rx) = oneshot::channel();
        self.rows.lock().remove(&req_id);
        self.pending.lock().insert(req_id, tx);
        rx
    }

    pub fn push_row(&self, req_id: &str, item: JsonValue) {
        if req_id.is_empty() {
            return;
        }
        if !self.pending.lock().contains_key(req_id) {
            return;
        }
        let mut rows_map = self.rows.lock();
        let entry = rows_map.entry(req_id.to_string()).or_default();
        if entry.len() < MAX_ROWS_PER_REQUEST {
            entry.push(item);
        }
    }

    pub fn complete(&self, req_id: &str, mut payload: JsonValue) {
        let collected = self.rows.lock().remove(req_id);
        if let Some(tx) = self.pending.lock().remove(req_id) {
            if let Some(rows) = collected {
                if !rows.is_empty() {
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert("rows".to_string(), JsonValue::Array(rows));
                    }
                }
            }
            let _ = tx.send(payload);
        }
    }

    pub fn cancel(&self, req_id: &str) {
        self.pending.lock().remove(req_id);
        self.rows.lock().remove(req_id);
    }
}

pub fn list_saves(user_data_dir: &Path) -> Vec<SaveHeaderInfo> {
    let dir = user_data_dir.join("save games");
    if !dir.exists() {
        return Vec::new();
    }
    let mut saves = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for entry in rd.filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("eu5") {
                if let Ok(hdr) = inspect_save_header(&p) {
                    saves.push(hdr);
                }
            }
        }
    }
    saves.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
    saves
}

pub fn spawn_watchers(
    user_data_dir: PathBuf,
    db: Arc<StateDb>,
    bus: broadcast::Sender<BusEvent>,
    ack_waiter: Arc<BridgeAckWaiter>,
) -> Option<RecommendedWatcher> {
    let saves_dir = user_data_dir.join("save games");
    let logs_dir = user_data_dir.join("logs");

    // Seed snapshots from existing saves (headers only, super fast)
    for hdr in list_saves(&user_data_dir).into_iter().take(20) {
        let id = format!("save:{}", hdr.filename);
        let rec = SnapshotRecord {
            id,
            campaign_id: hdr.campaign_id.clone(),
            save_filename: hdr.filename.clone(),
            save_format: hdr.format.clone(),
            game_date: hdr.game_date_hint.clone(),
            captured_at: hdr
                .modified_at
                .clone()
                .unwrap_or_else(|| Utc::now().to_rfc3339()),
            file_size: hdr.size_bytes,
            summary_json: serde_json::json!({
                "is_plaintext": hdr.is_plaintext,
                "meta_len": hdr.meta_len
            }),
        };
        let _ = db.record_snapshot(
            &rec,
            &[(
                "save".to_string(),
                "container".to_string(),
                "size_bytes".to_string(),
                hdr.size_bytes as f64,
            )],
        );
    }

    // Seed recent lines from game.log if DB has none yet (bounded tail read)
    let game_log_path = logs_dir.join("game.log");
    let mut offsets: HashMap<PathBuf, u64> = HashMap::new();

    if game_log_path.exists() {
        if let Ok(existing) = db.recent_events(1) {
            if existing.is_empty() {
                if let Ok(meta) = fs::metadata(&game_log_path) {
                    let seed_start = meta.len().saturating_sub(256 * 1024);
                    if let Ok(mut f) = File::open(&game_log_path) {
                        if f.seek(SeekFrom::Start(seed_start)).is_ok() {
                            let mut buf = Vec::new();
                            let _ = f.take(256 * 1024).read_to_end(&mut buf);
                            let text = String::from_utf8_lossy(&buf);
                            let tail: Vec<_> = text.lines().rev().take(30).collect();
                            for line in tail.into_iter().rev() {
                                if let Some((et, msg)) = classify_game_log(line) {
                                    let _ = db.insert_live_event(
                                        "game.log",
                                        et,
                                        &msg,
                                        &serde_json::json!({ "raw": line }),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(m) = fs::metadata(&game_log_path) {
            offsets.insert(game_log_path.clone(), m.len());
        }
    }

    // notify watcher handles ONLY *.eu5 save updates and game.log (never debug.log)
    let offsets = Arc::new(Mutex::new(offsets));
    let offsets_watcher = offsets.clone();
    let db_watcher = db.clone();
    let bus_watcher = bus.clone();
    let game_log_watch = game_log_path.clone();

    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
        let Ok(ev) = res else {
            return;
        };
        for path in ev.paths {
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if ext == "eu5" {
                if let Ok(hdr) = inspect_save_header(&path) {
                    let _ = bus_watcher.send(BusEvent::SaveUpdated {
                        timestamp: Utc::now(),
                        filename: hdr.filename.clone(),
                        size_bytes: hdr.size_bytes,
                        format: hdr.format.clone(),
                    });
                    let rec = SnapshotRecord {
                        id: format!("save:{}:{}", hdr.filename, Utc::now().timestamp()),
                        campaign_id: hdr.campaign_id,
                        save_filename: hdr.filename,
                        save_format: hdr.format,
                        game_date: hdr.game_date_hint,
                        captured_at: Utc::now().to_rfc3339(),
                        file_size: hdr.size_bytes,
                        summary_json: serde_json::json!({ "is_plaintext": hdr.is_plaintext }),
                    };
                    let _ = db_watcher.record_snapshot(
                        &rec,
                        &[(
                            "save".to_string(),
                            "container".to_string(),
                            "size_bytes".to_string(),
                            hdr.size_bytes as f64,
                        )],
                    );
                }
            } else if path == game_log_watch {
                let new_lines = tail_game_log_bounded(&path, &offsets_watcher);
                for line in new_lines {
                    if let Some((et, msg)) = classify_game_log(&line) {
                        let _ = db_watcher.insert_live_event(
                            "game.log",
                            et,
                            &msg,
                            &serde_json::json!({ "raw": line }),
                        );
                        let _ = bus_watcher.send(BusEvent::LiveGameLog {
                            timestamp: Utc::now(),
                            source: "game.log".to_string(),
                            event_type: et.to_string(),
                            message: msg,
                        });
                    }
                }
            }
        }
    })
    .ok()?;

    if saves_dir.exists() {
        let _ = watcher.watch(&saves_dir, RecursiveMode::NonRecursive);
    }
    if logs_dir.exists() {
        let _ = watcher.watch(&logs_dir, RecursiveMode::NonRecursive);
    }

    // Dedicated OS threads for zero-allocation bounded byte-chunk tailing of eu5_api_sdk.log and debug.log
    // (Never touches error.log — keeps engine error log 100% pure for genuine game errors.)
    let sdk_tail_path = logs_dir.join("eu5_api_sdk.log");
    let db_sdk = db.clone();
    let bus_sdk = bus.clone();
    let ack_sdk = ack_waiter.clone();
    let _ = std::thread::Builder::new()
        .name("eu5-sdk-tailer".to_string())
        .spawn(move || {
            run_debug_log_tailer(sdk_tail_path, db_sdk, bus_sdk, ack_sdk);
        });

    let debug_tail_path = logs_dir.join("debug.log");
    let _ = std::thread::Builder::new()
        .name("eu5-debug-tailer".to_string())
        .spawn(move || {
            run_debug_log_tailer(debug_tail_path, db, bus, ack_waiter);
        });

    Some(watcher)
}

fn run_debug_log_tailer(
    path: PathBuf,
    db: Arc<StateDb>,
    bus: broadcast::Sender<BusEvent>,
    ack_waiter: Arc<BridgeAckWaiter>,
) {
    let mut offset: u64 = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let mut last_created: Option<std::time::SystemTime> =
        fs::metadata(&path).and_then(|m| m.created()).ok();
    let mut chunk_buf = vec![0u8; DEBUG_CHUNK_BYTES];
    let mut carry: Vec<u8> = Vec::with_capacity(DEBUG_MAX_CARRY_BYTES);

    loop {
        std::thread::sleep(std::time::Duration::from_millis(25));

        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let len = meta.len();
        let created = meta.created().ok();
        let rotated = match (last_created, created) {
            (Some(prev), Some(curr)) => curr != prev,
            _ => false,
        };
        if len < offset || rotated {
            // Rotating file rolled over, log truncated, or EU5 restarted
            offset = 0;
            last_created = created;
            carry.clear();
        }
        if len == offset {
            continue;
        }
        if len - offset > DEBUG_MAX_LAG_BEFORE_SKIP {
            // Avoid permanently falling behind floods
            offset = len.saturating_sub(DEBUG_SKIP_TAIL_WINDOW);
            carry.clear();
        }

        let Ok(mut f) = File::open(&path) else {
            continue;
        };
        if f.seek(SeekFrom::Start(offset)).is_err() {
            continue;
        }

        let mut read_this_tick: u64 = 0;
        while read_this_tick < DEBUG_MAX_BYTES_PER_TICK {
            let remaining = (DEBUG_MAX_BYTES_PER_TICK - read_this_tick) as usize;
            let to_read = remaining.min(chunk_buf.len());
            match f.read(&mut chunk_buf[..to_read]) {
                Ok(0) => break,
                Ok(n) => {
                    offset += n as u64;
                    read_this_tick += n as u64;
                    scan_debug_chunk(&chunk_buf[..n], &mut carry, |kind, json_val| {
                        handle_bridge_message(kind, json_val, &db, &bus, &ack_waiter);
                    });
                }
                Err(_) => break,
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BridgeMsgKind {
    Ack,
    Row,
    Evt,
}

fn handle_bridge_message(
    kind: BridgeMsgKind,
    val: JsonValue,
    db: &StateDb,
    bus: &broadcast::Sender<BusEvent>,
    ack_waiter: &BridgeAckWaiter,
) {
    match kind {
        BridgeMsgKind::Ack => {
            let req_id = val
                .get("req_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let ok = val.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
            if !req_id.is_empty() {
                ack_waiter.complete(&req_id, val.clone());
            }
            let _ = bus.send(BusEvent::BridgeAck {
                timestamp: Utc::now(),
                req_id,
                ok,
                payload: val,
            });
        }
        BridgeMsgKind::Row => {
            let req_id = val
                .get("req_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !req_id.is_empty() {
                let item = val.get("item").cloned().unwrap_or(val.clone());
                ack_waiter.push_row(req_id, item);
            }
        }
        BridgeMsgKind::Evt => {
            let ev_name = val
                .get("event")
                .and_then(|v| v.as_str())
                .unwrap_or("bridge_event")
                .to_string();
            let _ = db.insert_live_event("bridge", &ev_name, &val.to_string(), &val);
            let _ = bus.send(BusEvent::BridgeTelemetry {
                timestamp: Utc::now(),
                event: ev_name,
                payload: val,
            });
        }
    }
}

/// Scans raw byte chunks line-by-line with zero String/Vec<String> allocations for non-matching lines.
fn scan_debug_chunk<F>(chunk: &[u8], carry: &mut Vec<u8>, mut on_msg: F)
where
    F: FnMut(BridgeMsgKind, JsonValue),
{
    let mut start = 0usize;
    while let Some(rel_nl) = chunk[start..].iter().position(|&b| b == b'\n') {
        let nl = start + rel_nl;
        let segment = &chunk[start..nl];
        if carry.is_empty() {
            inspect_debug_line(segment, &mut on_msg);
        } else {
            if carry.len() < DEBUG_MAX_CARRY_BYTES {
                let take = segment.len().min(DEBUG_MAX_CARRY_BYTES - carry.len());
                carry.extend_from_slice(&segment[..take]);
            }
            inspect_debug_line(carry, &mut on_msg);
            carry.clear();
        }
        start = nl + 1;
    }

    if start < chunk.len() {
        let tail = &chunk[start..];
        if carry.len() + tail.len() <= DEBUG_MAX_CARRY_BYTES {
            carry.extend_from_slice(tail);
        } else if tail.len() <= DEBUG_MAX_CARRY_BYTES {
            carry.clear();
            carry.extend_from_slice(tail);
        } else {
            // Line exceeds carry cap; keep only its tail to avoid unbounded growth
            carry.clear();
            let keep_from = tail.len() - DEBUG_MAX_CARRY_BYTES;
            carry.extend_from_slice(&tail[keep_from..]);
        }
    }
}

fn strip_test_log_and_pdx_markup(s: &str) -> String {
    let trimmed = s.trim();
    let without_suffix = if let Some(pos) = trimmed.find("][DATE]") {
        &trimmed[..pos]
    } else {
        trimmed
    };
    // Strip Paradox inline rich-text tooltip control sequences (\x15TOOLTIP:... \x15L;V; TEXT\x15!\x15!)
    // and any raw ASCII control byte < 0x20 that violates RFC 8259 JSON strings.
    let bytes = without_suffix.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x15 {
            i += 1;
            if i < bytes.len() && bytes[i] == b'!' {
                i += 1;
                continue;
            }
            if bytes[i..].starts_with(b"TOOLTIP:") {
                // Skip until next 0x15
                while i < bytes.len() && bytes[i] != 0x15 {
                    i += 1;
                }
                continue;
            }
            if i < bytes.len() && (bytes[i] == b'L' || bytes[i] == b'V' || bytes[i] == b'T') {
                // Skip style prefixes like `L;V; ` or `L; `
                while i < bytes.len() && (bytes[i].is_ascii_uppercase() || bytes[i] == b';') {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b' ' {
                    i += 1;
                }
                continue;
            }
            // Unknown 0x15 tag: skip until space or next 0x15
            while i < bytes.len() && bytes[i] != b' ' && bytes[i] != 0x15 {
                i += 1;
            }
            continue;
        }
        if bytes[i] < 0x20 {
            i += 1;
            continue;
        }
        let ch_start = i;
        i += 1;
        while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
            i += 1;
        }
        out.push_str(&without_suffix[ch_start..i]);
    }
    out
}

fn inspect_debug_line<F>(line: &[u8], on_msg: &mut F)
where
    F: FnMut(BridgeMsgKind, JsonValue),
{
    if let Some(pos) = find_subslice(line, BRIDGE_ACK_PREFIX.as_bytes()) {
        let rest = &line[pos + BRIDGE_ACK_PREFIX.len()..];
        let s = String::from_utf8_lossy(rest);
        let cleaned = strip_test_log_and_pdx_markup(&s);
        if let Ok(val) = serde_json::from_str::<JsonValue>(&cleaned) {
            on_msg(BridgeMsgKind::Ack, val);
        }
    } else if let Some(pos) = find_subslice(line, BRIDGE_ROW_PREFIX.as_bytes()) {
        let rest = &line[pos + BRIDGE_ROW_PREFIX.len()..];
        let s = String::from_utf8_lossy(rest);
        let cleaned = strip_test_log_and_pdx_markup(&s);
        if let Ok(val) = serde_json::from_str::<JsonValue>(&cleaned) {
            on_msg(BridgeMsgKind::Row, val);
        }
    } else if let Some(pos) = find_subslice(line, BRIDGE_EVT_PREFIX.as_bytes()) {
        let rest = &line[pos + BRIDGE_EVT_PREFIX.len()..];
        let s = String::from_utf8_lossy(rest);
        let cleaned = strip_test_log_and_pdx_markup(&s);
        if let Ok(val) = serde_json::from_str::<JsonValue>(&cleaned) {
            on_msg(BridgeMsgKind::Evt, val);
        }
    }
}

#[inline]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let mut i = 0usize;
    let limit = haystack.len() - needle.len();
    while i <= limit {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn tail_game_log_bounded(path: &Path, offsets: &Mutex<HashMap<PathBuf, u64>>) -> Vec<String> {
    let Ok(meta) = fs::metadata(path) else {
        return Vec::new();
    };
    let len = meta.len();
    let start = {
        let map = offsets.lock();
        let prev = map.get(path).copied().unwrap_or(len);
        if len < prev {
            0
        } else if len - prev > GAME_LOG_MAX_READ_BYTES {
            len - GAME_LOG_MAX_READ_BYTES
        } else {
            prev
        }
    };
    if len == start {
        return Vec::new();
    }
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if f.take(GAME_LOG_MAX_READ_BYTES).read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    {
        let mut map = offsets.lock();
        map.insert(path.to_path_buf(), start + buf.len() as u64);
    }
    let text = String::from_utf8_lossy(&buf);
    text.lines().map(|l| l.to_string()).collect()
}

fn classify_game_log(line: &str) -> Option<(&'static str, String)> {
    if let Some((_, rest)) = line.split_once("]: ") {
        if rest.starts_with("CIVIL WAR:") {
            return Some(("civil_war", rest.trim().to_string()));
        }
        if rest.starts_with("REVOLT:") {
            return Some(("revolt", rest.trim().to_string()));
        }
        if rest.starts_with("WAR:") {
            return Some(("war", rest.trim().to_string()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_debug_chunks_across_boundaries_with_noise() {
        let noise = "[20:49:10][jomini_trigger.cpp:102]: Adding trigger after PostInitAndValidate\n";
        let ack_part1 = "[20:49:10][jomini_effect_impl.cpp:479]: @@EU5API_ACK:{\"req_id\":\"ab";
        let ack_part2 = "c123\",\"ok\":true,\"name\":\"泰帕纳\"}\r\n";
        let evt = "[20:49:11][jomini_effect_impl.cpp:479]: @@EU5API_EVT:{\"event\":\"gui_boot\",\"ok\":true}\n";

        let mut carry = Vec::new();
        let mut seen = Vec::new();

        let chunk1 = format!("{noise}{noise}{ack_part1}");
        scan_debug_chunk(chunk1.as_bytes(), &mut carry, |kind, val| {
            seen.push((kind, val));
        });
        assert!(seen.is_empty());

        let chunk2 = format!("{ack_part2}{noise}{evt}");
        scan_debug_chunk(chunk2.as_bytes(), &mut carry, |kind, val| {
            seen.push((kind, val));
        });

        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, BridgeMsgKind::Ack);
        assert_eq!(seen[0].1.get("req_id").and_then(|v| v.as_str()), Some("abc123"));
        assert_eq!(seen[0].1.get("name").and_then(|v| v.as_str()), Some("泰帕纳"));
        assert_eq!(seen[1].0, BridgeMsgKind::Evt);
        assert_eq!(seen[1].1.get("event").and_then(|v| v.as_str()), Some("gui_boot"));
        assert!(carry.is_empty());
    }

    #[test]
    fn ack_waiter_classify_and_oversized_malformed_lines() {
        let waiter = BridgeAckWaiter::default();
        let mut rx = waiter.register("r1".into());
        waiter.complete("unknown", serde_json::json!({}));
        assert!(rx.try_recv().is_err());
        waiter.complete("r1", serde_json::json!({"ok": true}));
        assert_eq!(rx.try_recv().unwrap()["ok"], true);

        assert_eq!(classify_game_log("[12:00][x.cpp:1]: WAR: A declared war on B").unwrap().0, "war");
        assert_eq!(classify_game_log("[12:00][x.cpp:1]: REVOLT: R against C").unwrap().0, "revolt");
        assert_eq!(classify_game_log("[12:00][x.cpp:1]: CIVIL WAR: A against B").unwrap().0, "civil_war");
        assert!(classify_game_log("[12:00][x.cpp:1]: Normal info line").is_none());

        // Malformed JSON and oversized >16KB partial line do not panic or grow carry past cap
        let mut carry = Vec::new();
        let mut count = 0usize;
        let bad = format!("@@EU5API_ACK:{{not_json}}\n{}", "x".repeat(DEBUG_MAX_CARRY_BYTES + 2048));
        scan_debug_chunk(bad.as_bytes(), &mut carry, |_, _| count += 1);
        assert_eq!(count, 0);
        assert!(carry.len() <= DEBUG_MAX_CARRY_BYTES);
    }

    #[test]
    fn aggregates_multi_row_telemetry_into_ack_and_cleans_on_cancel() {
        let waiter = BridgeAckWaiter::default();
        let mut rx = waiter.register("q1".into());
        waiter.push_row("q1", serde_json::json!({"tag": "london", "dev": "36"}));
        waiter.push_row("q1", serde_json::json!({"tag": "bristol", "dev": "29"}));
        // Unregistered request rows are ignored safely
        waiter.push_row("stale", serde_json::json!({"tag": "x"}));

        let mut carry = Vec::new();
        let mut seen_kinds = Vec::new();
        let line = "[11:28:08][jomini_effect_impl.cpp:495]: @@EU5API_ROW:{\"req_id\":\"q1\",\"item\":{\"tag\":\"york\",\"dev\":\"20\"}}\n";
        scan_debug_chunk(line.as_bytes(), &mut carry, |kind, val| {
            seen_kinds.push(kind);
            if kind == BridgeMsgKind::Row {
                let rid = val["req_id"].as_str().unwrap();
                waiter.push_row(rid, val["item"].clone());
            }
        });
        assert_eq!(seen_kinds, vec![BridgeMsgKind::Row]);

        waiter.complete("q1", serde_json::json!({"req_id": "q1", "ok": true}));
        let out = rx.try_recv().unwrap();
        let rows = out["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["tag"], "london");
        assert_eq!(rows[2]["tag"], "york");

        // Cancel clears pending and rows cleanly
        let _rx2 = waiter.register("q2".into());
        waiter.push_row("q2", serde_json::json!({"a": 1}));
        waiter.cancel("q2");
        assert!(!waiter.pending.lock().contains_key("q2"));
        assert!(!waiter.rows.lock().contains_key("q2"));

        // Parses dedicated test_log format with trailing ][DATE][1337] and Paradox 0x15 tooltip markup
        let mut carry2 = Vec::new();
        let mut parsed = Vec::new();
        let tl = "[TEST_NAME][eu5_api][CUSTOM_MESSAGE][@@EU5API_ACK:{\"req_id\":\"t1\",\"ok\":true,\"tag\":\"ENG\",\"ruler\":\"\x15TOOLTIP:CHARACTER,97 \x15L; 国王爱德华III金雀花\x15!\x15!\",\"max_control\":\"\x15TOOLTIP:MAX_CONTROL,1679 \x15L;V; 55.36%\x15!\x15!\"}][DATE][1337]\n";
        scan_debug_chunk(tl.as_bytes(), &mut carry2, |kind, val| {
            parsed.push((kind, val));
        });
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, BridgeMsgKind::Ack);
        assert_eq!(parsed[0].1["tag"], "ENG");
        assert_eq!(parsed[0].1["ruler"], "国王爱德华III金雀花");
        assert_eq!(parsed[0].1["max_control"], "55.36%");
    }
}
