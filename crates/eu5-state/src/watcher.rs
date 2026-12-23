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
const EVENT_TITLE_PREFIX: &str = "@@EU5_TITLE:";
const EVENT_CHOICE_PREFIX: &str = "@@EU5_CHOICE:";
/// Shared with the generated GUI. A visible option can reuse a different
/// event's key (e.g. castilian_civil_war.300 uses .200.join_war).
pub const DIALOG_CHOICE_KEYS: &[&str] = &[
    "a", "b", "c", "d", "e", "f", "g", "h", "close",
    "join_war", "mercs", "gold", "coward",
];
const MAX_DIALOG_CHOICES: usize = 16;
const MAX_CHOICE_CHARS: usize = 512;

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

    // Seed only complete lines. A line still being written at startup will be
    // read by the same cursor on the next notification, even with a warm DB.
    let game_log_path = logs_dir.join("game.log");
    let mut game_log = GameLogCursor::default();
    let seed = game_log.read_complete_lines(&game_log_path, 256 * 1024);
    if let Ok(existing) = db.recent_events(1) {
        if existing.is_empty() {
            for line in seed.iter().skip(seed.len().saturating_sub(30)) {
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

    // notify watcher handles ONLY *.eu5 save updates and game.log (never debug.log)
    let db_watcher = db.clone();
    let bus_watcher = bus.clone();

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
            } else if path == game_log_path {
                let new_lines = game_log.read_complete_lines(&path, GAME_LOG_MAX_READ_BYTES);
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

struct DebugLogCursor {
    offset: u64,
    created: Option<std::time::SystemTime>,
    carry: Vec<u8>,
}

impl DebugLogCursor {
    fn at_end(meta: Option<fs::Metadata>) -> Self {
        Self {
            offset: meta.as_ref().map_or(0, fs::Metadata::len),
            created: meta.and_then(|m| m.created().ok()),
            carry: Vec::with_capacity(DEBUG_MAX_CARRY_BYTES),
        }
    }

    fn observe(&mut self, len: u64, created: Option<std::time::SystemTime>) {
        let rotated = matches!((self.created, created), (Some(old), Some(new)) if old != new);
        if len < self.offset || rotated {
            self.offset = 0;
            self.carry.clear();
        }
        // The server often starts before EU5 creates the SDK log. Remember
        // that first file too, so a larger replacement starts at byte zero.
        self.created = created;
        if len - self.offset > DEBUG_MAX_LAG_BEFORE_SKIP {
            self.offset = len.saturating_sub(DEBUG_SKIP_TAIL_WINDOW);
            self.carry.clear();
        }
    }

    fn drain<F>(
        &mut self,
        file: &mut File,
        len: u64,
        chunk: &mut [u8],
        on_msg: &mut F,
    ) -> std::io::Result<()>
    where
        F: FnMut(BridgeMsgKind, JsonValue),
    {
        file.seek(SeekFrom::Start(self.offset))?;
        let end = len.min(self.offset.saturating_add(DEBUG_MAX_BYTES_PER_TICK));
        while self.offset < end {
            let size = ((end - self.offset) as usize).min(chunk.len());
            let n = file.read(&mut chunk[..size])?;
            if n == 0 {
                break;
            }
            if self.offset == 0 && !self.carry.is_empty() && chunk[..n].starts_with(b"[TEST_NAME]") {
                // The next file begins with its own record. A missing newline
                // on the old one must not swallow the first fresh message.
                inspect_debug_line(&self.carry, &mut *on_msg);
                self.carry.clear();
            }
            self.offset += n as u64;
            scan_debug_chunk(&chunk[..n], &mut self.carry, &mut *on_msg);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LogVersion {
    len: u64,
    created: Option<std::time::SystemTime>,
    modified: Option<std::time::SystemTime>,
}

impl From<&fs::Metadata> for LogVersion {
    fn from(meta: &fs::Metadata) -> Self {
        Self { len: meta.len(), created: meta.created().ok(), modified: meta.modified().ok() }
    }
}

fn log_metadata(path: &Path) -> std::io::Result<Option<fs::Metadata>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn open_shared_log(path: &Path) -> std::io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Allow EU5 to write, rename or delete the file during this short read.
        options.share_mode(0x1 | 0x2 | 0x4);
    }
    options.open(path)
}

struct DebugLogTailer {
    cursor: DebugLogCursor,
    archive: Option<PathBuf>,
    seen_archive: Option<LogVersion>,
}

impl DebugLogTailer {
    fn at_end(path: &Path) -> std::io::Result<Self> {
        let archive = (path.file_name().is_some_and(|name| name == "eu5_api_sdk.log"))
            .then(|| path.with_extension("1.log"));
        // A server restart must not import archived events or old ACKs.
        let seen_archive = match &archive {
            Some(p) => log_metadata(p)?.as_ref().map(LogVersion::from),
            None => None,
        };
        let cursor = DebugLogCursor::at_end(log_metadata(path)?);
        if let Some(p) = &archive {
            // Both baselines must describe the same generation, even if the
            // server starts in the middle of a rename.
            if log_metadata(p)?.as_ref().map(LogVersion::from) != seen_archive {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
        }
        Ok(Self { cursor, archive, seen_archive })
    }

    fn poll<F>(&mut self, path: &Path, chunk: &mut [u8], mut on_msg: F) -> std::io::Result<()>
    where
        F: FnMut(BridgeMsgKind, JsonValue),
    {
        let active = log_metadata(path)?;
        if let Some(archive) = &self.archive {
            let version = log_metadata(archive)?.as_ref().map(LogVersion::from);
            if let Some(version) = version.filter(|v| Some(*v) != self.seen_archive) {
                // A single engine update can write some countries to the old
                // SDK file, rename it, then put the rest and the ACK in the new
                // file. Never reset the old offset until its suffix is consumed.
                let mut file = open_shared_log(archive)?;
                if LogVersion::from(&file.metadata()?) != version {
                    return Ok(()); // Changed under us. Retry from the old offset.
                }
                // NTFS may give the renamed file the previous .1.log creation
                // time (file tunnelling). The cursor already belongs to this
                // generation, so only a truncation invalidates its offset.
                self.cursor.observe(version.len, self.cursor.created);
                self.cursor.drain(&mut file, version.len, chunk, &mut on_msg)?;
                if self.cursor.offset == version.len {
                    self.seen_archive = Some(version);
                    self.cursor.offset = 0;
                    self.cursor.created = None;
                    // Preserve any partial UTF-8 or JSON record across rotation.
                }
                return Ok(());
            }
        }
        let Some(meta) = active else {
            // Between rename and creation, the only copy of unread SDK bytes
            // may be in .1.log, which Windows can temporarily deny us access to.
            if self.archive.is_none() {
                self.cursor.observe(0, None);
            }
            return Ok(());
        };
        if meta.len() == self.cursor.offset && meta.created().ok() == self.cursor.created {
            return Ok(());
        }
        let mut file = open_shared_log(path)?;
        let meta = file.metadata()?;
        if let Some(archive) = &self.archive {
            // Check again after opening. If the name changed between stat and
            // open, this handle may already point to the next generation.
            let version = log_metadata(archive)?.as_ref().map(LogVersion::from);
            if version.is_some() && version != self.seen_archive {
                return Ok(());
            }
        }
        self.cursor.observe(meta.len(), meta.created().ok());
        self.cursor.drain(&mut file, meta.len(), chunk, &mut on_msg)
    }
}

fn run_debug_log_tailer(
    path: PathBuf,
    db: Arc<StateDb>,
    bus: broadcast::Sender<BusEvent>,
    ack_waiter: Arc<BridgeAckWaiter>,
) {
    let interval = std::time::Duration::from_millis(25);
    let mut tailer = loop {
        match DebugLogTailer::at_end(&path) {
            Ok(tailer) => break tailer,
            Err(_) => std::thread::sleep(interval),
        }
    };
    let mut chunk_buf = vec![0u8; DEBUG_CHUNK_BYTES];

    loop {
        std::thread::sleep(interval);
        // Transient sharing violations are retried with the same cursor.
        let _ = tailer.poll(&path, &mut chunk_buf, |kind, json_val| {
            handle_bridge_message(kind, json_val, &db, &bus, &ack_waiter);
        });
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

// Retain the newest bytes across reads, including a marker split between chunks.
fn append_debug_tail(carry: &mut Vec<u8>, segment: &[u8]) {
    let room = DEBUG_MAX_CARRY_BYTES - carry.len();
    if segment.len() > room {
        // Once a raw title starts, the JSON is already complete. Keep that
        // header even if a malformed title spans many chunks.
        if find_subslice(carry, EVENT_TITLE_PREFIX.as_bytes()).is_some()
            || find_subslice(&segment[..room], EVENT_TITLE_PREFIX.as_bytes()).is_some()
        {
            carry.extend_from_slice(&segment[..room]);
            return;
        }
    }
    let tail = &segment[segment.len().saturating_sub(DEBUG_MAX_CARRY_BYTES)..];
    let excess = (carry.len() + tail.len()).saturating_sub(DEBUG_MAX_CARRY_BYTES);
    if excess > 0 {
        carry.drain(..excess);
    }
    carry.extend_from_slice(tail);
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
            append_debug_tail(carry, segment);
            inspect_debug_line(carry, &mut on_msg);
            carry.clear();
        }
        start = nl + 1;
    }

    if start < chunk.len() {
        append_debug_tail(carry, &chunk[start..]);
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

// Choice labels are raw GUI strings, not JSON. Preserve their tooltips and
// embedded pipes, but never infer a selectable key from the label itself.
fn parse_dialog_choices<'a>(raw_title: &'a str, val: &mut JsonValue) -> &'a str {
    if val["event"] != "dialog_opened"
        || !matches!(val["window"].as_str(), Some("standard" | "expedition" | "omen"))
        || val.get("target").is_some_and(|target| target != "event")
    {
        return raw_title;
    }
    let Some((title, choices)) = raw_title.split_once(EVENT_CHOICE_PREFIX) else {
        return raw_title;
    };
    use self::DIALOG_CHOICE_KEYS as KEYS;
    let mut counts = [0u8; KEYS.len()];
    let mut rows = Vec::new();
    for choice in choices.split(EVENT_CHOICE_PREFIX) {
        let Some((key, text)) = choice.split_once('|') else { continue };
        let index = KEYS.iter().position(|&allowed| allowed == key);
        // Count even the rows beyond the display limit. A duplicate makes
        // every occurrence ambiguous, including the first one.
        if let Some(i) = index {
            counts[i] = counts[i].saturating_add(1);
        }
        if rows.len() < MAX_DIALOG_CHOICES && !text.trim().is_empty() {
            rows.push((index, text));
        }
    }
    if rows.is_empty() {
        return title;
    }
    let mut options: Vec<_> = val["options"].as_str().unwrap_or_default()
        .split(',').map(str::trim).filter(|s| !s.is_empty())
        .filter(|s| !KEYS.iter().enumerate().any(|(i, key)| key == s && counts[i] > 1))
        .collect();
    let mut parsed = Vec::with_capacity(rows.len());
    for (index, text) in rows {
        let key = index.filter(|&i| counts[i] == 1).map(|i| KEYS[i]);
        if let Some(k) = key {
            if !options.contains(&k) {
                options.push(k);
            }
        }
        let text: String = text.chars().take(MAX_CHOICE_CHARS).collect();
        parsed.push(serde_json::json!({"key": key, "text": text}));
    }
    val["options"] = JsonValue::String(options.join(","));
    val["choices"] = JsonValue::Array(parsed);
    title
}

fn inspect_debug_line<F>(line: &[u8], on_msg: &mut F)
where
    F: FnMut(BridgeMsgKind, JsonValue),
{
    // Only the first marker determines the record type. A raw title may
    // itself contain quotes, braces or text resembling another message.
    let Some(pos) = find_subslice(line, b"@@EU5API_") else { return };
    let record = &line[pos..];
    let (kind, rest) = if let Some(rest) = record.strip_prefix(BRIDGE_EVT_PREFIX.as_bytes()) {
        (BridgeMsgKind::Evt, rest)
    } else if let Some(rest) = record.strip_prefix(BRIDGE_ACK_PREFIX.as_bytes()) {
        (BridgeMsgKind::Ack, rest)
    } else if let Some(rest) = record.strip_prefix(BRIDGE_ROW_PREFIX.as_bytes()) {
        (BridgeMsgKind::Row, rest)
    } else {
        return;
    };
    let raw = String::from_utf8_lossy(rest);
    let body = raw.split_once("][DATE]").map_or(raw.trim_end_matches('\r'), |(body, _)| body);
    // Separate the raw suffix before stripping Paradox markup from JSON.
    let (json, title) = match body.split_once(EVENT_TITLE_PREFIX) {
        Some((json, title)) if kind == BridgeMsgKind::Evt && json.trim_end().ends_with('}') => {
            (json, Some(title))
        }
        _ => (body, None),
    };
    let cleaned = strip_test_log_and_pdx_markup(json);
    let Ok(mut val) = serde_json::from_str::<JsonValue>(&cleaned) else { return };
    if let Some(title) = title {
        let title = strip_test_log_and_pdx_markup(parse_dialog_choices(title, &mut val));
        let title = title.trim();
        if !title.is_empty() {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("title".into(), JsonValue::String(title.chars().take(256).collect()));
            }
        }
    }
    on_msg(kind, val);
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

#[derive(Default)]
struct GameLogCursor {
    offset: u64,
    created: Option<std::time::SystemTime>,
}

impl GameLogCursor {
    fn read_complete_lines(&mut self, path: &Path, limit: u64) -> Vec<String> {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) => {
                if err.kind() == std::io::ErrorKind::NotFound {
                    *self = Self::default();
                }
                return Vec::new();
            }
        };
        let created = meta.created().ok();
        let rotated = matches!((self.created, created), (Some(old), Some(new)) if old != new);
        self.created = created;
        if rotated || meta.len() < self.offset {
            self.offset = 0;
        }
        if meta.len() == self.offset {
            return Vec::new();
        }
        // If the bound cuts into a line, skip its suffix. Include the preceding
        // byte to preserve a line that starts exactly at the window boundary.
        let skipped = meta.len() - self.offset > limit;
        let start = if skipped { meta.len() - limit - 1 } else { self.offset };
        let Ok(mut f) = File::open(path) else {
            return Vec::new();
        };
        let mut buf = Vec::new();
        if f.seek(SeekFrom::Start(start)).is_err()
            || f.take(meta.len() - start).read_to_end(&mut buf).is_err()
        {
            return Vec::new();
        }
        // Notifications may split a UTF-8 character, a CRLF or a whole record.
        // Leave the unfinished bytes on disk and re-read them on the next append.
        let Some(last) = buf.iter().rposition(|&b| b == b'\n') else {
            return Vec::new();
        };
        self.offset = start + last as u64 + 1;
        let lines = String::from_utf8_lossy(&buf[..=last]);
        lines.lines().skip(usize::from(skipped)).map(str::to_owned).collect()
    }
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
        // These are world notifications, not necessarily events for the player.
        // Keep both starts and ends verbatim, including country and location names.
        for (prefix, kind) in [
            ("SITUATION:", "situation"),
            ("DISASTER:", "disaster"),
            ("COLONISATION:", "colonisation"),
        ] {
            if rest.strip_prefix(prefix).is_some_and(|text| !text.trim().is_empty()) {
                return Some((kind, rest.trim().to_owned()));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_log_created_late_tracks_only_complete_utf8_lines() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("eu5-{}.log", uuid::Uuid::new_v4()));
        let mut cursor = GameLogCursor::default();
        assert!(cursor.read_complete_lines(&path, 256).is_empty());
        let first = "[09:09:01][country.cpp:6354]: DISASTER: twilight_of_the_tsardom starts in BUL";
        let next = "[09:09:00][situation_manager.cpp:384]: SITUATION: 南北朝时代 starts on 1337年5月1日";
        let split = next.find('南').unwrap() + 1;
        let mut file = File::create_new(&path).unwrap();
        writeln!(file, "{first}").unwrap();
        file.write_all(&next.as_bytes()[..split]).unwrap();
        assert_eq!(cursor.read_complete_lines(&path, 256), [first]);
        assert!(cursor.read_complete_lines(&path, 256).is_empty());
        file.write_all(&next.as_bytes()[split..]).unwrap();
        file.write_all(b"\r").unwrap();
        assert!(cursor.read_complete_lines(&path, 256).is_empty());
        file.write_all(b"\n").unwrap();
        assert_eq!(cursor.read_complete_lines(&path, 256), [next]);
        assert!(cursor.read_complete_lines(&path, 256).is_empty());
        drop(file);
        fs::write(&path, b"replacement\n").unwrap();
        assert_eq!(cursor.read_complete_lines(&path, 256), ["replacement"]);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn game_log_seed_skips_cut_prefix_and_preserves_unfinished_tail() {
        let path = std::env::temp_dir().join(format!("eu5-{}.log", uuid::Uuid::new_v4()));
        fs::write(&path, "舊的資料\ncomplete\npart").unwrap();
        let mut cursor = GameLogCursor::default();
        let limit = "complete\npart".len() as u64;
        assert_eq!(cursor.read_complete_lines(&path, limit), ["complete"]);
        let mut inside = GameLogCursor::default();
        assert_eq!(inside.read_complete_lines(&path, limit + 2), ["complete"]);
        assert_eq!(cursor.offset, "舊的資料\ncomplete\n".len() as u64);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn game_log_world_events_preserve_starts_and_ends() {
        for (kind, message) in [
            ("situation", "SITUATION: 南北朝时代 starts on 1337年5月1日"),
            ("disaster", "DISASTER: twilight_of_the_tsardom starts in BUL"),
            ("colonisation", "COLONISATION: 瑞典 starts colonising 萨塔昆塔"),
            ("situation", "SITUATION: 南北朝时代 ends"),
            ("situation", "SITUATION: 南北朝时代 ends on 1340年6月28日"),
            ("disaster", "DISASTER: twilight_of_the_tsardom ends in BUL"),
            ("colonisation", "COLONISATION: 瑞典 finishes colonising 萨塔昆塔"),
        ] {
            let line = format!("[09:08:56][x.cpp:366]: {message}");
            assert_eq!(classify_game_log(&line), Some((kind, message.to_owned())));
        }
        assert!(classify_game_log("[09:08:56][x.cpp:1]: message about DISASTER: example").is_none());
        assert!(classify_game_log("[09:08:56][x.cpp:1]: DISASTER: ").is_none());
    }

    #[test]
    fn event_title_is_raw_text_after_json_and_optional() {
        let mut seen = Vec::new();
        let mut carry = Vec::new();
        let event = r#"@@EU5API_EVT:{"event":"dialog_opened","event_key":"flavor.1","date":"1337"}"#;
        for title in [
            "@@EU5_TITLE:\x15TOOLTIP:TEST,1 \x15L; 議會「A」與 \"B\"\x15!\x15!",
            "@@EU5_TITLE:@@EU5API_ACK:{not json",
            "@@EU5_TITLE:\x15TOOLTIP:truncated",
            "",
            &format!("@@EU5_TITLE:{}", "國".repeat(6000)),
        ] {
            let line = format!("[CUSTOM_MESSAGE][{event}{title}][DATE][1337]\r\n");
            for chunk in line.as_bytes().chunks(11) {
                scan_debug_chunk(chunk, &mut carry, |kind, val| {
                    assert_eq!(kind, BridgeMsgKind::Evt);
                    assert_eq!(val["event_key"], "flavor.1");
                    seen.push(val);
                });
            }
        }
        assert_eq!(seen.len(), 5);
        assert_eq!(seen[0]["title"], "議會「A」與 \"B\"");
        assert_eq!(seen[1]["title"], "@@EU5API_ACK:{not json");
        assert!(seen[2].get("title").is_none());
        assert!(seen[3].get("title").is_none());
        assert_eq!(seen[4]["title"], "國".repeat(256));
    }

    fn dialog_sample(window: &str, target: &str, suffix: &str) -> JsonValue {
        let header = serde_json::json!({
            "event": "dialog_opened", "target": target, "window": window, "options": "default"
        });
        let line = format!("[CUSTOM_MESSAGE][@@EU5API_EVT:{header}@@EU5_TITLE:{suffix}][DATE][1337]\r\n");
        let mut carry = Vec::new();
        let mut seen = Vec::new();
        for chunk in line.as_bytes().chunks(7) {
            scan_debug_chunk(chunk, &mut carry, |kind, val| {
                assert_eq!(kind, BridgeMsgKind::Evt);
                seen.push(val);
            });
        }
        assert_eq!(seen.len(), 1);
        seen.pop().unwrap()
    }

    #[test]
    fn dialog_choices_preserve_visible_labels_and_only_expose_unique_keys() {
        let label = "\x15TOOLTIP:GAME_CONCEPT,manpower \x15L; 人力 | \"Reserve\"\x15!\x15!";
        let title = format!("Military Menu@@EU5_CHOICE:a|{label}@@EU5_CHOICE:unknown|其他@@EU5_CHOICE:close|Close Menu");
        for window in ["standard", "expedition", "omen"] {
            let val = dialog_sample(window, "event", &title);
            assert_eq!(val["title"], "Military Menu");
            assert_eq!(val["options"], "default,a,close");
            assert_eq!(val["choices"], serde_json::json!([
                {"key":"a","text":label}, {"key":null,"text":"其他"}, {"key":"close","text":"Close Menu"}
            ]));
        }
        let val = dialog_sample("standard", "event", concat!(
            "Test@@EU5_CHOICE:b|First@@EU5_CHOICE:i|Outside range@@EU5_CHOICE:b|Second",
            "@@EU5_CHOICE:bad@@EU5_CHOICE:c|@@EU5_CHOICE:h|Last"
        ));
        assert_eq!(val["options"], "default,h");
        assert_eq!(val["choices"], serde_json::json!([
            {"key":null,"text":"First"}, {"key":null,"text":"Outside range"},
            {"key":null,"text":"Second"}, {"key":"h","text":"Last"}
        ]));
    }

    #[test]
    fn castilian_intervention_options_use_live_suffixes_only() {
        let val = dialog_sample("standard", "event", concat!(
            "卡斯蒂利亚内战@@EU5_CHOICE:join_war|參戰@@EU5_CHOICE:mercs|志願軍",
            "@@EU5_CHOICE:gold|資助@@EU5_CHOICE:coward|拒絕"
        ));
        assert_eq!(val["options"], "default,join_war,mercs,gold,coward");
        assert_eq!(val["choices"][1]["key"], "mercs");
        let val = dialog_sample("standard", "event", concat!(
            "War@@EU5_CHOICE:gold|First@@EU5_CHOICE:gold|Second@@EU5_CHOICE:coward|No"
        ));
        assert_eq!(val["options"], "default,coward");
        assert!(val["choices"][0]["key"].is_null());
        assert!(val["choices"][1]["key"].is_null());
    }

    #[test]
    fn dialog_choices_are_bounded_and_ignored_on_other_windows() {
        let literal = "News@@EU5_CHOICE:a|literal";
        for (window, target) in [
            ("message", "message"), ("battle", "message"), ("age", "event"), ("standard", "message"),
        ] {
            let val = dialog_sample(window, target, literal);
            assert_eq!(val["title"], literal);
            assert_eq!(val["options"], "default");
            assert!(val.get("choices").is_none());
        }
        let suffix = format!(
            "Title@@EU5_CHOICE:a|{}{}@@EU5_CHOICE:a|Duplicate beyond limit",
            "國".repeat(MAX_CHOICE_CHARS + 10),
            "@@EU5_CHOICE:unknown|Other".repeat(MAX_DIALOG_CHOICES),
        );
        let val = dialog_sample("standard", "event", &suffix);
        assert_eq!(val["choices"].as_array().unwrap().len(), MAX_DIALOG_CHOICES);
        assert_eq!(val["choices"][0]["text"], "國".repeat(MAX_CHOICE_CHARS));
        assert!(val["choices"][0]["key"].is_null());
        assert_eq!(val["options"], "default");
    }

    #[test]
    fn log_created_after_startup_rotates_even_when_new_log_is_larger() {
        let mut cursor = DebugLogCursor::at_end(None);
        let first = std::time::UNIX_EPOCH;
        let next = first + std::time::Duration::from_secs(1);
        cursor.observe(64, Some(first));
        cursor.offset = 64;
        cursor.carry.extend_from_slice(b"unfinished");
        cursor.observe(80, Some(first));
        assert_eq!(cursor.offset, 64);
        assert_eq!(cursor.carry, b"unfinished");
        cursor.observe(128, Some(next));
        assert_eq!(cursor.offset, 0);
        assert!(cursor.carry.is_empty());
        cursor.offset = 128;
        cursor.observe(32, Some(next));
        assert_eq!(cursor.offset, 0);
        // A missing file also resets the offset without creation-time support.
        cursor.offset = 32;
        cursor.observe(0, None);
        cursor.observe(128, None);
        assert_eq!(cursor.offset, 0);
    }

    struct TempSdkLog(PathBuf);

    impl TempSdkLog {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("eu5-sdk-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir.join("eu5_api_sdk.log"))
        }
    }

    impl Drop for TempSdkLog {
        fn drop(&mut self) {
            for ext in ["log", "1.log", "2.log"] {
                let _ = fs::remove_file(self.0.with_extension(ext));
            }
            let _ = fs::remove_dir(self.0.parent().unwrap());
        }
    }

    fn sdk_country(tag: &str) -> String {
        format!(
            "[TEST_NAME][eu5_api][CUSTOM_MESSAGE][@@EU5API_EVT:{{\"event\":\"bench_country\",\"date\":\"1365年12月3日\",\"tag\":\"{tag}\"}}][DATE][1365]\r\n"
        )
    }

    fn read_sdk(tailer: &mut DebugLogTailer, path: &Path) -> Vec<(BridgeMsgKind, String)> {
        let mut seen = Vec::new();
        for _ in 0..3 {
            tailer.poll(path, &mut [0; 29], |kind, value| {
                let key = if kind == BridgeMsgKind::Ack { "req_id" } else { "tag" };
                seen.push((kind, value[key].as_str().unwrap().to_owned()));
            }).unwrap();
        }
        seen
    }

    #[test]
    fn sdk_rotation_drains_old_batch_before_new_countries_and_ack_once() {
        use std::io::Write;
        let tmp = TempSdkLog::new();
        let path = &tmp.0;
        let archive = path.with_extension("1.log");
        fs::write(&archive, sdk_country("ARCHIVED")).unwrap();
        fs::write(path, sdk_country("OLD")).unwrap();
        let mut tailer = DebugLogTailer::at_end(path).unwrap();
        // Reproduce the 1365-12-03 campaign batch written in one polling interval.
        let tags = ["TEY", "FRA", "KOR", "ONO", "ENG", "ASK", "YUA"];
        let mut writer = fs::OpenOptions::new().append(true).open(path).unwrap();
        for tag in &tags[..4] {
            writer.write_all(sdk_country(tag).as_bytes()).unwrap();
        }
        drop(writer);
        fs::rename(&archive, path.with_extension("2.log")).unwrap();
        fs::rename(path, &archive).unwrap();
        let mut fresh = tags[4..].iter().map(|t| sdk_country(t)).collect::<String>();
        fresh.push_str("[CUSTOM_MESSAGE][@@EU5API_ACK:{\"ok\":true,\"req_id\":\"abc\"}][DATE][1365]\r\n");
        fs::write(path, fresh).unwrap();
        let mut expected: Vec<_> = tags.iter().map(|t| (BridgeMsgKind::Evt, t.to_string())).collect();
        expected.push((BridgeMsgKind::Ack, "abc".to_owned()));
        assert_eq!(read_sdk(&mut tailer, path), expected);
        let mut restarted = DebugLogTailer::at_end(path).unwrap();
        assert!(read_sdk(&mut restarted, path).is_empty());
    }

    #[test]
    fn sdk_rotation_preserves_new_record_after_unterminated_tail() {
        let tmp = TempSdkLog::new();
        let path = &tmp.0;
        let mut tailer = DebugLogTailer::at_end(path).unwrap();
        fs::write(path, sdk_country("KOR").trim_end()).unwrap();
        fs::rename(path, path.with_extension("1.log")).unwrap();
        fs::write(path, sdk_country("ONO")).unwrap();
        assert_eq!(read_sdk(&mut tailer, path), [
            (BridgeMsgKind::Evt, "KOR".to_owned()),
            (BridgeMsgKind::Evt, "ONO".to_owned()),
        ]);
    }

    #[test]
    fn sdk_rotation_carries_partial_utf8_through_missing_active_file() {
        let tmp = TempSdkLog::new();
        let path = &tmp.0;
        let mut tailer = DebugLogTailer::at_end(path).unwrap();
        let row = sdk_country("TEY");
        let split = row.find('年').unwrap() + 1;
        fs::write(path, &row.as_bytes()[..split]).unwrap();
        assert!(read_sdk(&mut tailer, path).is_empty());
        fs::rename(path, path.with_extension("1.log")).unwrap();
        assert!(read_sdk(&mut tailer, path).is_empty());
        let mut fresh = row.as_bytes()[split..].to_vec();
        fresh.extend_from_slice(sdk_country("FRA").as_bytes());
        fs::write(path, fresh).unwrap();
        assert_eq!(read_sdk(&mut tailer, path), [
            (BridgeMsgKind::Evt, "TEY".to_owned()),
            (BridgeMsgKind::Evt, "FRA".to_owned()),
        ]);
    }

    #[cfg(windows)]
    #[test]
    fn sdk_rotation_retries_locked_archive_before_active_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = TempSdkLog::new();
        let path = &tmp.0;
        let archive = path.with_extension("1.log");
        let mut tailer = DebugLogTailer::at_end(path).unwrap();
        fs::write(path, sdk_country("TEY")).unwrap();
        let reader = open_shared_log(path).unwrap();
        fs::rename(path, &archive).unwrap();
        drop(reader);
        fs::write(path, sdk_country("FRA")).unwrap();
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&archive).unwrap();
        assert!(tailer.poll(path, &mut [0; 32], |_, _| panic!("out of order")).is_err());
        drop(lock);
        assert_eq!(read_sdk(&mut tailer, path), [
            (BridgeMsgKind::Evt, "TEY".to_owned()),
            (BridgeMsgKind::Evt, "FRA".to_owned()),
        ]);
    }

    #[test]
    fn sdk_event_survives_split_marker_after_oversized_prefix() {
        let mut carry = Vec::new();
        let mut seen = Vec::new();
        let first = format!("{}[CUSTOM_MESSAGE][@@EU5", "x".repeat(DEBUG_MAX_CARRY_BYTES));
        for part in [first.as_str(), "API_EVT:{\"event\":\"monthly_pulse\"", "}][DATE][1337]\r\n"] {
            scan_debug_chunk(part.as_bytes(), &mut carry, |kind, val| seen.push((kind, val)));
            assert!(carry.len() <= DEBUG_MAX_CARRY_BYTES);
        }
        assert_eq!(seen, [(BridgeMsgKind::Evt, serde_json::json!({"event":"monthly_pulse"}))]);
        assert!(carry.is_empty());
    }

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
