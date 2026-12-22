use chrono::Utc;
use eu5_core::{CoreError, Result};
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SnapshotRecord {
    pub id: String,
    pub campaign_id: Option<String>,
    pub save_filename: String,
    pub save_format: String,
    pub game_date: Option<String>,
    pub captured_at: String,
    pub file_size: u64,
    pub summary_json: JsonValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MetricDiff {
    pub entity_type: String,
    pub entity_id: String,
    pub metric_key: String,
    pub value_a: Option<f64>,
    pub value_b: Option<f64>,
    pub delta: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SnapshotDiff {
    pub snapshot_a: String,
    pub snapshot_b: String,
    pub date_a: Option<String>,
    pub date_b: Option<String>,
    pub file_size_delta: i64,
    pub metrics: Vec<MetricDiff>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LiveEventRecord {
    pub id: i64,
    pub timestamp: String,
    pub source: String,
    pub event_type: String,
    pub message: String,
    pub payload_json: JsonValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ActionLogRecord {
    pub id: String,
    pub created_at: String,
    pub updated_at: String,
    pub domain: String,
    pub kind: String,
    pub intent: String,
    pub status: String,
    pub request_json: JsonValue,
    pub compiled_json: Option<JsonValue>,
    pub result_json: Option<JsonValue>,
}

pub struct StateDb {
    conn: Mutex<Connection>,
}

impl StateDb {
    pub fn open(data_dir: &Path) -> Result<Self> {
        fs::create_dir_all(data_dir)?;
        let db_path = data_dir.join("eu5_state.db");
        let conn = Connection::open(&db_path).map_err(|e| CoreError::Database(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS snapshots (
                 id TEXT PRIMARY KEY,
                 campaign_id TEXT,
                 save_filename TEXT NOT NULL,
                 save_format TEXT NOT NULL,
                 game_date TEXT,
                 captured_at TEXT NOT NULL,
                 file_size INTEGER NOT NULL,
                 summary_json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS snapshot_metrics (
                 snapshot_id TEXT NOT NULL,
                 entity_type TEXT NOT NULL,
                 entity_id TEXT NOT NULL,
                 metric_key TEXT NOT NULL,
                 value REAL NOT NULL,
                 PRIMARY KEY (snapshot_id, entity_type, entity_id, metric_key)
             );
             CREATE TABLE IF NOT EXISTS live_events (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 timestamp TEXT NOT NULL,
                 source TEXT NOT NULL,
                 event_type TEXT NOT NULL,
                 message TEXT NOT NULL,
                 payload_json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS action_log (
                 id TEXT PRIMARY KEY,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 domain TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 intent TEXT NOT NULL,
                 status TEXT NOT NULL,
                 request_json TEXT NOT NULL,
                 compiled_json TEXT,
                 result_json TEXT
             );",
        )
        .map_err(|e| CoreError::Database(e.to_string()))?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn record_snapshot(
        &self,
        rec: &SnapshotRecord,
        metrics: &[(String, String, String, f64)],
    ) -> Result<()> {
        let conn = self.conn.lock();
        let summary_str = serde_json::to_string(&rec.summary_json)?;
        conn.execute(
            "INSERT OR REPLACE INTO snapshots (id, campaign_id, save_filename, save_format, game_date, captured_at, file_size, summary_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                rec.id,
                rec.campaign_id,
                rec.save_filename,
                rec.save_format,
                rec.game_date,
                rec.captured_at,
                rec.file_size as i64,
                summary_str
            ],
        )
        .map_err(|e| CoreError::Database(e.to_string()))?;

        for (et, eid, mk, val) in metrics {
            conn.execute(
                "INSERT OR REPLACE INTO snapshot_metrics (snapshot_id, entity_type, entity_id, metric_key, value)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![rec.id, et, eid, mk, val],
            )
            .map_err(|e| CoreError::Database(e.to_string()))?;
        }
        Ok(())
    }

    pub fn list_snapshots(&self, campaign_id: Option<&str>, limit: usize) -> Result<Vec<SnapshotRecord>> {
        let conn = self.conn.lock();
        let mut out = Vec::new();
        let sql = if campaign_id.is_some() {
            "SELECT id, campaign_id, save_filename, save_format, game_date, captured_at, file_size, summary_json
             FROM snapshots WHERE campaign_id = ?1 ORDER BY captured_at DESC LIMIT ?2"
        } else {
            "SELECT id, campaign_id, save_filename, save_format, game_date, captured_at, file_size, summary_json
             FROM snapshots ORDER BY captured_at DESC LIMIT ?1"
        };
        let mut stmt = conn.prepare(sql).map_err(|e| CoreError::Database(e.to_string()))?;
        let row_map = |row: &rusqlite::Row<'_>| -> rusqlite::Result<SnapshotRecord> {
            let sum_s: String = row.get(7)?;
            Ok(SnapshotRecord {
                id: row.get(0)?,
                campaign_id: row.get(1)?,
                save_filename: row.get(2)?,
                save_format: row.get(3)?,
                game_date: row.get(4)?,
                captured_at: row.get(5)?,
                file_size: row.get::<_, i64>(6)? as u64,
                summary_json: serde_json::from_str(&sum_s).unwrap_or(JsonValue::Null),
            })
        };
        let rows = if let Some(cid) = campaign_id {
            stmt.query_map(params![cid, limit as i64], row_map)
        } else {
            stmt.query_map(params![limit as i64], row_map)
        }
        .map_err(|e| CoreError::Database(e.to_string()))?;
        for r in rows.flatten() {
            out.push(r);
        }
        Ok(out)
    }

    pub fn diff_snapshots(&self, id_a: &str, id_b: &str) -> Result<SnapshotDiff> {
        let conn = self.conn.lock();
        let get_meta = |id: &str| -> Result<(Option<String>, i64)> {
            conn.query_row(
                "SELECT game_date, file_size FROM snapshots WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|_| CoreError::NotFound(format!("Snapshot '{id}' not found")))
        };
        let (date_a, size_a) = get_meta(id_a)?;
        let (date_b, size_b) = get_meta(id_b)?;

        let load_metrics = |id: &str| -> Result<BTreeMap<(String, String, String), f64>> {
            let mut stmt = conn
                .prepare("SELECT entity_type, entity_id, metric_key, value FROM snapshot_metrics WHERE snapshot_id = ?1")
                .map_err(|e| CoreError::Database(e.to_string()))?;
            let rows = stmt
                .query_map(params![id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, f64>(3)?))
                })
                .map_err(|e| CoreError::Database(e.to_string()))?;
            let mut map = BTreeMap::new();
            for r in rows.flatten() {
                map.insert((r.0, r.1, r.2), r.3);
            }
            Ok(map)
        };

        let ma = load_metrics(id_a)?;
        let mb = load_metrics(id_b)?;
        let mut keys: Vec<_> = ma.keys().chain(mb.keys()).cloned().collect();
        keys.sort();
        keys.dedup();

        let mut diffs = Vec::new();
        for k in keys {
            let va = ma.get(&k).copied();
            let vb = mb.get(&k).copied();
            let delta = match (va, vb) {
                (Some(a), Some(b)) => Some(b - a),
                _ => None,
            };
            if va != vb {
                diffs.push(MetricDiff {
                    entity_type: k.0,
                    entity_id: k.1,
                    metric_key: k.2,
                    value_a: va,
                    value_b: vb,
                    delta,
                });
            }
        }

        Ok(SnapshotDiff {
            snapshot_a: id_a.to_string(),
            snapshot_b: id_b.to_string(),
            date_a,
            date_b,
            file_size_delta: size_b - size_a,
            metrics: diffs,
        })
    }

    pub fn insert_live_event(
        &self,
        source: &str,
        event_type: &str,
        message: &str,
        payload: &JsonValue,
    ) -> Result<()> {
        let conn = self.conn.lock();
        let ts = Utc::now().to_rfc3339();
        let payload_s = serde_json::to_string(payload)?;
        conn.execute(
            "INSERT INTO live_events (timestamp, source, event_type, message, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ts, source, event_type, message, payload_s],
        )
        .map_err(|e| CoreError::Database(e.to_string()))?;
        Ok(())
    }

    pub fn recent_events(&self, limit: usize) -> Result<Vec<LiveEventRecord>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, timestamp, source, event_type, message, payload_json
                 FROM live_events ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| CoreError::Database(e.to_string()))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                let ps: String = r.get(5)?;
                Ok(LiveEventRecord {
                    id: r.get(0)?,
                    timestamp: r.get(1)?,
                    source: r.get(2)?,
                    event_type: r.get(3)?,
                    message: r.get(4)?,
                    payload_json: serde_json::from_str(&ps).unwrap_or(JsonValue::Null),
                })
            })
            .map_err(|e| CoreError::Database(e.to_string()))?;
        Ok(rows.flatten().collect())
    }

    pub fn upsert_action(&self, rec: &ActionLogRecord) -> Result<()> {
        let conn = self.conn.lock();
        let req_s = serde_json::to_string(&rec.request_json)?;
        let comp_s = rec
            .compiled_json
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let res_s = rec
            .result_json
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        conn.execute(
            "INSERT OR REPLACE INTO action_log
             (id, created_at, updated_at, domain, kind, intent, status, request_json, compiled_json, result_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                rec.id,
                rec.created_at,
                rec.updated_at,
                rec.domain,
                rec.kind,
                rec.intent,
                rec.status,
                req_s,
                comp_s,
                res_s
            ],
        )
        .map_err(|e| CoreError::Database(e.to_string()))?;
        Ok(())
    }

    pub fn get_action(&self, id: &str) -> Result<Option<ActionLogRecord>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, created_at, updated_at, domain, kind, intent, status, request_json, compiled_json, result_json
                 FROM action_log WHERE id = ?1",
            )
            .map_err(|e| CoreError::Database(e.to_string()))?;
        let mut rows = stmt
            .query_map(params![id], row_to_action)
            .map_err(|e| CoreError::Database(e.to_string()))?;
        Ok(rows.next().transpose().map_err(|e| CoreError::Database(e.to_string()))?)
    }

    pub fn list_actions(&self, status: Option<&str>, limit: usize) -> Result<Vec<ActionLogRecord>> {
        let conn = self.conn.lock();
        let sql = if status.is_some() {
            "SELECT id, created_at, updated_at, domain, kind, intent, status, request_json, compiled_json, result_json
             FROM action_log WHERE status = ?1 ORDER BY updated_at DESC LIMIT ?2"
        } else {
            "SELECT id, created_at, updated_at, domain, kind, intent, status, request_json, compiled_json, result_json
             FROM action_log ORDER BY updated_at DESC LIMIT ?1"
        };
        let mut stmt = conn.prepare(sql).map_err(|e| CoreError::Database(e.to_string()))?;
        let rows = if let Some(st) = status {
            stmt.query_map(params![st, limit as i64], row_to_action)
        } else {
            stmt.query_map(params![limit as i64], row_to_action)
        }
        .map_err(|e| CoreError::Database(e.to_string()))?;
        Ok(rows.flatten().collect())
    }
}

fn row_to_action(r: &rusqlite::Row<'_>) -> rusqlite::Result<ActionLogRecord> {
    let req_s: String = r.get(7)?;
    let comp_s: Option<String> = r.get(8)?;
    let res_s: Option<String> = r.get(9)?;
    Ok(ActionLogRecord {
        id: r.get(0)?,
        created_at: r.get(1)?,
        updated_at: r.get(2)?,
        domain: r.get(3)?,
        kind: r.get(4)?,
        intent: r.get(5)?,
        status: r.get(6)?,
        request_json: serde_json::from_str(&req_s).unwrap_or(JsonValue::Null),
        compiled_json: comp_s.and_then(|s| serde_json::from_str(&s).ok()),
        result_json: res_s.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_snapshots_diff_events_and_actions_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("eu5_state_db_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let db = StateDb::open(&tmp).unwrap();

        let snap_a = SnapshotRecord {
            id: "s1".into(),
            campaign_id: Some("camp1".into()),
            save_filename: "a.eu5".into(),
            save_format: "SAV0300".into(),
            game_date: Some("1389.1.1".into()),
            captured_at: "2026-12-21T00:00:01Z".into(),
            file_size: 1000,
            summary_json: serde_json::json!({}),
        };
        let snap_b = SnapshotRecord {
            id: "s2".into(),
            campaign_id: Some("camp1".into()),
            save_filename: "b.eu5".into(),
            save_format: "SAV0300".into(),
            game_date: Some("1389.9.4".into()),
            captured_at: "2026-12-21T00:00:02Z".into(),
            file_size: 1500,
            summary_json: serde_json::json!({}),
        };
        db.record_snapshot(
            &snap_a,
            &[
                ("country".into(), "TEY".into(), "gold".into(), 100.0),
                ("country".into(), "TEY".into(), "same".into(), 5.0),
                ("country".into(), "TEY".into(), "old_only".into(), 1.0),
            ],
        )
        .unwrap();
        db.record_snapshot(
            &snap_b,
            &[
                ("country".into(), "TEY".into(), "gold".into(), 150.0),
                ("country".into(), "TEY".into(), "same".into(), 5.0),
                ("country".into(), "TEY".into(), "new_only".into(), 7.0),
            ],
        )
        .unwrap();

        assert_eq!(db.list_snapshots(Some("camp1"), 10).unwrap().len(), 2);
        assert_eq!(db.list_snapshots(Some("other"), 10).unwrap().len(), 0);

        let diff = db.diff_snapshots("s1", "s2").unwrap();
        assert_eq!(diff.file_size_delta, 500);
        // same is omitted; gold, new_only, old_only remain
        assert_eq!(diff.metrics.len(), 3);
        let gold = diff.metrics.iter().find(|m| m.metric_key == "gold").unwrap();
        assert_eq!(gold.delta, Some(50.0));
        assert!(db.diff_snapshots("s1", "missing").is_err());

        db.insert_live_event("game.log", "war", "WAR: A on B", &serde_json::json!({"a": 1})).unwrap();
        db.insert_live_event("debug.log", "boot", "ok", &serde_json::json!({"ok": true})).unwrap();
        let evs = db.recent_events(1).unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].event_type, "boot");

        let act = ActionLogRecord {
            id: "act1".into(),
            created_at: "2026-12-21T00:00:00Z".into(),
            updated_at: "2026-12-21T00:00:00Z".into(),
            domain: "economy".into(),
            kind: "run_effect".into(),
            intent: "test".into(),
            status: "pending_approval".into(),
            request_json: serde_json::json!({}),
            compiled_json: None,
            result_json: None,
        };
        db.upsert_action(&act).unwrap();
        assert!(db.get_action("act1").unwrap().is_some());
        assert!(db.get_action("missing").unwrap().is_none());
        assert_eq!(db.list_actions(Some("pending_approval"), 10).unwrap().len(), 1);
        assert_eq!(db.list_actions(Some("rejected"), 10).unwrap().len(), 0);

        drop(db);
        let _ = fs::remove_dir_all(&tmp);
    }
}
