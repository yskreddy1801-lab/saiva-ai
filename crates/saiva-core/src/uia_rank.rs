//! Priority ranking for UIA snapshots and value readback after typing.

/// Maximum accessibility nodes kept per snapshot.
pub const MAX_RANKED_UIA_NODES: usize = 180;

/// Suffix appended to a type report when the field does not show the text.
pub const READBACK_MISMATCH: &str =
    " [readback: MISMATCH, field does not show the typed text; verify on screen before retyping]";
pub const READBACK_CONFIRMED: &str = " [readback: confirmed]";
pub const READBACK_PASSWORD: &str = " [readback: skipped, password field]";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RankSignals {
    pub focused: bool,
    pub selected: bool,
    pub in_dialog_or_menu: bool,
    pub interactive: bool,
    pub named: bool,
    pub enabled: bool,
}

pub fn rank_score(s: RankSignals) -> u32 {
    [
        (s.focused, 900),
        (s.selected, 850),
        (s.in_dialog_or_menu, 800),
        (s.interactive, 700),
        (s.named, 500),
        (s.enabled, 100),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, v)| v)
    .sum()
}

/// Highest score first (walk order breaks ties), truncated to `cap`.
pub fn rank_and_prune<T>(mut items: Vec<(RankSignals, T)>, cap: usize) -> Vec<T> {
    items.sort_by_key(|(s, _)| std::cmp::Reverse(rank_score(*s)));
    items.into_iter().take(cap).map(|(_, t)| t).collect()
}

/// What could be read back from a field. Password contents are never read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    Text(String),
    Password,
    Unavailable,
}

fn normalize(s: &str) -> String {
    s.replace('\r', "").replace('\u{a0}', " ")
}

/// Status suffix for a type report. Never echoes field contents. `None` when
/// there is nothing useful to say.
pub fn readback_suffix(expected: &str, value: &FieldValue) -> Option<&'static str> {
    let expected = normalize(expected);
    let expected = expected.trim_end_matches('\n');
    if expected.is_empty() {
        return None;
    }
    match value {
        FieldValue::Password => Some(READBACK_PASSWORD),
        FieldValue::Unavailable => None,
        FieldValue::Text(actual) if normalize(actual).contains(expected) => {
            Some(READBACK_CONFIRMED)
        }
        FieldValue::Text(_) => Some(READBACK_MISMATCH),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focused_dialog_and_interactive_nodes_outrank_passive_text() {
        let base = RankSignals {
            named: true,
            enabled: true,
            ..Default::default()
        };
        let items = vec![
            (base, "text"),
            (
                RankSignals {
                    interactive: true,
                    ..base
                },
                "button",
            ),
            (
                RankSignals {
                    in_dialog_or_menu: true,
                    interactive: true,
                    ..base
                },
                "dialog ok",
            ),
            (
                RankSignals {
                    focused: true,
                    selected: true,
                    interactive: true,
                    ..base
                },
                "focused",
            ),
        ];
        assert_eq!(
            rank_and_prune(items, 3),
            vec!["focused", "dialog ok", "button"]
        );
    }

    #[test]
    fn pruning_caps_dense_trees_and_keeps_walk_order_on_ties() {
        let items: Vec<_> = (0..500).map(|i| (RankSignals::default(), i)).collect();
        let kept = rank_and_prune(items, MAX_RANKED_UIA_NODES);
        assert_eq!(kept.len(), MAX_RANKED_UIA_NODES);
        assert_eq!(kept[0], 0);
        assert_eq!(kept[179], 179);
    }

    #[test]
    fn readback_confirms_mismatches_and_never_echoes_contents() {
        let ok = FieldValue::Text("Hi\u{a0}there\r\nsecond".into());
        assert_eq!(
            readback_suffix("Hi there\nsecond", &ok),
            Some(READBACK_CONFIRMED)
        );
        let bad = readback_suffix("hello", &FieldValue::Text("private notes".into())).unwrap();
        assert_eq!(bad, READBACK_MISMATCH);
        assert!(!bad.contains("private"));
        assert_eq!(
            readback_suffix("hunter2", &FieldValue::Password),
            Some(READBACK_PASSWORD)
        );
        assert_eq!(readback_suffix("x", &FieldValue::Unavailable), None);
    }
}
