use eu5_bridge::PolicyEngine;
use eu5_core::{AppConfig, BusEvent};
use eu5_knowledge::KnowledgeBase;
use eu5_state::{spawn_watchers, BridgeAckWaiter, StateDb};
use notify::RecommendedWatcher;
use std::sync::Arc;
use tokio::sync::broadcast;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub kb: Arc<KnowledgeBase>,
    pub db: Arc<StateDb>,
    pub policy: Arc<PolicyEngine>,
    pub bus: broadcast::Sender<BusEvent>,
    #[allow(dead_code)]
    pub ack_waiter: Arc<BridgeAckWaiter>,
    pub _watcher: Arc<Option<RecommendedWatcher>>,
}

impl AppState {
    pub fn bootstrap(config: AppConfig, start_watcher: bool) -> anyhow::Result<Self> {
        let kb = Arc::new(KnowledgeBase::load(&config));
        let db = Arc::new(StateDb::open(&config.data_dir)?);
        let (bus, _) = broadcast::channel::<BusEvent>(256);
        let ack_waiter = Arc::new(BridgeAckWaiter::default());
        let user_data_dir = config.resolved_user_data_dir();
        let bridge_mod_dir = config.resolved_bridge_mod_dir();

        let policy = Arc::new(PolicyEngine::new(
            &config.data_dir,
            user_data_dir.clone(),
            bridge_mod_dir,
            db.clone(),
            bus.clone(),
            ack_waiter.clone(),
        ));

        let watcher = if start_watcher {
            user_data_dir.and_then(|udir| {
                spawn_watchers(udir, db.clone(), bus.clone(), ack_waiter.clone())
            })
        } else {
            None
        };

        Ok(Self {
            config,
            kb,
            db,
            policy,
            bus,
            ack_waiter,
            _watcher: Arc::new(watcher),
        })
    }
}
