//! What somebody changed in a file, and what is new in it, as one.

use std::collections::BTreeMap;

use serde_json::{Map as JsonMap, Value as JsonValue};

/// A place where both changed the same lines. What was there is kept.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Conflict {
    /// The line of the merged file that it is at.
    pub line: usize,
    /// What would be there otherwise.
    pub learned: String,
}

const MOST_COMPARED: usize = 25_000_000;

/// Pairs of lines that are the same, in order.
fn same_lines(one: &[&str], other: &[&str]) -> Vec<(usize, usize)> {
    let start = one.iter().zip(other).take_while(|(a, b)| a == b).count();
    let rest = one.len().min(other.len()) - start;
    let backward = one.iter().rev().zip(other.iter().rev());
    let end = backward.take(rest).take_while(|(a, b)| a == b).count();
    let mut pairs: Vec<(usize, usize)> = (0..start).map(|at| (at, at)).collect();

    let (a, b) = (
        one.get(start..one.len() - end).unwrap_or_default(),
        other.get(start..other.len() - end).unwrap_or_default(),
    );
    // Two parts so long that have nothing at their ends in common are two files.
    if a.len().saturating_mul(b.len()) > MOST_COMPARED {
        let (one, other) = (one.len() - end, other.len() - end);
        pairs.extend((0..end).map(|at| (one + at, other + at)));
        return pairs;
    }
    // The longest common part, by its length from each place on.
    let width = b.len() + 1;
    let mut longest = vec![0_u32; (a.len() + 1) * width];
    let at = |i: usize, j: usize| i * width + j;
    let of = |longest: &[u32], i, j| longest.get(at(i, j)).copied().unwrap_or(0);
    for (i, line) in a.iter().enumerate().rev() {
        for (j, held) in b.iter().enumerate().rev() {
            let length = if line == held {
                of(&longest, i + 1, j + 1) + 1
            } else {
                of(&longest, i + 1, j).max(of(&longest, i, j + 1))
            };
            if let Some(place) = longest.get_mut(at(i, j)) {
                *place = length;
            }
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a.get(i) == b.get(j) {
            pairs.push((start + i, start + j));
            (i, j) = (i + 1, j + 1);
        } else if of(&longest, i + 1, j) >= of(&longest, i, j + 1) {
            i += 1;
        } else {
            j += 1;
        }
    }
    let (one, other) = (one.len() - end, other.len() - end);
    pairs.extend((0..end).map(|at| (one + at, other + at)));
    pairs
}

/// `mine` with what is new in `learned`, where both come from `base`.
#[must_use]
pub fn lines(base: &str, mine: &str, learned: &str) -> (String, Vec<Conflict>) {
    if mine == base || mine == learned {
        return (learned.to_string(), Vec::new());
    }
    if learned == base {
        return (mine.to_string(), Vec::new());
    }
    let split = |text| str::split_inclusive(text, '\n').collect::<Vec<_>>();
    let (base, mine, learned) = (split(base), split(mine), split(learned));
    let in_mine: BTreeMap<usize, usize> = same_lines(&base, &mine).into_iter().collect();
    let in_learned: BTreeMap<usize, usize> = same_lines(&base, &learned).into_iter().collect();

    let mut out: Vec<&str> = Vec::new();
    let mut conflicts = Vec::new();
    let mut joined: Vec<(usize, String)> = Vec::new();
    let (mut b, mut m, mut l) = (0, 0, 0);
    loop {
        // The next line that all three have, and what is before it in each.
        let next =
            (b..base.len()).find_map(|at| Some((at, *in_mine.get(&at)?, *in_learned.get(&at)?)));
        let (to_b, to_m, to_l) = next.unwrap_or((base.len(), mine.len(), learned.len()));
        let part = |lines: &[&'_ str], from: usize, to: usize| -> String {
            lines.get(from..to).unwrap_or_default().concat()
        };
        let (was, has, wants) = (
            part(&base, b, to_b),
            part(&mine, m, to_m),
            part(&learned, l, to_l),
        );
        let kept = if has == was {
            learned.get(l..to_l)
        } else if was.is_empty() && wants != has {
            // Each has added something of its own here.
            out.extend(mine.get(m..to_m).unwrap_or_default());
            learned.get(l..to_l)
        } else if let Some(names) = imported(&has, &wants) {
            joined.push((out.len(), names));
            mine.get(m..to_m)
        } else {
            if wants != was && wants != has {
                conflicts.push(Conflict {
                    line: out.len() + 1,
                    learned: wants,
                });
            }
            mine.get(m..to_m)
        };
        out.extend(kept.unwrap_or_default());
        let Some((at_b, at_m, at_l)) = next else {
            break;
        };
        out.extend(mine.get(at_m));
        (b, m, l) = (at_b + 1, at_m + 1, at_l + 1);
    }
    for (at, line) in &joined {
        if let Some(place) = out.get_mut(*at) {
            *place = line;
        }
    }
    (out.concat(), conflicts)
}

/// Two imports from one place as one, with the names of both.
fn imported(one: &str, other: &str) -> Option<String> {
    let parts = |line: &str| {
        let (names, from) = line
            .strip_suffix('\n')
            .filter(|line| !line.contains('\n'))?
            .strip_prefix("import {")?
            .split_once('}')?;
        let names = names.split(',').map(|name| name.trim().to_string());
        let names: Vec<String> = names.filter(|name| !name.is_empty()).collect();
        Some((names, from.to_string()))
    };
    let ((mut names, from), (more, other_from)) = (parts(one)?, parts(other)?);
    if from != other_from {
        return None;
    }
    names.extend(more);
    names.sort_by_key(|name| name.to_ascii_lowercase());
    names.dedup();
    Some(format!("import {{ {} }}{from}\n", names.join(", ")))
}

type Records = JsonMap<String, JsonValue>;

/// [`lines`] for records by type: a record that somebody changed or took away
/// stays so, and new ones come after the others. None if it is something else.
#[must_use]
pub fn records(base: &str, mine: &str, learned: &str) -> Option<Records> {
    let read = |text: &str| serde_json::from_str::<Records>(text).ok();
    let (base, mine, learned) = (read(base)?, read(mine)?, read(learned)?);
    let mut merged = mine;
    for (name, new) in learned {
        let new = new.as_array()?;
        let Some(held) = merged.get_mut(&name) else {
            if !base.contains_key(&name) {
                merged.insert(name, new.clone().into());
            }
            continue;
        };
        let held = held.as_array_mut()?;
        let none = Vec::new();
        let known = base
            .get(&name)
            .and_then(JsonValue::as_array)
            .unwrap_or(&none);
        let key = key_of([new, known])?;
        let find = |records: &[JsonValue], record: &JsonValue| {
            records
                .iter()
                .position(|other| other.get(&key) == record.get(&key))
        };
        for record in new {
            let was = find(known, record).and_then(|at| known.get(at));
            match (find(held, record), was) {
                (Some(at), Some(was)) if held.get(at) == Some(was) => {
                    if let Some(place) = held.get_mut(at) {
                        *place = record.clone();
                    }
                }
                // Changed or taken away, which is not for us to undo.
                (Some(_), _) | (None, Some(_)) => {}
                (None, None) => held.push(record.clone()),
            }
        }
    }
    Some(merged)
}

/// `id`, or the first field that tells the records of each list apart.
fn key_of(lists: [&[JsonValue]; 2]) -> Option<String> {
    let all = || lists.into_iter().flatten();
    let Some(first) = all().next() else {
        return Some("id".to_string());
    };
    let is_key = |name: &&String| {
        lists.iter().all(|records| {
            let mut held = std::collections::BTreeSet::new();
            records.iter().all(|record| {
                let value = record.get(name.as_str());
                value.is_some_and(|value| {
                    (value.is_string() || value.is_number()) && held.insert(value.to_string())
                })
            })
        })
    };
    let names = first.as_object()?;
    let id = names.keys().find(|name| *name == "id");
    id.into_iter().chain(names.keys()).find(is_key).cloned()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn both_changes_are_there() {
        let base = "a\nb\nc\nd\n";
        let (merged, conflicts) = lines(base, "a\nB\nc\nd\n", "a\nb\nc\nnew\nd\ne\n");
        assert_eq!(merged, "a\nB\nc\nnew\nd\ne\n");
        assert!(conflicts.is_empty());
    }

    #[test]
    fn of_two_changes_in_one_place_mine_stays() {
        let (merged, conflicts) = lines("a\nb\nc\n", "a\nmine\nc\n", "a\nother\nc\nd\n");
        assert_eq!(merged, "a\nmine\nc\nd\n");
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts.first().unwrap().line, 2);
        assert_eq!(conflicts.first().unwrap().learned, "other\n");
    }

    #[test]
    fn both_add_at_the_end_and_import_what_they_need() {
        let base = "import { serve } from \"a\";\n[\n];\n";
        let mine = "import { http, serve } from \"a\";\n[\n  mine,\n];\n";
        let learned = "import { delay, serve } from \"a\";\n[\n  other,\n];\n";
        let (merged, conflicts) = lines(base, mine, learned);
        assert_eq!(
            merged,
            "import { delay, http, serve } from \"a\";\n[\n  mine,\n  other,\n];\n"
        );
        assert!(conflicts.is_empty());
    }

    #[test]
    fn records_keep_what_was_done_to_them() {
        let base = r#"{ "A": [{ "id": 1, "n": 1 }, { "id": 2, "n": 1 }, { "id": 3, "n": 1 }] }"#;
        let mine = r#"{ "A": [{ "id": 1, "n": 9 }, { "id": 3, "n": 1 }, { "id": 8, "n": 8 }] }"#;
        let learned = r#"{ "A": [{ "id": 1, "n": 2 }, { "id": 2, "n": 2 }, { "id": 3, "n": 2 }, { "id": 4, "n": 2 }], "B": [] }"#;
        let merged = records(base, mine, learned).unwrap();
        let wanted = serde_json::json!({
            "A": [{ "id": 1, "n": 9 }, { "id": 3, "n": 2 }, { "id": 8, "n": 8 }, { "id": 4, "n": 2 }],
            "B": [],
        });
        assert_eq!(JsonValue::from(merged), wanted);
    }

    #[test]
    fn records_are_told_apart_by_what_does_that() {
        let base = r#"{ "P": [{ "kind": "a", "sku": "x" }, { "kind": "a", "sku": "y" }] }"#;
        let mine = base.replace("\"x\" }", "\"x\", \"n\": 1 }");
        let learned = base.replace("] }", ", { \"kind\": \"a\", \"sku\": \"z\" }] }");
        let merged = records(base, &mine, &learned).unwrap();
        let wanted = serde_json::json!({ "P": [
            { "kind": "a", "sku": "x", "n": 1 },
            { "kind": "a", "sku": "y" },
            { "kind": "a", "sku": "z" },
        ] });
        assert_eq!(JsonValue::from(merged), wanted);
    }

    proptest! {
        /// Whoever changed nothing gets the new file, and nobody loses a change
        /// where there is nothing new.
        #[test]
        fn one_change_is_all_there_is(base in "([abc]\n){0,8}", other in "([abcd]\n){0,8}") {
            prop_assert_eq!(&lines(&base, &base, &other).0, &other);
            prop_assert_eq!(&lines(&base, &other, &base).0, &other);
            prop_assert_eq!(lines(&base, &other, &other), (other, Vec::new()));
        }

        /// Lines that somebody added are there, in order, whatever came anew.
        #[test]
        fn no_line_of_mine_is_lost(
            base in "([abc]\n){0,8}",
            learned in "([abcd]\n){0,8}",
            at in 0_usize..9,
        ) {
            let mut mine: Vec<&str> = base.split_inclusive('\n').collect();
            mine.insert(at.min(mine.len()), "mine\n");
            let (merged, _) = lines(&base, &mine.concat(), &learned);
            prop_assert_eq!(merged.matches("mine\n").count(), 1);
        }
    }
}
