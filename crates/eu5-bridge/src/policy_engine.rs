use crate::compiler::{compile_action, ActionRequest, CompiledPayload, IDLE_POLL_SCRIPT};
use chrono::Utc;
use eu5_core::{BusEvent, CoreError, DomainMode, PolicyConfig, Result};
use eu5_knowledge::KnowledgeBase;
use eu5_state::{ActionLogRecord, BridgeAckWaiter, StateDb};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::fs;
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
            ack_timeout: std::time::Duration::from_secs(4),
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
        compiled: CompiledPayload,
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

        // If LoadSnapshot, copy requested save into fixed load slot before dispatch (zero dynamic flags)
        if let crate::compiler::ActionKind::LoadSnapshot { .. } = &req.kind {
            if let (Some(ref udir), Some(ref snap)) = (&self.user_data_dir, &compiled.snapshot_name) {
                let saves_dir = udir.join("save games");
                let src = saves_dir.join(snap);
                let slot = saves_dir.join("eu5_api_load_slot.eu5");
                if src.exists() && src != slot {
                    fs::copy(&src, &slot)?;
                }
            }
        }

        // Register ACK waiter before writing bridge file
        let ack_rx = if compiled.expects_ack {
            Some(self.ack_waiter.register(compiled.ack_key.clone()))
        } else {
            None
        };

        // Write idempotent poll script (UTF-8 BOM) for poll_script or visual+effect combos
        let poll_path = self.user_data_dir.as_ref().map(|u| u.join("run").join("eu5_api_poll.txt"));
        if let (Some(ref dest), Some(ref script)) = (&poll_path, &compiled.run_script_content) {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let tmp = dest.with_extension("txt.tmp");
            let bom_content = format!("\u{FEFF}{script}");
            fs::write(&tmp, bom_content.as_bytes())?;
            fs::rename(&tmp, dest)?;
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

        let (status, msg, ack_payload) = if let Some(rx) = ack_rx {
            let res = tokio::time::timeout(self.ack_timeout, rx).await;
            // Always reset poll file to valid silent no-op after execution/timeout
            if let Some(ref dest) = poll_path {
                let _ = fs::write(dest, IDLE_POLL_SCRIPT.as_bytes());
            }
            match res {
                Ok(Ok(mut payload)) => {
                    // For SaveSnapshot, rename fixed slot eu5_api_snapshot.eu5 -> requested name after flush
                    if let crate::compiler::ActionKind::SaveSnapshot { .. } = &req.kind {
                        if let (Some(ref udir), Some(ref snap)) = (&self.user_data_dir, &compiled.snapshot_name) {
                            let saves_dir = udir.join("save games");
                            let slot = saves_dir.join("eu5_api_snapshot.eu5");
                            let dest = saves_dir.join(snap);
                            if slot != dest {
                                let mut last_len: Option<u64> = None;
                                for _ in 0..20 {
                                    if let Ok(m) = fs::metadata(&slot) {
                                        let sz = m.len();
                                        if sz > 0 && last_len == Some(sz) {
                                            break;
                                        }
                                        last_len = Some(sz);
                                    }
                                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                                }
                                if slot.exists() {
                                    if dest.exists() {
                                        let _ = fs::remove_file(&dest);
                                    }
                                    let _ = fs::rename(&slot, &dest);
                                    if let Some(obj) = payload.as_object_mut() {
                                        obj.insert("name".to_string(), serde_json::json!(snap));
                                    }
                                }
                            }
                        }
                    }
                    (
                        "executed_acked".to_string(),
                        "Dispatched to live EU5 bridge and received @@EU5API_ACK.".to_string(),
                        Some(payload),
                    )
                }
                _ => {
                    self.ack_waiter.cancel(&compiled.ack_key);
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
    use crate::compiler::ActionKind;
    use eu5_core::{ActionDomain, AutonomyLevel};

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

        let (stop_tx, responder) = spawn_mock_bridge_responder(poll_path.clone(), waiter.clone());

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

        let _ = fs::remove_dir_all(&tmp);
    }
}
