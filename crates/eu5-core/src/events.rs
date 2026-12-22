use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BusEvent {
    LiveGameLog {
        timestamp: DateTime<Utc>,
        source: String,
        event_type: String,
        message: String,
    },
    BridgeAck {
        timestamp: DateTime<Utc>,
        req_id: String,
        ok: bool,
        payload: serde_json::Value,
    },
    BridgeTelemetry {
        timestamp: DateTime<Utc>,
        event: String,
        payload: serde_json::Value,
    },
    SaveUpdated {
        timestamp: DateTime<Utc>,
        filename: String,
        size_bytes: u64,
        format: String,
    },
    PolicyChanged {
        timestamp: DateTime<Utc>,
        level: String,
    },
    ActionStatusChanged {
        timestamp: DateTime<Utc>,
        action_id: String,
        status: String,
        domain: String,
        intent: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_event_serde_roundtrip_all_variants() {
        let now = Utc::now();
        let events = vec![
            BusEvent::LiveGameLog {
                timestamp: now,
                source: "game.log".into(),
                event_type: "war".into(),
                message: "WAR: A on B".into(),
            },
            BusEvent::BridgeAck {
                timestamp: now,
                req_id: "r1".into(),
                ok: true,
                payload: serde_json::json!({"pong": true}),
            },
            BusEvent::BridgeTelemetry {
                timestamp: now,
                event: "gui_boot".into(),
                payload: serde_json::json!({"ok": true}),
            },
            BusEvent::SaveUpdated {
                timestamp: now,
                filename: "test.eu5".into(),
                size_bytes: 1234,
                format: "SAV0300".into(),
            },
            BusEvent::PolicyChanged {
                timestamp: now,
                level: "l1_approve".into(),
            },
            BusEvent::ActionStatusChanged {
                timestamp: now,
                action_id: "a1".into(),
                status: "pending_approval".into(),
                domain: "economy".into(),
                intent: "test".into(),
            },
        ];

        for ev in events {
            let s = serde_json::to_string(&ev).unwrap();
            let back: BusEvent = serde_json::from_str(&s).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), s);
        }
    }
}
