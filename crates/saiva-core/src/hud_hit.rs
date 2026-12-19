//! Confirm-card hit testing. Only a physical click on Confirm/Cancel counts.

use saiva_protocol::{Origin, SYNTHETIC_INPUT_MARKER};

use crate::traits::ConfirmDecision;

pub const PILL_W: i32 = 280;
pub const PILL_H: i32 = 56;
pub const CONFIRM_H: i32 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmHit {
    Confirm,
    Cancel,
    Miss,
}

/// Click-through is disabled only over the Confirm/Cancel buttons.
pub fn confirm_card_hit(x: i32, y: i32, pending: bool) -> ConfirmHit {
    if !pending || !(PILL_H..CONFIRM_H).contains(&y) || !(0..PILL_W).contains(&x) {
        return ConfirmHit::Miss;
    }
    if x < PILL_W / 2 {
        ConfirmHit::Confirm
    } else {
        ConfirmHit::Cancel
    }
}

pub fn physical_confirm_decision(
    x: i32,
    y: i32,
    pending: bool,
    extra_info: usize,
) -> Option<(ConfirmDecision, Origin)> {
    if extra_info == SYNTHETIC_INPUT_MARKER {
        return None;
    }
    match confirm_card_hit(x, y, pending) {
        ConfirmHit::Confirm => Some((ConfirmDecision::ApprovedPhysical, Origin::LocalPhysical)),
        ConfirmHit::Cancel => Some((ConfirmDecision::Denied, Origin::LocalPhysical)),
        ConfirmHit::Miss => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_button_accepts_physical_click_only() {
        let hit = physical_confirm_decision(20, 80, true, 0).unwrap();
        assert_eq!(hit.0, ConfirmDecision::ApprovedPhysical);
        assert_eq!(hit.1, Origin::LocalPhysical);
        assert!(physical_confirm_decision(20, 80, true, SYNTHETIC_INPUT_MARKER).is_none());
        assert!(physical_confirm_decision(20, 20, true, 0).is_none());
        assert_eq!(
            physical_confirm_decision(200, 80, true, 0).unwrap().0,
            ConfirmDecision::Denied
        );
    }
}
