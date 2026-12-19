use crate::config::AppConfig;
use crate::error::BrainError;
use crate::memlayer::MemlayerClient;
use crate::roles::{Role, RoleBinding};

#[derive(Debug, Clone)]
pub struct RoutePlan {
    pub speech: RoleBinding,
    pub brain: RoleBinding,
    pub decide: RoleBinding,
    pub motor: RoleBinding,
    pub verify: RoleBinding,
    pub memlayer: Option<MemlayerClient>,
}

impl RoutePlan {
    pub fn from_config(cfg: &AppConfig) -> Result<Self, BrainError> {
        if cfg.routing.brain.trim().is_empty() {
            return Err(BrainError::BrainRequired);
        }
        Ok(Self {
            speech: cfg.binding(Role::Speech),
            brain: cfg.binding(Role::Brain),
            decide: cfg.binding(Role::Decide),
            motor: cfg.binding(Role::Motor),
            verify: cfg.binding(Role::Verify),
            memlayer: MemlayerClient::from_config(&cfg.memlayer),
        })
    }

    pub fn binding(&self, role: Role) -> &RoleBinding {
        match role {
            Role::Speech => &self.speech,
            Role::Brain => &self.brain,
            Role::Decide => &self.decide,
            Role::Motor => &self.motor,
            Role::Verify => &self.verify,
        }
    }
}

/// Local decide/motor/verify heuristics used when no remote model is bound.
pub fn local_decide_addressed(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty()
}

pub fn local_motor_center(width: u32, height: u32) -> (i32, i32) {
    ((width / 2) as i32, (height / 2) as i32)
}

pub fn local_verify_changed(before: &[u8], after: &[u8]) -> bool {
    before != after
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn five_roles_resolve_from_default_config() {
        let plan = RoutePlan::from_config(&AppConfig::default()).unwrap();
        assert_eq!(plan.speech.spec, "parakeet:v3");
        assert_eq!(plan.brain.spec, "fake:demo");
        assert_eq!(plan.decide.spec, "local:heuristic");
        assert_eq!(plan.motor.spec, "local:direct");
        assert_eq!(plan.verify.spec, "local:os");
        assert_eq!(plan.binding(Role::Brain).provider(), "fake");
        assert!(plan.memlayer.is_none());
    }
}
