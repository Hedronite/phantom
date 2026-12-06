//! Deterministic ordering keys for TOPS seam 1 (SPEC-w19 G2).

use std::cmp::Ordering;

use crate::Hit;

const REASON_TIERS: [(&str, u8); 5] = [
    ("local", 0),
    ("crate-path", 1),
    ("use-alias", 2),
    ("self-method", 3),
    ("typed-method", 4),
];

/// Stable rank for an edge reason; lower sorts first.
pub fn reason_tier(reason: &str) -> u8 {
    REASON_TIERS
        .iter()
        .find_map(|(name, tier)| (*name == reason).then_some(*tier))
        .unwrap_or(5)
}

/// Total order for reached tests: `(depth, reason_tier, path, line, name, id)`.
pub fn compare_tests(a: &Hit, b: &Hit) -> Ordering {
    a.depth
        .cmp(&b.depth)
        .then_with(|| reason_tier(&a.via.reason).cmp(&reason_tier(&b.via.reason)))
        .then_with(|| a.symbol.file.cmp(&b.symbol.file))
        .then_with(|| line_cmp(a.symbol.line, b.symbol.line))
        .then_with(|| a.symbol.name.cmp(&b.symbol.name))
        .then_with(|| a.symbol.id.cmp(&b.symbol.id))
}

fn line_cmp(left: Option<i64>, right: Option<i64>) -> Ordering {
    match left {
        None => right.map_or(Ordering::Equal, |_| Ordering::Greater),
        Some(a) => right.map_or(Ordering::Less, |b| a.cmp(&b)),
    }
}

/// Sort `tests` in [`compare_tests`] order.
pub fn sort_tests(tests: &mut [Hit]) {
    tests.sort_by(compare_tests);
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use phantom_fractal_store::SymbolFacts;

    use super::{compare_tests, reason_tier, sort_tests};
    use crate::{Hit, Via};

    fn hit(id: i64, depth: u8, reason: &str, path: &str, line: i64, name: &str) -> Hit {
        Hit {
            symbol: SymbolFacts {
                id,
                name: name.to_owned(),
                kind: "function".to_owned(),
                file: path.to_owned(),
                line: Some(line),
                visibility: "public".to_owned(),
                trait_name: None,
                is_test: true,
                package: None,
                target_kind: None,
                package_workspace_private: None,
            },
            depth,
            confidence: 0.9,
            via: Via {
                callee: 0,
                reason: reason.to_owned(),
                site_file: path.to_owned(),
                site_line: Some(line),
            },
        }
    }

    #[test]
    fn reason_tier_orders_known_reasons() {
        assert!(reason_tier("local") < reason_tier("crate-path"));
        assert!(reason_tier("crate-path") < reason_tier("use-alias"));
        assert!(reason_tier("use-alias") < reason_tier("self-method"));
        assert!(reason_tier("self-method") < reason_tier("typed-method"));
        assert!(reason_tier("typed-method") < reason_tier("other"));
    }

    #[test]
    fn sort_tests_reorders_by_tier() {
        let mut tests = vec![
            hit(2, 1, "use-alias", "a.rs", 1, "b"),
            hit(1, 1, "local", "z.rs", 9, "a"),
        ];
        sort_tests(&mut tests);
        assert_eq!(tests[0].symbol.id, 1);
    }

    #[test]
    fn compare_tests_breaks_depth_ties_by_reason_tier() {
        let a = hit(1, 2, "use-alias", "b.rs", 1, "t");
        let b = hit(2, 2, "local", "a.rs", 9, "t");
        assert_eq!(compare_tests(&a, &b), Ordering::Greater);
    }

    #[test]
    fn compare_tests_breaks_tier_ties_by_path() {
        let a = hit(2, 2, "local", "b.rs", 1, "t");
        let b = hit(1, 2, "local", "a.rs", 1, "t");
        assert_eq!(compare_tests(&a, &b), Ordering::Greater);
    }

    #[test]
    fn compare_tests_orders_lines_with_none_last() {
        let with = hit(1, 1, "local", "a.rs", 5, "t");
        let mut none = hit(2, 1, "local", "a.rs", 0, "u");
        none.symbol.line = None;
        assert_eq!(compare_tests(&with, &none), Ordering::Less);
    }
}
