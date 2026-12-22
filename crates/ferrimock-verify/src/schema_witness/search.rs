//! Search for a value satisfying a conjunction of schemas.
//!
//! The search is incomplete by design: finding nothing says nothing. Callers
//! evaluate what it returns.

use std::collections::BTreeSet;

use serde_json::{Map as JsonMap, Value as JsonValue, json};

use super::decimal::Decimal;
use super::expr::{AdditionalExpr, SchemaExpr, TypeMask, evaluate, not};
use super::strings;
use super::subtype::{ArrayFacts, ObjectFacts, assume, exclusive_branches, restrict};
use crate::sfa::ByteSet;

const MAX_STEPS: usize = 4096;
const MAX_CANDIDATE_ITEMS: usize = 4096;
const MAX_CANDIDATE_STRING: usize = 100_000;

/// One value satisfying every conjunct, if the search comes across it.
pub(super) fn find(conjuncts: &[SchemaExpr], max_states: usize) -> Option<JsonValue> {
    Search {
        max_states,
        steps: 0,
    }
    .solve(conjuncts)
}

struct Search {
    max_states: usize,
    steps: usize,
}

fn satisfies(conjuncts: &[SchemaExpr], value: &JsonValue) -> bool {
    conjuncts.iter().all(|c| evaluate(c, value) == Some(true))
}

impl Search {
    fn spend(&mut self) -> Option<()> {
        self.steps += 1;
        (self.steps <= MAX_STEPS).then_some(())
    }

    fn solve(&mut self, conjuncts: &[SchemaExpr]) -> Option<JsonValue> {
        self.spend()?;
        if conjuncts.iter().all(|c| matches!(c, SchemaExpr::Top)) {
            return Some(json!({}));
        }
        let constrains = |kind: TypeMask| {
            conjuncts.iter().any(|c| {
                c.any(&mut |e| match e {
                    SchemaExpr::Object { .. } => kind == TypeMask::OBJECT,
                    SchemaExpr::Array { .. } => kind == TypeMask::ARRAY,
                    SchemaExpr::String { .. } => kind == TypeMask::STRING,
                    SchemaExpr::Number { .. } => {
                        matches!(kind, TypeMask::INTEGER | TypeMask::FRACTION)
                    }
                    _ => false,
                })
            })
        };
        let mut kinds = [
            TypeMask::OBJECT,
            TypeMask::STRING,
            TypeMask::INTEGER,
            TypeMask::FRACTION,
            TypeMask::ARRAY,
            TypeMask::BOOL,
            TypeMask::NULL,
        ];
        kinds.sort_by_key(|kind| (!constrains(*kind), *kind == TypeMask::OBJECT));
        kinds
            .into_iter()
            .find_map(|kind| self.solve_kind(kind, conjuncts))
    }

    fn solve_kind(&mut self, kind: TypeMask, conjuncts: &[SchemaExpr]) -> Option<JsonValue> {
        let restricted: Vec<SchemaExpr> = conjuncts.iter().map(|c| restrict(c, kind)).collect();
        if restricted.iter().any(|c| matches!(c, SchemaExpr::Bottom)) {
            return None;
        }
        let accept = |value: &JsonValue| satisfies(conjuncts, value);
        match kind {
            TypeMask::NULL => Some(JsonValue::Null).filter(accept),
            TypeMask::BOOL => [true, false].map(JsonValue::Bool).into_iter().find(accept),
            TypeMask::STRING => self.string(&restricted).find(accept),
            TypeMask::INTEGER | TypeMask::FRACTION => numbers(&restricted).into_iter().find(accept),
            _ => {
                let mut known = Vec::new();
                for conjunct in restricted {
                    assume(conjunct, &mut known);
                }
                self.alternatives(kind, known, Vec::new(), &accept)
            }
        }
    }

    fn string(&self, restricted: &[SchemaExpr]) -> impl Iterator<Item = JsonValue> + use<> {
        let mut out: Vec<String> = Vec::new();
        for conjunct in restricted {
            conjunct.any(&mut |e| {
                match e {
                    SchemaExpr::Const(JsonValue::String(s)) => out.push(s.clone()),
                    SchemaExpr::Enum(values) => {
                        out.extend(values.iter().filter_map(|v| v.as_str().map(str::to_string)));
                    }
                    SchemaExpr::Format(name) => {
                        out.extend(strings::format_sample(name).map(str::to_string));
                    }
                    _ => {}
                }
                false
            });
        }
        let known =
            strings::bounds(&SchemaExpr::AllOf(restricted.to_vec())).inner_sfa(self.max_states);
        let mut control = ByteSet::range(0x00, 0x1F);
        control.insert(0x7F);
        out.extend(known.shortest_witness_avoiding(control));
        for conjunct in restricted {
            conjunct.any(&mut |e| {
                if let SchemaExpr::String {
                    min_len, max_len, ..
                } = e
                {
                    out.extend(
                        [*min_len, max_len.and_then(|m| m.checked_add(1)), *max_len]
                            .into_iter()
                            .flatten()
                            .filter(|n| *n <= MAX_CANDIDATE_STRING)
                            .map(|n| "a".repeat(n)),
                    );
                }
                false
            });
        }
        out.into_iter().map(JsonValue::String)
    }

    /// Depth-first over one choice per disjunction, then build from atoms.
    fn alternatives(
        &mut self,
        kind: TypeMask,
        mut pending: Vec<SchemaExpr>,
        mut atoms: Vec<SchemaExpr>,
        accept: &dyn Fn(&JsonValue) -> bool,
    ) -> Option<JsonValue> {
        self.spend()?;
        while let Some(next) = pending.pop() {
            let choices = match next {
                SchemaExpr::Bottom => return None,
                SchemaExpr::AnyOf(items) => items,
                SchemaExpr::OneOf(items) => exclusive_branches(&items),
                SchemaExpr::Enum(values) => values.into_iter().map(SchemaExpr::Const).collect(),
                SchemaExpr::Const(value) => return Some(value).filter(accept),
                SchemaExpr::Not(inner) => {
                    let Some(choices) = failures(&inner, &atoms, &pending) else {
                        atoms.push(SchemaExpr::Not(inner));
                        continue;
                    };
                    choices
                }
                atom => {
                    atoms.push(atom);
                    continue;
                }
            };
            for choice in choices {
                let mut branch = pending.clone();
                assume(choice, &mut branch);
                if let Some(found) = self.alternatives(kind, branch, atoms.clone(), accept) {
                    return Some(found);
                }
            }
            return None;
        }
        let built = if kind == TypeMask::OBJECT {
            self.object(&atoms)
        } else {
            self.array(&atoms)
        };
        built.filter(accept)
    }

    fn object(&mut self, atoms: &[SchemaExpr]) -> Option<JsonValue> {
        let facts = ObjectFacts::of(atoms);
        let mut object = JsonMap::new();
        for key in &facts.required {
            object.insert((*key).to_string(), self.solve(&facts.value_of(Some(key)))?);
        }
        for key in facts.declared() {
            if object.len() >= facts.min {
                break;
            }
            if !object.contains_key(key)
                && let Some(value) = self.solve(&facts.value_of(Some(key)))
            {
                object.insert(key.to_string(), value);
            }
        }
        if object.len() < facts.min {
            if facts.min > MAX_CANDIDATE_ITEMS {
                return None;
            }
            let filler = self.solve(&facts.value_of(None))?;
            let declared = facts.declared();
            for name in (0..).map(|i| format!("extra{i}")) {
                if object.len() >= facts.min {
                    break;
                }
                if !declared.contains(name.as_str()) {
                    object.insert(name, filler.clone());
                }
            }
        }
        Some(JsonValue::Object(object))
    }

    fn array(&mut self, atoms: &[SchemaExpr]) -> Option<JsonValue> {
        let facts = ArrayFacts::of(atoms);
        let mut array = Vec::new();
        for atom in atoms {
            // `Not(Array { items })` survives as a demand for one failing item.
            if let SchemaExpr::Not(inner) = atom
                && let SchemaExpr::Array {
                    items: Some(items), ..
                } = &**inner
            {
                let mut wanted = facts.items.clone();
                wanted.push(not((**items).clone()));
                array.push(self.solve(&wanted)?);
            }
        }
        if facts.max.is_some_and(|max| array.len() > max) {
            // One item may be able to fail several schemas at once.
            let mut wanted = facts.items.clone();
            for atom in atoms {
                if let SchemaExpr::Not(inner) = atom
                    && let SchemaExpr::Array {
                        items: Some(items), ..
                    } = &**inner
                {
                    wanted.push(not((**items).clone()));
                }
            }
            array = vec![self.solve(&wanted)?];
        }
        if array.len() < facts.min {
            if facts.min > MAX_CANDIDATE_ITEMS {
                return None;
            }
            let filler = self.solve(&facts.items)?;
            array.resize(facts.min, filler);
        }
        Some(JsonValue::Array(array))
    }
}

fn object_with(
    required: Option<&str>,
    property: Option<(&str, SchemaExpr)>,
    min_props: Option<usize>,
    max_props: Option<usize>,
) -> SchemaExpr {
    SchemaExpr::Object {
        required: required.map(str::to_string).into_iter().collect(),
        properties: property
            .map(|(key, schema)| (key.to_string(), schema))
            .into_iter()
            .collect(),
        additional: AdditionalExpr::AllowAll,
        min_props,
        max_props,
    }
}

/// The ways an object or array can fail `negated`, each as a constraint to
/// satisfy. `None` when there is nothing constructive to say.
fn failures(
    negated: &SchemaExpr,
    atoms: &[SchemaExpr],
    pending: &[SchemaExpr],
) -> Option<Vec<SchemaExpr>> {
    let absent = |key: &str| object_with(None, Some((key, SchemaExpr::Bottom)), None, None);
    let present =
        |key: &str, schema: SchemaExpr| object_with(Some(key), Some((key, schema)), None, None);
    let mut out = Vec::new();
    match negated {
        SchemaExpr::Object {
            required,
            properties,
            additional,
            min_props,
            max_props,
        } => {
            out.extend(required.iter().map(|key| absent(key)));
            out.extend(
                properties
                    .iter()
                    .filter(|(_, schema)| !matches!(schema, SchemaExpr::Top))
                    .map(|(key, schema)| present(key, not(schema.clone()))),
            );
            let elsewhere = match additional {
                AdditionalExpr::AllowAll => None,
                AdditionalExpr::Forbid => Some(SchemaExpr::Top),
                AdditionalExpr::Schema(schema) => Some(not((**schema).clone())),
            };
            if let Some(elsewhere) = elsewhere {
                let mut keys: BTreeSet<String> = BTreeSet::from([fresh_key(properties.keys())]);
                for context in atoms.iter().chain(pending) {
                    context.any(&mut |e| {
                        if let SchemaExpr::Object { properties, .. } = e {
                            keys.extend(properties.keys().cloned());
                        }
                        false
                    });
                }
                out.extend(
                    keys.iter()
                        .filter(|key| !properties.contains_key(*key))
                        .map(|key| present(key, elsewhere.clone())),
                );
            }
            out.extend(
                min_props
                    .and_then(|min| min.checked_sub(1))
                    .map(|max| object_with(None, None, None, Some(max))),
            );
            out.extend(
                max_props
                    .and_then(|max| max.checked_add(1))
                    .map(|min| object_with(None, None, Some(min), None)),
            );
        }
        SchemaExpr::Const(JsonValue::Object(value)) => {
            out.push(present(&fresh_key(value.keys()), SchemaExpr::Top));
            for (key, inner) in value {
                out.push(present(key, not(SchemaExpr::Const(inner.clone()))));
                out.push(absent(key));
            }
        }
        SchemaExpr::Enum(values) => {
            return Some(vec![SchemaExpr::AllOf(
                values
                    .iter()
                    .map(|v| not(SchemaExpr::Const(v.clone())))
                    .collect(),
            )]);
        }
        SchemaExpr::Array {
            items,
            min_items,
            max_items,
        } => {
            let sized = |min_items, max_items| SchemaExpr::Array {
                items: None,
                min_items,
                max_items,
            };
            out.extend(
                min_items
                    .and_then(|min| min.checked_sub(1))
                    .map(|max| sized(None, Some(max))),
            );
            out.extend(
                max_items
                    .and_then(|max| max.checked_add(1))
                    .map(|min| sized(Some(min), None)),
            );
            if let Some(items) = items {
                if min_items.is_none() && max_items.is_none() {
                    return None;
                }
                out.push(not(SchemaExpr::Array {
                    items: Some(items.clone()),
                    min_items: None,
                    max_items: None,
                }));
            }
        }
        SchemaExpr::Const(JsonValue::Array(value)) => {
            let sized = |min_items, max_items| SchemaExpr::Array {
                items: None,
                min_items,
                max_items,
            };
            out.push(sized(value.len().checked_add(1), None));
            out.extend(value.len().checked_sub(1).map(|max| sized(None, Some(max))));
            out.extend(value.first().map(|first| {
                not(SchemaExpr::Array {
                    items: Some(Box::new(SchemaExpr::Const(first.clone()))),
                    min_items: None,
                    max_items: None,
                })
            }));
        }
        SchemaExpr::OneOf(items) => {
            out.push(SchemaExpr::AllOf(items.iter().cloned().map(not).collect()));
            for (i, a) in items.iter().enumerate() {
                for b in items.iter().skip(i + 1) {
                    out.push(SchemaExpr::AllOf(vec![a.clone(), b.clone()]));
                }
            }
        }
        _ => return None,
    }
    Some(out)
}

fn fresh_key<'a>(taken: impl Iterator<Item = &'a String>) -> String {
    // Longer than every taken key, so equal to none of them.
    let longest = taken.map(String::len).max().unwrap_or(0);
    format!("{:x<width$}", "extra", width = longest + 1)
}

/// Numbers at and around every threshold the constraints mention.
fn numbers(restricted: &[SchemaExpr]) -> Vec<JsonValue> {
    let mut thresholds: BTreeSet<Decimal> = BTreeSet::new();
    let mut steps: Vec<Decimal> = Vec::new();
    for conjunct in restricted {
        conjunct.any(&mut |e| {
            match e {
                SchemaExpr::Number {
                    min,
                    max,
                    multiple_of,
                } => {
                    thresholds.extend(min.iter().chain(max).map(|b| b.value));
                    steps.extend(multiple_of);
                }
                SchemaExpr::Const(JsonValue::Number(n)) => {
                    thresholds.extend(Decimal::from_number(n));
                }
                SchemaExpr::Enum(values) => {
                    thresholds.extend(values.iter().filter_map(|v| match v {
                        JsonValue::Number(n) => Decimal::from_number(n),
                        _ => None,
                    }));
                }
                SchemaExpr::Format(name) => {
                    thresholds.extend(
                        strings::format_integer_range(name)
                            .into_iter()
                            .flat_map(<[Decimal; 2]>::from),
                    );
                }
                _ => {}
            }
            false
        });
    }
    let lattice = steps
        .iter()
        .copied()
        .try_fold(None::<Decimal>, |acc, step| match acc {
            Some(known) => known.lcm(step).map(Some),
            None => Some(Some(step)),
        })
        .flatten();

    let one = Decimal::int(1);
    let mut out: Vec<Decimal> = vec![Decimal::ZERO, one, Decimal::int(-1)];
    out.extend(thresholds.iter().copied());
    let sorted: Vec<Decimal> = thresholds.iter().copied().collect();
    for pair in sorted.windows(2) {
        if let [a, b] = pair
            && let Some(mid) = a.midpoint(*b)
        {
            out.push(mid);
            out.extend(a.midpoint(mid));
            out.extend(mid.midpoint(*b));
        }
    }
    let mut anchors = vec![Decimal::ZERO];
    anchors.extend(sorted);
    for step in steps.iter().copied().chain(lattice) {
        for anchor in &anchors {
            let nearby = anchor
                .ceil_to(step)
                .into_iter()
                .chain(anchor.floor_to(step));
            for base in nearby {
                let next = base.checked_add(step);
                out.push(base);
                out.extend(next);
                out.extend(next.and_then(|n| n.checked_add(step)));
                out.extend(base.checked_add(step.negated()));
                out.extend(next.and_then(|n| base.midpoint(n)));
            }
        }
    }
    let offsets = [
        one,
        Decimal::int(2),
        Decimal::int(3),
        Decimal::new(5, -1),
        Decimal::new(1, -1),
        Decimal::new(1, -3),
        Decimal::new(1, -9),
    ];
    for anchor in &anchors {
        for offset in offsets {
            out.extend(anchor.checked_add(offset));
            out.extend(anchor.checked_add(offset.negated()));
        }
    }
    out.into_iter().filter_map(Decimal::to_json).collect()
}
