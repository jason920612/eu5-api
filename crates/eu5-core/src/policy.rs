use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyLevel {
    /// Read-only advisor; no engine actions dispatched.
    L0Observe,
    /// Every action requires explicit user approval before dispatch.
    L1Approve,
    /// Per-domain authorization (some auto, some approve, some blocked).
    L2Delegated,
    /// Full automatic execution (except high-risk actions if guard is enabled).
    L3FullAuto,
}

impl std::fmt::Display for AutonomyLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::L0Observe => write!(f, "l0_observe"),
            Self::L1Approve => write!(f, "l1_approve"),
            Self::L2Delegated => write!(f, "l2_delegated"),
            Self::L3FullAuto => write!(f, "l3_full_auto"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionDomain {
    Navigation,
    Economy,
    Buildings,
    Cabinet,
    Laws,
    Estates,
    Diplomacy,
    Military,
    Time,
    Script,
}

impl ActionDomain {
    pub const ALL: &'static [ActionDomain] = &[
        Self::Navigation,
        Self::Economy,
        Self::Buildings,
        Self::Cabinet,
        Self::Laws,
        Self::Estates,
        Self::Diplomacy,
        Self::Military,
        Self::Time,
        Self::Script,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DomainMode {
    Manual,
    Approve,
    Auto,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PolicyConfig {
    pub level: AutonomyLevel,
    pub confirm_high_risk: bool,
    pub default_visualize: bool,
    pub domains: BTreeMap<ActionDomain, DomainMode>,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        let mut domains = BTreeMap::new();
        for &d in ActionDomain::ALL {
            let mode = match d {
                ActionDomain::Navigation => DomainMode::Auto,
                ActionDomain::Economy
                | ActionDomain::Buildings
                | ActionDomain::Cabinet
                | ActionDomain::Laws
                | ActionDomain::Estates
                | ActionDomain::Time => DomainMode::Approve,
                ActionDomain::Diplomacy | ActionDomain::Military | ActionDomain::Script => {
                    DomainMode::Approve
                }
            };
            domains.insert(d, mode);
        }
        Self {
            level: AutonomyLevel::L1Approve,
            confirm_high_risk: true,
            default_visualize: true,
            domains,
        }
    }
}

impl PolicyConfig {
    pub fn effective_mode(&self, domain: ActionDomain, is_high_risk: bool) -> DomainMode {
        if is_high_risk && self.confirm_high_risk && self.level != AutonomyLevel::L0Observe {
            return match self.domains.get(&domain).copied().unwrap_or(DomainMode::Approve) {
                DomainMode::Manual => DomainMode::Manual,
                _ => DomainMode::Approve,
            };
        }
        match self.level {
            AutonomyLevel::L0Observe => DomainMode::Manual,
            AutonomyLevel::L1Approve => {
                if domain == ActionDomain::Navigation {
                    // Navigation is read-only view switching unless explicitly blocked
                    self.domains.get(&domain).copied().unwrap_or(DomainMode::Auto)
                } else {
                    match self.domains.get(&domain).copied().unwrap_or(DomainMode::Approve) {
                        DomainMode::Manual => DomainMode::Manual,
                        _ => DomainMode::Approve,
                    }
                }
            }
            AutonomyLevel::L2Delegated => {
                self.domains.get(&domain).copied().unwrap_or(DomainMode::Approve)
            }
            AutonomyLevel::L3FullAuto => DomainMode::Auto,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_mode_truth_table() {
        let mut p = PolicyConfig::default();

        // L0Observe always blocks (even navigation, even high-risk)
        p.level = AutonomyLevel::L0Observe;
        p.confirm_high_risk = false;
        assert_eq!(p.effective_mode(ActionDomain::Navigation, false), DomainMode::Manual);
        assert_eq!(p.effective_mode(ActionDomain::Economy, false), DomainMode::Manual);
        assert_eq!(p.effective_mode(ActionDomain::Diplomacy, true), DomainMode::Manual);

        // L1Approve allows Navigation (unless explicitly Manual) and gates mutations
        p.level = AutonomyLevel::L1Approve;
        p.confirm_high_risk = true;
        assert_eq!(p.effective_mode(ActionDomain::Navigation, false), DomainMode::Auto);
        assert_eq!(p.effective_mode(ActionDomain::Economy, false), DomainMode::Approve);
        p.domains.insert(ActionDomain::Economy, DomainMode::Manual);
        assert_eq!(p.effective_mode(ActionDomain::Economy, false), DomainMode::Manual);
        assert_eq!(p.effective_mode(ActionDomain::Economy, true), DomainMode::Manual);

        // L2Delegated respects per-domain setting and downgrades high-risk when guard is on
        p.level = AutonomyLevel::L2Delegated;
        p.domains.insert(ActionDomain::Economy, DomainMode::Auto);
        p.domains.insert(ActionDomain::Diplomacy, DomainMode::Manual);
        assert_eq!(p.effective_mode(ActionDomain::Economy, false), DomainMode::Auto);
        assert_eq!(p.effective_mode(ActionDomain::Economy, true), DomainMode::Approve);
        assert_eq!(p.effective_mode(ActionDomain::Diplomacy, true), DomainMode::Manual);
        p.confirm_high_risk = false;
        assert_eq!(p.effective_mode(ActionDomain::Economy, true), DomainMode::Auto);

        // L3FullAuto executes auto unless high-risk guard is on (and Manual still blocks high-risk)
        p.level = AutonomyLevel::L3FullAuto;
        p.confirm_high_risk = true;
        assert_eq!(p.effective_mode(ActionDomain::Economy, false), DomainMode::Auto);
        assert_eq!(p.effective_mode(ActionDomain::Economy, true), DomainMode::Approve);
        assert_eq!(p.effective_mode(ActionDomain::Diplomacy, true), DomainMode::Manual);
        p.confirm_high_risk = false;
        assert_eq!(p.effective_mode(ActionDomain::Diplomacy, true), DomainMode::Auto);
    }
}
