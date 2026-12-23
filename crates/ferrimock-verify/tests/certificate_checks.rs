//! The certificate checks against their definition.
//!
//! `proofs/Certificates.lean` proves that the conditions suffice; these tests
//! compare the Rust that evaluates the conditions with brute force.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::collections::BTreeSet;

use ferrimock_verify::{ByteSet, CheckCategory, Proof, Sfa};
use proptest::prelude::*;
use rustc_hash::FxHashSet;

fn words() -> Vec<String> {
    let mut all = vec![String::new()];
    let mut layer = vec![String::new()];
    for _ in 0..6 {
        layer = layer
            .iter()
            .flat_map(|w| ["a", "b"].map(|c| format!("{w}{c}")))
            .collect();
        all.extend(layer.iter().cloned());
    }
    all
}

fn arb_language() -> impl Strategy<Value = String> {
    let leaf = prop::sample::select(vec!["a", "b", "[ab]"]).prop_map(str::to_string);
    leaf.prop_recursive(3, 12, 2, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("{a}{b}")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(?:{a}|{b})")),
            inner.prop_map(|a| format!("(?:{a})*")),
        ]
    })
}

proptest! {
    #[test]
    fn a_certificate_never_validates_for_a_language_with_a_word(
        a in arb_language(), b in arb_language(), c in arb_language()
    ) {
        let language = |p: &str| Sfa::from_anchored_regex(p, 4096).unwrap();
        let (a, b, c) = (language(&a), language(&b), language(&c));
        let candidates = [
            a.intersect(&b, 4096).unwrap(),
            a.difference(&b, 4096).unwrap(),
            b.difference(&c, 4096).unwrap(),
            c.difference(&a.union(&b, 4096).unwrap(), 4096).unwrap(),
            Sfa::empty(),
        ];
        let words = words();
        for holder in &candidates {
            let has_word = words.iter().any(|w| holder.accepts(w));
            prop_assert!(!(has_word && holder.is_empty()));
            prop_assert_eq!(holder.is_empty(), holder.shortest_witness().is_none());
            let Some(certificate) = holder.emptiness_certificate() else { continue };
            for other in &candidates {
                if certificate.validates(other) {
                    prop_assert!(!words.iter().any(|w| other.accepts(w)));
                }
            }
        }
    }

    #[test]
    fn an_invariant_is_accepted_only_when_no_reachable_state_is_bad(
        edges in prop::collection::vec((0u8..6, 0u8..6), 0..14),
        claimed in prop::collection::btree_set(0u8..6, 0..6),
        bad in prop::collection::btree_set(0u8..6, 0..3),
    ) {
        let next = |s: u8| edges.iter().filter(|(f, _)| *f == s).map(|(_, t)| *t).collect::<Vec<_>>();
        let mut reachable = BTreeSet::from([0u8]);
        let mut stack = vec![0u8];
        while let Some(state) = stack.pop() {
            for target in next(state) {
                if reachable.insert(target) {
                    stack.push(target);
                }
            }
        }
        let safe = reachable.is_disjoint(&bad);
        let prove = |set: &BTreeSet<u8>| {
            let set: FxHashSet<u8> = set.iter().copied().collect();
            Proof::by_inductive_invariant(
                CheckCategory::Machine, "m", "safe", &0u8, &set,
                |s| Some(next(*s)), |s| bad.contains(s),
            ).is_some()
        };
        prop_assert!(!prove(&claimed) || safe);
        prop_assert_eq!(prove(&reachable), safe);
    }
}

#[test]
fn a_byte_range_holds_exactly_its_bytes() {
    for lo in 0..=u8::MAX {
        for hi in 0..=u8::MAX {
            let set = ByteSet::range(lo, hi);
            for edge in [
                lo.wrapping_sub(1),
                lo,
                hi,
                hi.wrapping_add(1),
                lo / 2 + hi / 2,
            ] {
                assert_eq!(set.contains(edge), (lo..=hi).contains(&edge));
            }
        }
    }
}

/// `\d` and `\w` are hundreds of Unicode ranges; as plain alternations they
/// made building the automaton of an ordinary route take minutes.
#[test]
fn unicode_classes_stay_small() {
    for pattern in [
        r"^/api/v(?P<version>\d+)/(?P<resource>\w+)/(?P<id>[a-f0-9-]+)$",
        r"^/(\w+)/(\w+)/(\w+)/(\w+)$",
        r"^[^\W\d]+\.\S+$",
        r"^\d{4}-\d{2}-\d{2}$",
    ] {
        let language = Sfa::from_regex(pattern, 16_384).unwrap();
        assert!(
            language.state_count() < 1_500,
            "{pattern}: {}",
            language.state_count()
        );
        let regex = regex::Regex::new(pattern).unwrap();
        for text in [
            "/api/v1/users/a-1",
            "/api/v\u{661}/\u{e9}t\u{e9}/0",
            "/a/b/c/d",
            "/a/b/c/",
            "/\u{4e2d}/_/9/z",
            "a.b",
            "1.b",
            "\u{3b1}.\u{20ac}",
            "2024-01-31",
            "2024-1-31",
            "\u{661}\u{662}\u{663}\u{664}-01-02",
        ] {
            assert_eq!(
                language.accepts(text),
                regex.is_match(text),
                "{pattern} on {text}"
            );
        }
    }
}

/// Every word of up to four letters, against the engine that runs the patterns.
#[test]
fn anchored_alternatives_mean_what_the_regex_engine_says() {
    let letters = ["a", "b", "\r", "\n"];
    let mut words = vec![String::new()];
    let mut layer = words.clone();
    for _ in 0..4 {
        layer = layer
            .iter()
            .flat_map(|w| letters.map(|c| format!("{w}{c}")))
            .collect();
        words.extend(layer.iter().cloned());
    }
    let pairs = |anchors: &[&str]| {
        let mut all = vec![String::new()];
        for a in anchors {
            all.push((*a).to_string());
            all.extend(anchors.iter().map(|b| format!("{a}{b}")));
        }
        all
    };
    let starts = pairs(&["^", "(?m:^)", "(?mR:^)"]);
    let ends = pairs(&["$", "(?m:$)", "(?mR:$)"]);
    let cores = [
        "", "a", "b", r"\n", r"\r", r"a\n", r"\n?a", r"\r\n", "[^a]", r"\r?",
    ];
    let mut wrong = Vec::new();
    let mut compared = 0;
    for start in &starts {
        for end in &ends {
            for core in cores {
                for pattern in [
                    format!("{start}{core}{end}"),
                    format!("{start}{core}|(?:a{end})|^b$"),
                ] {
                    let runtime = regex::Regex::new(&pattern).unwrap();
                    let Ok(model) = Sfa::from_regex(&pattern, 4096) else {
                        continue;
                    };
                    compared += 1;
                    let differs = |w: &&String| model.accepts(w) != runtime.is_match(w);
                    if let Some(word) = words.iter().find(differs) {
                        wrong.push(format!("{pattern:?} on {word:?}"));
                    }
                }
            }
        }
    }
    assert!(compared > 2_500, "only {compared} patterns were compared");
    assert!(
        wrong.is_empty(),
        "{} differ: {:#?}",
        wrong.len(),
        &wrong[..wrong.len().min(12)]
    );
}

#[test]
fn a_long_list_of_alternatives_stays_small() {
    let list: Vec<String> = (0..200).map(|n| format!("/item{n}")).collect();
    let model = Sfa::from_regex(&list.join("|"), 16_384).unwrap();
    assert!(model.state_count() < 2_000, "{}", model.state_count());
    assert!(model.accepts("/a/item150/b"));
    assert!(!model.accepts("/a/items"));
}
