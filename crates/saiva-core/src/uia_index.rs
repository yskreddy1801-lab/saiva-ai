//! Stable `#N` indexing that drops password nodes before numbering.

use crate::traits::AccessibilityNode;

/// Assign 1-based ids to non-password nodes in walk order.
pub fn index_visible_nodes(nodes: Vec<AccessibilityNode>) -> Vec<AccessibilityNode> {
    let mut out = Vec::new();
    let mut id = 1u32;
    for mut node in nodes {
        if node.is_password {
            continue;
        }
        node.id = id;
        id = id.saturating_add(1);
        out.push(node);
    }
    out
}

pub fn find_indexed(nodes: &[AccessibilityNode], id: u32) -> Option<&AccessibilityNode> {
    nodes.iter().find(|n| n.id == id && !n.is_password)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, password: bool) -> AccessibilityNode {
        AccessibilityNode {
            id: 0,
            name: name.into(),
            role: "element".into(),
            is_password: password,
            enabled: true,
            bounds: (0, 0, 10, 10),
        }
    }

    #[test]
    fn password_nodes_are_excluded_and_ids_stay_stable() {
        let indexed = index_visible_nodes(vec![
            node("OK", false),
            node("Password", true),
            node("Cancel", false),
        ]);
        assert_eq!(indexed.len(), 2);
        assert_eq!(indexed[0].id, 1);
        assert_eq!(indexed[1].id, 2);
        assert_eq!(find_indexed(&indexed, 2).unwrap().name, "Cancel");
        assert!(find_indexed(&indexed, 3).is_none());
    }
}
