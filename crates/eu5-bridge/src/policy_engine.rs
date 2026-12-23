use crate::compiler::{compile_action, ActionKind, ActionRequest, CompiledPayload, IDLE_POLL_SCRIPT};
use crate::snapshot;
use chrono::Utc;
use eu5_core::{BusEvent, CoreError, DomainMode, PolicyConfig, Result};
use eu5_knowledge::KnowledgeBase;
use eu5_state::{ActionLogRecord, BridgeAckWaiter, StateDb};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::broadcast;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ActionResponse {
    pub id: String,
    pub status: String,
    pub domain: String,
    pub intent: String,
    pub message: String,
    pub compiled: CompiledPayload,
    pub ack_payload: Option<JsonValue>,
}

pub struct PolicyEngine {
    policy: RwLock<PolicyConfig>,
    policy_path: PathBuf,
    user_data_dir: Option<PathBuf>,
    bridge_mod_dir: Option<PathBuf>,
    db: Arc<StateDb>,
    bus: broadcast::Sender<BusEvent>,
    ack_waiter: Arc<BridgeAckWaiter>,
    ack_timeout: std::time::Duration,
    dispatch_lock: tokio::sync::Mutex<()>,
}

// A caller's timeout can cancel dispatch while the bridge is still waiting
// for an ACK. Drop this before releasing the dispatch mutex on every exit.
struct PendingAck<'a> {
    waiter: &'a BridgeAckWaiter,
    key: &'a str,
    poll: Option<PathBuf>,
}

impl Drop for PendingAck<'_> {
    fn drop(&mut self) {
        self.waiter.cancel(self.key);
        if let Some(path) = &self.poll {
            let _ = fs::write(path, IDLE_POLL_SCRIPT.as_bytes());
        }
    }
}

// The last debug_log in a RunEffect can ACK even when Jomini skipped an
// unknown effect. Read only the error.log delta while holding dispatch_lock.
struct EffectLog {
    path: PathBuf,
    offset: u64,
    tail: Vec<u8>,
}

impl EffectLog {
    fn capture(user_dir: &Path) -> Option<Self> {
        let path = user_dir.join("logs/error.log");
        let mut before = Self { path, offset: 0, tail: Vec::new() };
        match fs::File::open(&before.path) {
            Ok(mut f) => {
                before.offset = f.metadata().ok()?.len();
                before.tail.resize(before.offset.min(128) as usize, 0);
                f.seek(SeekFrom::Start(before.offset - before.tail.len() as u64)).ok()?;
                f.read_exact(&mut before.tail).ok()?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        Some(before)
    }

    fn new_error(&self) -> Option<String> {
        let mut f = fs::File::open(&self.path).ok()?;
        let end = f.metadata().ok()?.len();
        let mut start = 0;
        // A reset log can already have grown past the old byte count.
        if end >= self.offset {
            let mut tail = vec![0; self.tail.len()];
            f.seek(SeekFrom::Start(self.offset - tail.len() as u64)).ok()?;
            f.read_exact(&mut tail).ok()?;
            if tail == self.tail {
                start = self.offset;
            }
        }
        f.seek(SeekFrom::Start(start)).ok()?;
        for raw in BufReader::new(f.take(end - start)).split(b'\n') {
            let bytes = raw.ok()?;
            let line = String::from_utf8_lossy(&bytes);
            let lower = line.to_ascii_lowercase().replace('\\', "/");
            let poll = lower.split(|c: char| {
                !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.' | '/')
            }).any(|s| s == "run/eu5_api_poll.txt" || s.ends_with("/run/eu5_api_poll.txt"));
            let parse_error = [
                "unknown effect", "unknown trigger", "invalid effect", "invalid trigger",
                "unexpected token", "syntax error", "parse error", "error parsing", "failed to parse",
            ].iter().any(|msg| lower.contains(msg));
            if poll && parse_error {
                return Some(line.trim().chars().take(512).collect());
            }
        }
        None
    }
}

impl PolicyEngine {
    pub fn new(
        data_dir: &Path,
        user_data_dir: Option<PathBuf>,
        bridge_mod_dir: Option<PathBuf>,
        db: Arc<StateDb>,
        bus: broadcast::Sender<BusEvent>,
        ack_waiter: Arc<BridgeAckWaiter>,
    ) -> Self {
        let policy_path = data_dir.join("policy.json");
        let loaded = if policy_path.exists() {
            fs::read_to_string(&policy_path)
                .ok()
                .and_then(|s| serde_json::from_str::<PolicyConfig>(&s).ok())
                .unwrap_or_default()
        } else {
            PolicyConfig::default()
        };
        Self {
            policy: RwLock::new(loaded),
            policy_path,
            user_data_dir,
            bridge_mod_dir,
            db,
            bus,
            ack_waiter,
            ack_timeout: std::time::Duration::from_secs(6),
            dispatch_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn with_ack_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.ack_timeout = timeout;
        self
    }

    pub fn get_policy(&self) -> PolicyConfig {
        self.policy.read().clone()
    }

    pub fn set_policy(&self, next: PolicyConfig) -> Result<PolicyConfig> {
        if let Some(parent) = self.policy_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&next)?;
        fs::write(&self.policy_path, json)?;
        let level_s = next.level.to_string();
        *self.policy.write() = next.clone();
        let _ = self.bus.send(BusEvent::PolicyChanged {
            timestamp: Utc::now(),
            level: level_s,
        });
        Ok(next)
    }

    pub fn is_mod_installed(&self) -> bool {
        self.bridge_mod_dir
            .as_ref()
            .map(|d| d.join(".metadata").join("metadata.json").exists())
            .unwrap_or(false)
    }

    pub async fn submit_action(
        &self,
        req: ActionRequest,
        kb: &KnowledgeBase,
    ) -> Result<ActionResponse> {
        let id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let now = Utc::now().to_rfc3339();
        let pol = self.get_policy();
        let visualize = req.visualize.unwrap_or(pol.default_visualize);
        let mod_installed = self.is_mod_installed();
        let compiled = compile_action(&id, &req, visualize, kb, mod_installed);

        let domain_str = serde_json::to_value(req.domain)
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "unknown".into());

        if req.dry_run {
            let rec = ActionLogRecord {
                id: id.clone(),
                created_at: now.clone(),
                updated_at: now,
                domain: domain_str.clone(),
                kind: req.kind.kind_name().to_string(),
                intent: req.intent.clone(),
                status: "dry_run".to_string(),
                request_json: serde_json::to_value(&req)?,
                compiled_json: Some(serde_json::to_value(&compiled)?),
                result_json: None,
            };
            self.db.upsert_action(&rec)?;
            return Ok(ActionResponse {
                id,
                status: "dry_run".to_string(),
                domain: domain_str,
                intent: req.intent,
                message: "Compiled and validated (dry_run=true; nothing written to game).".to_string(),
                compiled,
                ack_payload: None,
            });
        }

        let mode = pol.effective_mode(req.domain, req.kind.is_high_risk());
        match mode {
            DomainMode::Manual => {
                let rec = ActionLogRecord {
                    id: id.clone(),
                    created_at: now.clone(),
                    updated_at: now,
                    domain: domain_str.clone(),
                    kind: req.kind.kind_name().to_string(),
                    intent: req.intent.clone(),
                    status: "blocked_by_policy".to_string(),
                    request_json: serde_json::to_value(&req)?,
                    compiled_json: Some(serde_json::to_value(&compiled)?),
                    result_json: None,
                };
                self.db.upsert_action(&rec)?;
                let _ = self.bus.send(BusEvent::ActionStatusChanged {
                    timestamp: Utc::now(),
                    action_id: id.clone(),
                    status: "blocked_by_policy".to_string(),
                    domain: domain_str.clone(),
                    intent: req.intent.clone(),
                });
                Ok(ActionResponse {
                    id,
                    status: "blocked_by_policy".to_string(),
                    domain: domain_str,
                    intent: req.intent,
                    message: format!("Blocked by policy ({:?}); switch policy level or domain mode to allow.", pol.level),
                    compiled,
                    ack_payload: None,
                })
            }
            DomainMode::Approve => {
                let rec = ActionLogRecord {
                    id: id.clone(),
                    created_at: now.clone(),
                    updated_at: now,
                    domain: domain_str.clone(),
                    kind: req.kind.kind_name().to_string(),
                    intent: req.intent.clone(),
                    status: "pending_approval".to_string(),
                    request_json: serde_json::to_value(&req)?,
                    compiled_json: Some(serde_json::to_value(&compiled)?),
                    result_json: None,
                };
                self.db.upsert_action(&rec)?;
                let _ = self.bus.send(BusEvent::ActionStatusChanged {
                    timestamp: Utc::now(),
                    action_id: id.clone(),
                    status: "pending_approval".to_string(),
                    domain: domain_str.clone(),
                    intent: req.intent.clone(),
                });
                Ok(ActionResponse {
                    id,
                    status: "pending_approval".to_string(),
                    domain: domain_str,
                    intent: req.intent,
                    message: "Queued for approval. Call POST /api/v1/actions/{id}/approve to execute.".to_string(),
                    compiled,
                    ack_payload: None,
                })
            }
            DomainMode::Auto => self.dispatch_compiled(&id, &domain_str, &req, compiled).await,
        }
    }

    pub async fn approve_action(&self, id: &str) -> Result<ActionResponse> {
        let rec = self
            .db
            .get_action(id)?
            .ok_or_else(|| CoreError::NotFound(format!("Action '{id}' not found")))?;
        if rec.status != "pending_approval" {
            return Err(CoreError::Validation(format!(
                "Action '{id}' is in status '{}', not 'pending_approval'",
                rec.status
            )));
        }
        let req: ActionRequest = serde_json::from_value(rec.request_json)?;
        let compiled: CompiledPayload = rec
            .compiled_json
            .map(serde_json::from_value)
            .transpose()?
            .ok_or_else(|| CoreError::Validation("Missing compiled payload".into()))?;
        self.dispatch_compiled(id, &rec.domain, &req, compiled).await
    }

    pub fn reject_action(&self, id: &str) -> Result<ActionLogRecord> {
        let mut rec = self
            .db
            .get_action(id)?
            .ok_or_else(|| CoreError::NotFound(format!("Action '{id}' not found")))?;
        rec.status = "rejected".to_string();
        rec.updated_at = Utc::now().to_rfc3339();
        self.db.upsert_action(&rec)?;
        let _ = self.bus.send(BusEvent::ActionStatusChanged {
            timestamp: Utc::now(),
            action_id: rec.id.clone(),
            status: rec.status.clone(),
            domain: rec.domain.clone(),
            intent: rec.intent.clone(),
        });
        Ok(rec)
    }

    /// Executes a strictly read-only live telemetry query bypassing write-approval policy
    /// (still returns `compiled_only` if the bridge mod is not installed).
    pub async fn execute_read_only_live_query(
        &self,
        req: ActionRequest,
        kb: &KnowledgeBase,
    ) -> Result<ActionResponse> {
        let id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let mod_installed = self.is_mod_installed();
        let compiled = compile_action(&id, &req, false, kb, mod_installed);
        let domain_str = serde_json::to_value(req.domain)
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "navigation".into());
        self.dispatch_compiled(&id, &domain_str, &req, compiled).await
    }

    async fn dispatch_compiled(
        &self,
        id: &str,
        domain_str: &str,
        req: &ActionRequest,
        mut compiled: CompiledPayload,
    ) -> Result<ActionResponse> {
        let _guard = self.dispatch_lock.lock().await;
        let now = Utc::now().to_rfc3339();
        if !self.is_mod_installed() {
            let rec = ActionLogRecord {
                id: id.to_string(),
                created_at: now.clone(),
                updated_at: now,
                domain: domain_str.to_string(),
                kind: req.kind.kind_name().to_string(),
                intent: req.intent.clone(),
                status: "compiled_only".to_string(),
                request_json: serde_json::to_value(req)?,
                compiled_json: Some(serde_json::to_value(&compiled)?),
                result_json: Some(serde_json::json!({
                    "reason": "bridge_mod_not_installed",
                    "hint": "Run `eu5-api mod install` and enable 'EU5 Native API Bridge' in EU5 -debug_mode."
                })),
            };
            self.db.upsert_action(&rec)?;
            return Ok(ActionResponse {
                id: id.to_string(),
                status: "compiled_only".to_string(),
                domain: domain_str.to_string(),
                intent: req.intent.clone(),
                message: "Bridge mod not installed yet; compiled payload saved. Run `eu5-api mod install` when ready for live Phase 2 dispatch.".to_string(),
                compiled,
                ack_payload: None,
            });
        }

        let save_dir = match (&req.kind, compiled.snapshot_name.as_deref()) {
            (ActionKind::LoadSnapshot { .. }, Some(name)) => {
                snapshot::stage_load(self.user_data_dir.as_deref(), name, id)?;
                None
            }
            (ActionKind::SaveSnapshot { .. }, Some(name)) => {
                Some(snapshot::prepare_save(self.user_data_dir.as_deref(), name, id)?)
            }
            (ActionKind::LoadSnapshot { .. } | ActionKind::SaveSnapshot { .. }, None) => {
                return Err(CoreError::Validation("Missing snapshot name".into()));
            }
            _ => None,
        };

        // Register ACK waiter before writing bridge file
        let mut pending = compiled.expects_ack.then(|| PendingAck {
            waiter: &self.ack_waiter,
            key: &compiled.ack_key,
            poll: None,
        });
        let ack_rx = pending.as_ref().map(|p| self.ack_waiter.register(p.key.into()));

        // Write idempotent poll script (UTF-8 BOM) for poll_script or visual+effect combos
        let poll_path = self.user_data_dir.as_ref().map(|u| u.join("run").join("eu5_api_poll.txt"));
        let mut effect_log = None;
        if let (Some(ref dest), Some(ref script)) = (&poll_path, &compiled.run_script_content) {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let tmp = dest.with_extension("txt.tmp");
            let bom_content = format!("\u{FEFF}{script}");
            fs::write(&tmp, bom_content.as_bytes())?;
            if matches!(req.kind, ActionKind::RunEffect { .. }) {
                effect_log = self.user_data_dir.as_deref().and_then(EffectLog::capture);
            }
            fs::rename(&tmp, dest)?;
            if let Some(p) = &mut pending {
                p.poll = Some(dest.clone());
            }
        }

        // Write hot-reload dispatch slot ONLY for GUI actions (keeps poll loop intact)
        if let (Some(ref mdir), Some(ref gui_txt)) = (&self.bridge_mod_dir, &compiled.dispatch_gui_content) {
            let gui_dir = mdir.join("in_game").join("gui");
            fs::create_dir_all(&gui_dir)?;
            let tmp = gui_dir.join("eu5_api_dispatch.gui.tmp");
            let dest = gui_dir.join("eu5_api_dispatch.gui");
            fs::write(&tmp, gui_txt.as_bytes())?;
            fs::rename(&tmp, &dest)?;
        }

        let ack = match ack_rx {
            Some(rx) => Some(tokio::time::timeout(self.ack_timeout, rx).await),
            None => None,
        };
        drop(pending);
        let (mut status, mut msg, mut ack_payload) = if let Some(res) = ack {
            match res {
                Ok(Ok(payload)) if payload.get("ok") == Some(&JsonValue::Bool(false)) => (
                    "execution_failed".to_string(),
                    "EU5 bridge reported an unsuccessful action.".to_string(),
                    Some(payload),
                ),
                Ok(Ok(mut payload)) => {
                    let mut status = "executed_acked";
                    let mut message = "Dispatched to live EU5 bridge and received @@EU5API_ACK.".to_string();
                    if let (Some(dir), Some(name)) = (save_dir, compiled.snapshot_name.as_deref()) {
                        match snapshot::publish(&dir, name, id, self.ack_timeout).await {
                            Ok(actual) => {
                                payload["name"] = serde_json::json!(actual);
                                compiled.snapshot_name = Some(actual);
                            }
                            Err(err) => {
                                status = "snapshot_failed";
                                message = err.to_string();
                                payload["ok"] = JsonValue::Bool(false);
                                payload["error"] = serde_json::json!(message);
                            }
                        }
                    }
                    (status.to_string(), message, Some(payload))
                }
                _ => {
                    (
                        "dispatched_no_ack".to_string(),
                        format!(
                            "Written to EU5 bridge, but no @@EU5API_ACK arrived within {}ms (confirm EU5 is in-game with -debug_mode).",
                            self.ack_timeout.as_millis()
                        ),
                        None,
                    )
                }
            }
        } else {
            (
                "dispatched".to_string(),
                format!("Dispatched via '{}' (zero mouse, zero clutter).", compiled.route),
                None,
            )
        };

        if let Some(log) = effect_log {
            // debug.log and error.log are flushed independently.
            if status == "executed_acked" {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            if let Some(error) = log.new_error() {
                status = "execution_failed".into();
                msg = format!("EU5 reported a run_effect script error: {error}");
                if let Some(payload) = ack_payload.as_mut() {
                    payload["ok"] = JsonValue::Bool(false);
                    payload["error"] = JsonValue::String(error);
                }
            }
        }

        let rec = ActionLogRecord {
            id: id.to_string(),
            created_at: now.clone(),
            updated_at: Utc::now().to_rfc3339(),
            domain: domain_str.to_string(),
            kind: req.kind.kind_name().to_string(),
            intent: req.intent.clone(),
            status: status.clone(),
            request_json: serde_json::to_value(req)?,
            compiled_json: Some(serde_json::to_value(&compiled)?),
            result_json: ack_payload.clone(),
        };
        self.db.upsert_action(&rec)?;
        let _ = self.bus.send(BusEvent::ActionStatusChanged {
            timestamp: Utc::now(),
            action_id: id.to_string(),
            status: status.clone(),
            domain: domain_str.to_string(),
            intent: req.intent.clone(),
        });

        Ok(ActionResponse {
            id: id.to_string(),
            status,
            domain: domain_str.to_string(),
            intent: req.intent.clone(),
            message: msg,
            compiled,
            ack_payload,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu5_core::{ActionDomain, AutonomyLevel};

    const POLL_ERROR: &str =
        "[08:36:04][jomini_effect.cpp:557]: Unknown effect trigger_event at run/eu5_api_poll.txt:5";

    #[test]
    fn effect_log_reads_only_new_poll_diagnostics_across_truncation() {
        use std::io::Write;
        let tmp = std::env::temp_dir().join(format!("eu5_log_{}", Uuid::new_v4().simple()));
        let path = tmp.join("logs/error.log");
        let capture = || EffectLog::capture(&tmp).unwrap();
        let missing = capture();
        assert!(missing.new_error().is_none());
        fs::create_dir_all(tmp.join("logs")).unwrap();
        fs::write(&path, format!("{POLL_ERROR}\r\n")).unwrap();
        assert_eq!(missing.new_error().as_deref(), Some(POLL_ERROR));
        let before = capture();
        assert!(before.new_error().is_none());
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "Unknown effect x at run/other.txt:1").unwrap();
        writeln!(file, "Unknown trigger x at test_run/eu5_api_poll.txt:1").unwrap();
        writeln!(file, "Unknown trigger x at run/eu5_api_poll.txt.old:1").unwrap();
        writeln!(file, "Redundant command at run/eu5_api_poll.txt:2").unwrap();
        assert!(before.new_error().is_none());
        writeln!(file, "{POLL_ERROR}").unwrap();
        drop(file);
        assert_eq!(before.new_error().as_deref(), Some(POLL_ERROR));
        let longer = capture();
        fs::write(&path, r"Unexpected token at run\eu5_api_poll.txt:3").unwrap();
        assert!(longer.new_error().unwrap().contains("Unexpected token"));
        let shorter = capture();
        fs::write(&path, POLL_ERROR).unwrap();
        assert_eq!(shorter.new_error().as_deref(), Some(POLL_ERROR));
        fs::remove_dir_all(tmp).unwrap();
        assert!(shorter.new_error().is_none());
    }

    #[tokio::test]
    async fn run_effect_parse_error_overrides_success_ack_and_action_log() {
        let tmp = std::env::temp_dir().join(format!("eu5_effect_{}", Uuid::new_v4().simple()));
        fs::create_dir_all(tmp.join("mod/.metadata")).unwrap();
        fs::create_dir_all(tmp.join("logs")).unwrap();
        fs::write(tmp.join("mod/.metadata/metadata.json"), "{}").unwrap();
        let db = Arc::new(StateDb::open(&tmp).unwrap());
        let waiter = Arc::new(BridgeAckWaiter::default());
        let engine = PolicyEngine::new(
            &tmp, Some(tmp.clone()), Some(tmp.join("mod")), db.clone(),
            broadcast::channel(8).0, waiter.clone(),
        );
        let kb = KnowledgeBase::default();
        for (script, expected) in [
            ("trigger_event = { on_action = invalid }", "execution_failed"),
            ("add_gold = 1", "executed_acked"),
        ] {
            let queued = engine.submit_action(ActionRequest {
                domain: ActionDomain::Script,
                kind: ActionKind::RunEffect {
                    script: script.to_string(), visualize_view: None, visualize_params: None,
                },
                intent: "test".into(),
                formula_refs: vec![],
                expected_delta: None,
                visualize: None,
                dry_run: false,
            }, &kb).await.unwrap();
            let (result, ()) = tokio::join!(
                biased;
                engine.approve_action(&queued.id),
                async {
                    assert!(fs::read_to_string(tmp.join("run/eu5_api_poll.txt")).unwrap().contains(script));
                    if script.starts_with("trigger_event") {
                        fs::write(tmp.join("logs/error.log"), POLL_ERROR).unwrap();
                    }
                    waiter.complete(&queued.id, serde_json::json!({"ok": true, "req_id": queued.id}));
                }
            );
            let response = result.unwrap();
            assert_eq!(response.status, expected);
            let payload = response.ack_payload.unwrap();
            assert_eq!(payload["req_id"], queued.id);
            assert_eq!(payload["ok"], expected == "executed_acked");
            if expected == "execution_failed" {
                assert!(response.message.contains(POLL_ERROR));
                assert_eq!(payload["error"], POLL_ERROR);
            }
            assert_eq!(db.get_action(&queued.id).unwrap().unwrap().status, expected);
        }
        drop(engine);
        drop(db);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn policy_engine_lifecycle_isolated_temp_dir() {
        let tmp = std::env::temp_dir().join(format!("eu5_policy_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let db = Arc::new(StateDb::open(&tmp).unwrap());
        let (bus, _) = broadcast::channel(16);
        let waiter = Arc::new(BridgeAckWaiter::default());
        let kb = KnowledgeBase::default();
        let mod_dir = tmp.join("missing_mod");

        let engine = PolicyEngine::new(&tmp, None, Some(mod_dir.clone()), db, bus, waiter);

        // dry_run succeeds regardless of policy
        let dry = ActionRequest {
            domain: ActionDomain::Economy,
            kind: ActionKind::RunEffect { script: "add_gold = 1".into(), visualize_view: None, visualize_params: None },
            intent: "dry".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: None,
            dry_run: true,
        };
        assert_eq!(engine.submit_action(dry, &kb).await.unwrap().status, "dry_run");

        // L0 blocks
        let mut p = engine.get_policy();
        p.level = AutonomyLevel::L0Observe;
        engine.set_policy(p).unwrap();
        let req = ActionRequest {
            domain: ActionDomain::Economy,
            kind: ActionKind::RunEffect { script: "add_gold = 1".into(), visualize_view: None, visualize_params: None },
            intent: "live".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: None,
            dry_run: false,
        };
        assert_eq!(engine.submit_action(req.clone(), &kb).await.unwrap().status, "blocked_by_policy");

        // L1 queues -> reject -> approving rejected/missing errors
        let mut p1 = engine.get_policy();
        p1.level = AutonomyLevel::L1Approve;
        engine.set_policy(p1).unwrap();
        let queued = engine.submit_action(req.clone(), &kb).await.unwrap();
        assert_eq!(queued.status, "pending_approval");
        let rejected = engine.reject_action(&queued.id).unwrap();
        assert_eq!(rejected.status, "rejected");
        assert!(engine.approve_action(&queued.id).await.is_err());
        assert!(engine.approve_action("nonexistent").await.is_err());

        // L2Delegated Auto + mod missing -> compiled_only; high-risk downgraded to pending_approval
        let mut p2 = engine.get_policy();
        p2.level = AutonomyLevel::L2Delegated;
        p2.confirm_high_risk = true;
        p2.domains.insert(ActionDomain::Economy, DomainMode::Auto);
        engine.set_policy(p2).unwrap();
        assert_eq!(engine.submit_action(req, &kb).await.unwrap().status, "compiled_only");

        let war = ActionRequest {
            domain: ActionDomain::Economy,
            kind: ActionKind::RunEffect { script: "declare_war = yes".into(), visualize_view: None, visualize_params: None },
            intent: "war".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: None,
            dry_run: false,
        };
        assert_eq!(engine.submit_action(war, &kb).await.unwrap().status, "pending_approval");

        // Persistence reload
        let db2 = Arc::new(StateDb::open(&tmp).unwrap());
        let (bus2, _) = broadcast::channel(16);
        let waiter2 = Arc::new(BridgeAckWaiter::default());
        let reloaded = PolicyEngine::new(&tmp, None, Some(mod_dir), db2, bus2, waiter2);
        assert_eq!(reloaded.get_policy().level, AutonomyLevel::L2Delegated);

        let _ = fs::remove_dir_all(&tmp);
    }

    fn spawn_mock_bridge_responder(
        poll_path: PathBuf,
        ack_waiter: Arc<BridgeAckWaiter>,
        save_slot: Option<PathBuf>,
    ) -> (
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<Vec<String>>,
    ) {
        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let mut seen_scripts = Vec::new();
            let mut last_id = String::new();
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {
                        if let Ok(bytes) = fs::read(&poll_path) {
                            let txt = String::from_utf8_lossy(&bytes).to_string();
                            if txt.contains("eu5_api_last_seq") {
                                if let Some(pos) = txt.find("req_id=") {
                                    let rest = &txt[pos + "req_id=".len()..];
                                    let id: String = rest
                                        .chars()
                                        .take_while(|c| c.is_ascii_alphanumeric())
                                        .collect();
                                    if !id.is_empty() && id != last_id {
                                        last_id = id.clone();
                                        seen_scripts.push(txt.clone());
                                        if txt.contains("eu5_api_want_save value = 1") {
                                            if let Some(slot) = &save_slot {
                                                fs::write(slot, format!("SAV0300ac478c930000000000000000\nmetadata={{ id={id} }}\n")).unwrap();
                                            }
                                        }
                                        let ack_id = if txt.contains("@@EU5API_ACK:") {
                                            id.clone()
                                        } else if let Some(sp) = txt.find("eu5_api_req_id value = ") {
                                            let srest = &txt[sp + "eu5_api_req_id value = ".len()..];
                                            let snum: String = srest.chars().take_while(|c| c.is_ascii_digit()).collect();
                                            format!("seq_{snum}")
                                        } else {
                                            id.clone()
                                        };
                                        ack_waiter.complete(
                                            &ack_id,
                                            serde_json::json!({
                                                "req_id": ack_id,
                                                "ok": true,
                                                "mock": true
                                            }),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            seen_scripts
        });
        (stop_tx, handle)
    }

    #[tokio::test]
    async fn mutating_actions_mock_bridge_and_ack_timeout() {
        let tmp = std::env::temp_dir().join(format!(
            "eu5_mutating_test_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let data_dir = tmp.join("data");
        let user_data_dir = tmp.join("user_data");
        let run_dir = user_data_dir.join("run");
        let mod_dir = user_data_dir.join("mod").join("eu5-bridge-mod");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        fs::create_dir_all(mod_dir.join(".metadata")).unwrap();
        fs::create_dir_all(mod_dir.join("in_game").join("gui")).unwrap();
        fs::write(mod_dir.join(".metadata").join("metadata.json"), "{}").unwrap();
        let poll_path = run_dir.join("eu5_api_poll.txt");
        let gui_path = mod_dir.join("in_game").join("gui").join("eu5_api_dispatch.gui");

        let db = Arc::new(StateDb::open(&data_dir).unwrap());
        let (bus, mut bus_rx) = broadcast::channel(64);
        let waiter = Arc::new(BridgeAckWaiter::default());
        let kb = KnowledgeBase::default();

        let engine = PolicyEngine::new(
            &data_dir,
            Some(user_data_dir.clone()),
            Some(mod_dir.clone()),
            db.clone(),
            bus,
            waiter.clone(),
        )
        .with_ack_timeout(std::time::Duration::from_millis(2000));

        let slot = user_data_dir.join("save games").join("eu5_api_snapshot.eu5");
        let (stop_tx, responder) = spawn_mock_bridge_responder(poll_path.clone(), waiter.clone(), Some(slot.clone()));

        // 1. RunEffect with visualize_view via L1Approve -> pending_approval -> approve -> executed_acked (zero hot-reload!)
        let mut p1 = engine.get_policy();
        p1.level = AutonomyLevel::L1Approve;
        engine.set_policy(p1).unwrap();
        let run_req = ActionRequest {
            domain: ActionDomain::Economy,
            kind: ActionKind::RunEffect {
                script: "add_gold = 10".into(),
                visualize_view: Some("economy".into()),
                visualize_params: Some("balance".into()),
            },
            intent: "mock run_effect".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: Some(true),
            dry_run: false,
        };
        let queued = engine.submit_action(run_req, &kb).await.unwrap();
        assert_eq!(queued.status, "pending_approval");
        let approved = engine.approve_action(&queued.id).await.unwrap();
        assert_eq!(approved.status, "executed_acked");
        assert_eq!(approved.ack_payload.as_ref().unwrap()["mock"], true);
        assert_eq!(fs::read(&poll_path).unwrap(), IDLE_POLL_SCRIPT.as_bytes());
        assert!(!gui_path.exists(), "Protocol v3 must never overwrite eu5_api_dispatch.gui for normal actions");
        let logged = db.get_action(&queued.id).unwrap().unwrap();
        assert_eq!(logged.status, "executed_acked");
        assert!(logged.result_json.is_some());

        // Verify BusEvent sequence included pending_approval then executed_acked for queued.id
        let mut statuses_for_run = Vec::new();
        while let Ok(ev) = bus_rx.try_recv() {
            if let BusEvent::ActionStatusChanged { action_id, status, .. } = ev {
                if action_id == queued.id {
                    statuses_for_run.push(status);
                }
            }
        }
        assert_eq!(statuses_for_run, vec!["pending_approval", "executed_acked"]);

        // Read-only live query works even under L0Observe
        let mut p0 = engine.get_policy();
        p0.level = AutonomyLevel::L0Observe;
        engine.set_policy(p0).unwrap();
        let lq_res = engine
            .execute_read_only_live_query(
                ActionRequest {
                    domain: ActionDomain::Navigation,
                    kind: ActionKind::LiveQuery {
                        query_type: "overview".into(),
                        target: None,
                        limit: None,
                    },
                    intent: "mock read only".into(),
                    formula_refs: vec![],
                    expected_delta: None,
                    visualize: Some(false),
                    dry_run: false,
                },
                &kb,
            )
            .await
            .unwrap();
        assert_eq!(lq_res.status, "executed_acked");

        // Switch to L3FullAuto with confirm_high_risk=false for remaining action kinds
        let mut p3 = engine.get_policy();
        p3.level = AutonomyLevel::L3FullAuto;
        p3.confirm_high_risk = false;
        engine.set_policy(p3).unwrap();

        // 2. ControlTime (poll_var_gui, zero hot-reload, speed 99 clamped to 5)
        let ct_res = engine
            .submit_action(
                ActionRequest {
                    domain: ActionDomain::Time,
                    kind: ActionKind::ControlTime {
                        pause: Some(true),
                        speed: Some(99),
                    },
                    intent: "mock time".into(),
                    formula_refs: vec![],
                    expected_delta: None,
                    visualize: Some(false),
                    dry_run: false,
                },
                &kb,
            )
            .await
            .unwrap();
        assert_eq!(ct_res.status, "executed_acked");
        assert!(!gui_path.exists());

        // 3. ExecuteDeclarativeAction (poll_script, expects_ack=true -> executed_acked)
        let decl_res = engine
            .submit_action(
                ActionRequest {
                    domain: ActionDomain::Buildings,
                    kind: ActionKind::ExecuteDeclarativeAction {
                        category: "building_type".into(),
                        id: "tools_guild".into(),
                        target_scope: Some("teypana".into()),
                    },
                    intent: "mock declarative".into(),
                    formula_refs: vec![],
                    expected_delta: None,
                    visualize: Some(false),
                    dry_run: false,
                },
                &kb,
            )
            .await
            .unwrap();
        assert_eq!(decl_res.status, "executed_acked");
        assert_eq!(db.get_action(&decl_res.id).unwrap().unwrap().status, "executed_acked");
        assert_eq!(fs::read(&poll_path).unwrap(), IDLE_POLL_SCRIPT.as_bytes());

        // 4. SaveSnapshot (poll_var_gui, hostile name sanitized)
        let save_res = engine
            .submit_action(
                ActionRequest {
                    domain: ActionDomain::Script,
                    kind: ActionKind::SaveSnapshot {
                        name: Some("../evil;rm".into()),
                    },
                    intent: "mock save".into(),
                    formula_refs: vec![],
                    expected_delta: None,
                    visualize: Some(false),
                    dry_run: false,
                },
                &kb,
            )
            .await
            .unwrap();
        assert_eq!(save_res.status, "executed_acked");
        assert_eq!(save_res.compiled.snapshot_name.as_deref(), Some("evilrm.eu5"));
        assert_eq!(save_res.ack_payload.unwrap()["name"], "evilrm.eu5");
        assert!(!slot.exists());
        assert!(slot.with_file_name("evilrm.eu5").is_file());
        assert!(!gui_path.exists());

        // 5. DumpEngineDocs (poll_var_gui)
        let docs_res = engine
            .submit_action(
                ActionRequest {
                    domain: ActionDomain::Script,
                    kind: ActionKind::DumpEngineDocs,
                    intent: "mock docs".into(),
                    formula_refs: vec![],
                    expected_delta: None,
                    visualize: Some(false),
                    dry_run: false,
                },
                &kb,
            )
            .await
            .unwrap();
        assert_eq!(docs_res.status, "executed_acked");
        assert!(!gui_path.exists());

        let _ = stop_tx.send(());
        let scripts = responder.await.unwrap();
        assert_eq!(scripts.len(), 6);
        for s in &scripts {
            assert!(s.starts_with('\u{FEFF}'), "poll script must start with UTF-8 BOM");
        }
        assert!(scripts[0].contains("add_gold = 10") && scripts[0].contains("eu5_api_want_view_id value = 1"));
        assert!(scripts[1].contains("every_estate"));
        assert!(scripts[2].contains("eu5_api_want_pause") && scripts[2].contains("value = 5"));
        assert!(scripts[3].contains("building_type/tools_guild") && scripts[3].contains("teypana"));
        assert!(scripts[4].contains("eu5_api_want_save value = 1") && !scripts[4].contains("flag:"));
        assert!(scripts[5].contains("eu5_api_want_docs value = 1"));

        // 6. Timeout / dispatched_no_ack auto-resets poll file to IDLE_POLL_SCRIPT
        let short_engine = PolicyEngine::new(
            &data_dir,
            Some(user_data_dir),
            Some(mod_dir),
            db,
            engine.bus.clone(),
            waiter,
        )
        .with_ack_timeout(std::time::Duration::from_millis(120));
        let timeout_res = short_engine
            .submit_action(
                ActionRequest {
                    domain: ActionDomain::Script,
                    kind: ActionKind::BridgePing,
                    intent: "mock timeout".into(),
                    formula_refs: vec![],
                    expected_delta: None,
                    visualize: Some(false),
                    dry_run: false,
                },
                &kb,
            )
            .await
            .unwrap();
        assert_eq!(timeout_res.status, "dispatched_no_ack");
        assert!(timeout_res.ack_payload.is_none());
        assert_eq!(fs::read(&poll_path).unwrap(), IDLE_POLL_SCRIPT.as_bytes());

        // A shorter caller timeout (e.g. game/status) must also reset the poll.
        let live = ActionRequest {
            domain: ActionDomain::Navigation,
            kind: ActionKind::LiveQuery {
                query_type: "overview".into(),
                target: None,
                limit: None,
            },
            intent: "cancelled query".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: Some(false),
            dry_run: false,
        };
        let cancelled = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            engine.execute_read_only_live_query(live, &kb),
        ).await;
        assert!(cancelled.is_err());
        assert_eq!(fs::read(&poll_path).unwrap(), IDLE_POLL_SCRIPT.as_bytes());

        drop(engine);
        drop(short_engine);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn preserves_existing_saves_and_never_acks_a_stale_slot() {
        let tmp = std::env::temp_dir().join(format!("eu5_snapshot_{}", Uuid::new_v4().simple()));
        let saves = tmp.join("save games");
        let slot = saves.join("eu5_api_snapshot.eu5");
        let poll = tmp.join("run/eu5_api_poll.txt");
        fs::create_dir_all(&saves).unwrap();
        fs::create_dir_all(tmp.join("mod/.metadata")).unwrap();
        fs::write(tmp.join("mod/.metadata/metadata.json"), "{}").unwrap();
        fs::write(&slot, "orphaned slot").unwrap();
        let original = saves.join("eu5_test_cp_1400.eu5");
        fs::write(&original, "player save").unwrap();
        let db = Arc::new(StateDb::open(&tmp).unwrap());
        let waiter = Arc::new(BridgeAckWaiter::default());
        let engine = PolicyEngine::new(
            &tmp, Some(tmp.clone()), Some(tmp.join("mod")),
            db.clone(), broadcast::channel(8).0, waiter.clone(),
        ).with_ack_timeout(std::time::Duration::from_millis(600));
        engine.set_policy(PolicyConfig {
            level: AutonomyLevel::L3FullAuto,
            confirm_high_risk: false,
            ..PolicyConfig::default()
        }).unwrap();
        let kb = KnowledgeBase::default();
        let req = ActionRequest {
            domain: ActionDomain::Script,
            kind: ActionKind::SaveSnapshot { name: Some("eu5_test_cp_1400".into()) },
            intent: "checkpoint".into(),
            formula_refs: vec![],
            expected_delta: None,
            visualize: Some(false),
            dry_run: false,
        };

        // An ACK without a new save cannot promote a stale slot to a checkpoint.
        let (stop, mock) = spawn_mock_bridge_responder(poll.clone(), waiter.clone(), None);
        let failed = engine.submit_action(req.clone(), &kb).await.unwrap();
        assert_eq!(failed.status, "snapshot_failed");
        assert_eq!(failed.ack_payload.unwrap()["ok"], false);
        assert_eq!(db.get_action(&failed.id).unwrap().unwrap().status, "snapshot_failed");
        let backup = saves.join(format!("eu5_api_snapshot.eu5.{}.bak", failed.id));
        assert_eq!(fs::read_to_string(backup).unwrap(), "orphaned slot");
        stop.send(()).unwrap();
        mock.await.unwrap();

        // Two more requests at the same checkpoint must leave all three saves intact.
        let (stop, mock) = spawn_mock_bridge_responder(poll.clone(), waiter, Some(slot.clone()));
        let mut checkpoints = Vec::new();
        for _ in 0..2 {
            let saved = engine.submit_action(req.clone(), &kb).await.unwrap();
            assert_eq!(saved.status, "executed_acked");
            let actual = format!("eu5_test_cp_1400_{}.eu5", saved.id);
            assert_eq!(saved.compiled.snapshot_name.unwrap(), actual);
            assert_eq!(saved.ack_payload.unwrap()["name"], actual);
            assert!(!slot.exists());
            checkpoints.push((saved.id, saves.join(actual)));
        }
        for (id, path) in checkpoints {
            assert!(fs::read_to_string(path).unwrap().contains(&id));
        }
        assert_eq!(fs::read_to_string(original).unwrap(), "player save");

        // A missing source must never dispatch a load of an older slot.
        let load_slot = saves.join("eu5_api_load_slot.eu5");
        fs::write(&load_slot, "old").unwrap();
        let load = ActionRequest {
            kind: ActionKind::LoadSnapshot { name: "missing".into() },
            ..req.clone()
        };
        assert!(engine.submit_action(load, &kb).await.is_err());
        assert_eq!(fs::read_to_string(&load_slot).unwrap(), "old");
        assert_eq!(fs::read(&poll).unwrap(), IDLE_POLL_SCRIPT.as_bytes());
        let load = ActionRequest {
            kind: ActionKind::LoadSnapshot { name: "eu5_test_cp_1400.eu5".into() },
            ..req
        };
        let staged = engine.submit_action(load, &kb).await.unwrap();
        assert_eq!(staged.status, "executed_acked");
        assert_eq!(fs::read_to_string(load_slot).unwrap(), "player save");
        let backup = saves.join(format!("eu5_api_load_slot.eu5.{}.bak", staged.id));
        assert_eq!(fs::read_to_string(backup).unwrap(), "old");
        stop.send(()).unwrap();
        assert_eq!(mock.await.unwrap().len(), 3);
        drop(engine);
        drop(db);
        fs::remove_dir_all(tmp).unwrap();
    }
}
