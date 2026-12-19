//! `#N` dispatch helpers: password exclusion and preferred UIA patterns.

use crate::traits::AccessibilityNode;
use crate::uia_index::find_indexed;
use crate::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiaPattern {
    Invoke,
    Toggle,
    SelectionItem,
    ExpandCollapse,
    Value,
    Focus,
}

/// Patterns tried, in order, when pressing a cached `#N` node.
pub fn press_pattern_order() -> [UiaPattern; 4] {
    [
        UiaPattern::Invoke,
        UiaPattern::Toggle,
        UiaPattern::SelectionItem,
        UiaPattern::ExpandCollapse,
    ]
}

pub fn require_actionable_node(
    nodes: &[AccessibilityNode],
    id: u32,
) -> Result<&AccessibilityNode, CoreError> {
    let node = find_indexed(nodes, id).ok_or(CoreError::MissingElement(id))?;
    if node.is_password {
        return Err(CoreError::PasswordExcluded);
    }
    if !node.enabled {
        return Err(CoreError::Backend(format!("element #{id} is disabled")));
    }
    Ok(node)
}

/// Convert a screen click into client coordinates for `PostMessageW`.
pub fn screen_to_client(screen_x: i32, screen_y: i32, origin_x: i32, origin_y: i32) -> (i32, i32) {
    (screen_x - origin_x, screen_y - origin_y)
}

pub fn client_lparam(client_x: i32, client_y: i32) -> isize {
    ((client_y as u32) << 16 | (client_x as u32 & 0xffff)) as isize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index_visible_nodes;

    fn node(id: u32, name: &str, password: bool) -> AccessibilityNode {
        AccessibilityNode {
            id,
            name: name.into(),
            role: "button".into(),
            is_password: password,
            enabled: true,
            bounds: (0, 0, 10, 10),
        }
    }

    #[test]
    fn hash_n_dispatch_skips_passwords_and_missing_ids() {
        let indexed = index_visible_nodes(vec![
            node(0, "Save", false),
            node(0, "Password", true),
            node(0, "Cancel", false),
        ]);
        assert_eq!(require_actionable_node(&indexed, 1).unwrap().name, "Save");
        assert_eq!(require_actionable_node(&indexed, 2).unwrap().name, "Cancel");
        assert!(matches!(
            require_actionable_node(&indexed, 3),
            Err(CoreError::MissingElement(3))
        ));
        assert_eq!(press_pattern_order()[0], UiaPattern::Invoke);
        assert_eq!(screen_to_client(120, 80, 100, 50), (20, 30));
        assert_eq!(client_lparam(20, 30), ((30u32) << 16 | 20) as isize);
    }
}
