//! Inclusion between schemas: a derivation proves it, a validated value refutes
//! it, anything else stays undecided.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value as JsonValue;

use super::decimal::Decimal;
use super::expr::{
    AdditionalExpr, Bound, MAX_SCHEMA_DEPTH, SchemaExpr, TypeMask, all_of, evaluate, not,
    opaque_reason,
};
use super::{search, strings};
use crate::verdict::UncheckedReason;

/// Rule applications attempted before a derivation is given up.
const MAX_STEPS: usize = 20_000;

/// Integers enumerated to decide a bounded range by evaluation.
const MAX_ENUMERATED: usize = 1024;

/// Outcome of comparing two schemas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtypeVerdict {
    /// Every value of the first schema satisfies the second, by these rules.
    Proved {
        rules: Vec<String>,
    },
    /// A value the first schema accepts and the second rejects.
    Violated {
        witness: JsonValue,
    },
    Unchecked(UncheckedReason),
}

/// Decide whether every value accepted by `sub` is accepted by `sup`.
#[must_use]
pub fn decide_subtype(sub: &SchemaExpr, sup: &SchemaExpr, max_states: usize) -> SubtypeVerdict {
    if sub.same_meaning(sup) {
        return SubtypeVerdict::Proved {
            rules: vec!["reflexivity".to_string()],
        };
    }
    if sub.exceeds_depth(MAX_SCHEMA_DEPTH) || sup.exceeds_depth(MAX_SCHEMA_DEPTH) {
        return SubtypeVerdict::Unchecked(opaque_reason("nesting"));
    }
    let mut prover = Prover::new(max_states);
    if prover.entails(std::slice::from_ref(sub), sup) {
        return SubtypeVerdict::Proved {
            rules: prover.rules.into_iter().map(str::to_string).collect(),
        };
    }
    let difference = [sub.clone(), not(sup.clone())];
    if let Some(witness) = search::find(&difference, max_states)
        && evaluate(sub, &witness) == Some(true)
        && evaluate(sup, &witness) == Some(false)
    {
        return SubtypeVerdict::Violated { witness };
    }
    let reason = sup
        .first_opaque()
        .or_else(|| sub.first_opaque())
        .map(opaque_reason)
        .or_else(|| {
            sup.any(
                &mut |e| matches!(e, SchemaExpr::Format(name) if strings::is_custom_format(name)),
            )
            .then_some(UncheckedReason::UnsupportedSchemaKeyword("format"))
        })
        .unwrap_or_else(|| UncheckedReason::BudgetExhausted {
            detail: "neither a derivation nor a counterexample was found".to_string(),
        });
    SubtypeVerdict::Unchecked(reason)
}

/// [`decide_subtype`] as a result: `Ok(None)` is a proof, `Ok(Some(_))` a
/// validated counterexample, `Err` undecided.
pub fn check_subtype(
    sub: &SchemaExpr,
    sup: &SchemaExpr,
    max_states: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    match decide_subtype(sub, sup, max_states) {
        SubtypeVerdict::Proved { .. } => Ok(None),
        SubtypeVerdict::Violated { witness } => Ok(Some(witness)),
        SubtypeVerdict::Unchecked(reason) => Err(reason),
    }
}

/// [`check_subtype`] on raw JSON Schemas. Unlike lowering each side with
/// [`SchemaExpr::from_json_schema`] first, this still proves a schema that uses
/// recursive or unmodelled keywords to be included in itself.
pub fn check_json_schema_subtype(
    sub: &JsonValue,
    sup: &JsonValue,
    max_states: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    check_subtype(
        &SchemaExpr::lower_json_schema(sub),
        &SchemaExpr::lower_json_schema(sup),
        max_states,
    )
}

/// Generate a JSON value satisfying `expr`, or `Ok(None)` when a derivation
/// shows there is none.
///
/// A `format` nobody defines asserts nothing (JSON Schema 2020-12 section
/// 7.2.3) and does not constrain the value; every other construct that is not
/// modelled makes the result an error rather than a guess.
pub fn generate_witness(
    expr: &SchemaExpr,
    max_states: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    if expr.exceeds_depth(MAX_SCHEMA_DEPTH) {
        return Err(opaque_reason("nesting"));
    }
    let expr = without_custom_formats(expr);
    if let Some(witness) = search::find(std::slice::from_ref(&expr), max_states)
        && evaluate(&expr, &witness) == Some(true)
    {
        return Ok(Some(witness));
    }
    if Prover::new(max_states).entails(std::slice::from_ref(&expr), &SchemaExpr::Bottom) {
        return Ok(None);
    }
    Err(expr.first_opaque().map_or_else(
        || UncheckedReason::BudgetExhausted {
            detail: "no satisfying value was found and none was ruled out".to_string(),
        },
        opaque_reason,
    ))
}

fn without_custom_formats(expr: &SchemaExpr) -> SchemaExpr {
    let map = |items: &[SchemaExpr]| items.iter().map(without_custom_formats).collect();
    match expr {
        SchemaExpr::Format(name) if strings::is_custom_format(name) => SchemaExpr::Top,
        SchemaExpr::AllOf(items) => all_of(map(items)),
        SchemaExpr::AnyOf(items) => SchemaExpr::AnyOf(map(items)),
        SchemaExpr::OneOf(items) => SchemaExpr::OneOf(map(items)),
        SchemaExpr::Not(inner) => not(without_custom_formats(inner)),
        SchemaExpr::Array {
            items,
            min_items,
            max_items,
        } => SchemaExpr::Array {
            items: items.as_ref().map(|i| Box::new(without_custom_formats(i))),
            min_items: *min_items,
            max_items: *max_items,
        },
        SchemaExpr::Object {
            required,
            properties,
            additional,
            min_props,
            max_props,
        } => SchemaExpr::Object {
            required: required.clone(),
            properties: properties
                .iter()
                .map(|(k, v)| (k.clone(), without_custom_formats(v)))
                .collect(),
            additional: match additional {
                AdditionalExpr::Schema(s) => {
                    AdditionalExpr::Schema(Box::new(without_custom_formats(s)))
                }
                other => other.clone(),
            },
            min_props: *min_props,
            max_props: *max_props,
        },
        other => other.clone(),
    }
}

/// `expr` as it reads on values of the single kind `kind`: an equivalent
/// expression in which every constraint on another kind is decided.
pub(super) fn restrict(expr: &SchemaExpr, kind: TypeMask) -> SchemaExpr {
    let atom = |applies: TypeMask| {
        if applies.contains(kind) {
            expr.clone()
        } else {
            SchemaExpr::Top
        }
    };
    let possible = |value: &JsonValue| TypeMask::of(value).contains(kind);
    match expr {
        SchemaExpr::Top | SchemaExpr::Bottom => expr.clone(),
        SchemaExpr::Const(value) => {
            if possible(value) {
                expr.clone()
            } else {
                SchemaExpr::Bottom
            }
        }
        SchemaExpr::Enum(values) => {
            let kept: Vec<JsonValue> = values.iter().filter(|v| possible(v)).cloned().collect();
            if kept.is_empty() {
                SchemaExpr::Bottom
            } else {
                SchemaExpr::Enum(kept)
            }
        }
        SchemaExpr::Types(mask) => {
            if mask.contains(kind) {
                SchemaExpr::Top
            } else {
                SchemaExpr::Bottom
            }
        }
        SchemaExpr::Number { .. } => atom(TypeMask::NUMBER),
        SchemaExpr::String { .. } => atom(TypeMask::STRING),
        SchemaExpr::Format(_) => atom(TypeMask::STRING.union(TypeMask::NUMBER)),
        SchemaExpr::Object { .. } => atom(TypeMask::OBJECT),
        SchemaExpr::Array { .. } => atom(TypeMask::ARRAY),
        SchemaExpr::Opaque { applies, .. } => atom(*applies),
        SchemaExpr::AllOf(items) => all_of(items.iter().map(|i| restrict(i, kind)).collect()),
        SchemaExpr::AnyOf(items) => {
            let mut kept: Vec<SchemaExpr> = items
                .iter()
                .map(|i| restrict(i, kind))
                .filter(|i| !matches!(i, SchemaExpr::Bottom))
                .collect();
            if kept.is_empty() {
                SchemaExpr::Bottom
            } else if kept.iter().any(|i| matches!(i, SchemaExpr::Top)) {
                SchemaExpr::Top
            } else if kept.len() == 1 {
                kept.pop().unwrap_or(SchemaExpr::Bottom)
            } else {
                SchemaExpr::AnyOf(kept)
            }
        }
        SchemaExpr::OneOf(items) => {
            let mut kept: Vec<SchemaExpr> = items
                .iter()
                .map(|i| restrict(i, kind))
                .filter(|i| !matches!(i, SchemaExpr::Bottom))
                .collect();
            let always = kept.iter().filter(|i| matches!(i, SchemaExpr::Top)).count();
            match (kept.len(), always) {
                (0, _) | (_, 2..) => SchemaExpr::Bottom,
                (1, _) => kept.pop().unwrap_or(SchemaExpr::Bottom),
                (_, 1) => all_of(
                    kept.into_iter()
                        .filter(|i| !matches!(i, SchemaExpr::Top))
                        .map(not)
                        .collect(),
                ),
                _ => SchemaExpr::OneOf(kept),
            }
        }
        SchemaExpr::Not(inner) => not(restrict(inner, kind)),
    }
}

/// `oneOf` spelled as "this branch and none of the others".
pub(super) fn exclusive_branches(items: &[SchemaExpr]) -> Vec<SchemaExpr> {
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let mut conj = vec![item.clone()];
            conj.extend(
                items
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i)
                    .map(|(_, other)| not(other.clone())),
            );
            all_of(conj)
        })
        .collect()
}

/// Flatten a conjunction, pushing negation through `anyOf`.
pub(super) fn assume(expr: SchemaExpr, out: &mut Vec<SchemaExpr>) {
    match expr {
        SchemaExpr::Top => {}
        SchemaExpr::AllOf(items) => items.into_iter().for_each(|i| assume(i, out)),
        SchemaExpr::AnyOf(mut items) if items.len() == 1 => {
            assume(items.pop().unwrap_or(SchemaExpr::Bottom), out);
        }
        SchemaExpr::Not(inner) => match *inner {
            SchemaExpr::AnyOf(items) => items.into_iter().for_each(|i| assume(not(i), out)),
            SchemaExpr::AllOf(items) => {
                assume(SchemaExpr::AnyOf(items.into_iter().map(not).collect()), out);
            }
            SchemaExpr::Top => out.push(SchemaExpr::Bottom),
            SchemaExpr::Bottom => {}
            SchemaExpr::Not(inner) => assume(*inner, out),
            other => out.push(SchemaExpr::Not(Box::new(other))),
        },
        other => out.push(other),
    }
}

struct Prover {
    max_states: usize,
    steps: usize,
    rules: BTreeSet<&'static str>,
}

/// The conjunction of every object constraint among the hypotheses.
pub(super) struct ObjectFacts<'a> {
    atoms: Vec<(&'a BTreeMap<String, SchemaExpr>, &'a AdditionalExpr)>,
    pub required: BTreeSet<&'a str>,
    pub min: usize,
    pub max: Option<usize>,
}

impl<'a> ObjectFacts<'a> {
    pub(super) fn of(hypotheses: &'a [SchemaExpr]) -> Self {
        let mut facts = Self {
            atoms: Vec::new(),
            required: BTreeSet::new(),
            min: 0,
            max: None,
        };
        for hypothesis in hypotheses {
            if let SchemaExpr::Object {
                required,
                properties,
                additional,
                min_props,
                max_props,
            } = hypothesis
            {
                facts.atoms.push((properties, additional));
                facts.required.extend(required.iter().map(String::as_str));
                facts.min = facts.min.max(min_props.unwrap_or(0));
                facts.max = [facts.max, *max_props].into_iter().flatten().min();
            }
        }
        facts.min = facts.min.max(facts.required.len());
        facts
    }

    /// Everything known about the value under `key`; `None` is any key that no
    /// constraint names.
    pub(super) fn value_of(&self, key: Option<&str>) -> Vec<SchemaExpr> {
        self.atoms
            .iter()
            .filter_map(|(properties, additional)| {
                if let Some(schema) = key.and_then(|k| properties.get(k)) {
                    return Some(schema.clone());
                }
                match additional {
                    AdditionalExpr::AllowAll => None,
                    AdditionalExpr::Forbid => Some(SchemaExpr::Bottom),
                    AdditionalExpr::Schema(schema) => Some((**schema).clone()),
                }
            })
            .collect()
    }

    pub(super) fn declared(&self) -> BTreeSet<&'a str> {
        self.atoms
            .iter()
            .flat_map(|(properties, _)| properties.keys().map(String::as_str))
            .collect()
    }
}

pub(super) struct ArrayFacts {
    pub items: Vec<SchemaExpr>,
    pub min: usize,
    pub max: Option<usize>,
}

impl ArrayFacts {
    pub(super) fn of(hypotheses: &[SchemaExpr]) -> Self {
        let mut facts = Self {
            items: Vec::new(),
            min: 0,
            max: None,
        };
        for hypothesis in hypotheses {
            if let SchemaExpr::Array {
                items,
                min_items,
                max_items,
            } = hypothesis
            {
                facts.items.extend(items.as_deref().cloned());
                facts.min = facts.min.max(min_items.unwrap_or(0));
                facts.max = [facts.max, *max_items].into_iter().flatten().min();
            }
        }
        facts
    }
}

pub(super) struct NumberFacts {
    pub min: Option<Bound>,
    pub max: Option<Bound>,
    steps: Vec<Decimal>,
    /// Every value is a multiple of this.
    lattice: Option<Decimal>,
}

impl NumberFacts {
    pub(super) fn of(hypotheses: &[SchemaExpr], integral: bool) -> Self {
        let one = Decimal::int(1);
        let mut facts = Self {
            min: None,
            max: None,
            steps: if integral { vec![one] } else { Vec::new() },
            lattice: integral.then_some(one),
        };
        for hypothesis in hypotheses {
            let SchemaExpr::Number {
                min,
                max,
                multiple_of,
            } = hypothesis
            else {
                continue;
            };
            facts.min = facts
                .min
                .into_iter()
                .chain(*min)
                .max_by(|a, b| a.value.cmp(&b.value).then(a.exclusive.cmp(&b.exclusive)));
            facts.max = facts
                .max
                .into_iter()
                .chain(*max)
                .min_by(|a, b| a.value.cmp(&b.value).then(b.exclusive.cmp(&a.exclusive)));
            if let Some(step) = multiple_of {
                facts.steps.push(*step);
                facts.lattice = match facts.lattice {
                    // Dropping a step keeps the lattice a superset.
                    Some(known) => known.lcm(*step).or(Some(known)),
                    None => Some(*step),
                };
            }
        }
        facts.tighten();
        facts
    }

    /// Move the bounds onto the lattice every value lies on.
    fn tighten(&mut self) {
        let Some(step) = self.lattice else { return };
        if let Some(bound) = self.min
            && let Some(mut first) = bound.value.ceil_to(step)
        {
            if bound.exclusive && first == bound.value {
                let Some(next) = first.checked_add(step) else {
                    return;
                };
                first = next;
            }
            self.min = Some(Bound {
                value: first,
                exclusive: false,
            });
        }
        if let Some(bound) = self.max
            && let Some(mut last) = bound.value.floor_to(step)
        {
            if bound.exclusive && last == bound.value {
                let Some(previous) = last.checked_add(step.negated()) else {
                    return;
                };
                last = previous;
            }
            self.max = Some(Bound {
                value: last,
                exclusive: false,
            });
        }
    }

    fn is_empty(&self) -> bool {
        match (self.min, self.max) {
            (Some(lo), Some(hi)) => {
                lo.value > hi.value || (lo.value == hi.value && (lo.exclusive || hi.exclusive))
            }
            _ => false,
        }
    }

    /// Every remaining value, when there are few enough to list.
    pub(super) fn values(&self) -> Option<Vec<Decimal>> {
        let (lo, hi) = (self.min?, self.max?);
        if self.is_empty() {
            return Some(Vec::new());
        }
        if lo.value == hi.value {
            return Some(vec![lo.value]);
        }
        let step = self.lattice?;
        if lo.exclusive || hi.exclusive || lo.value.ceil_to(step) != Some(lo.value) {
            return None;
        }
        let mut out = Vec::new();
        let mut next = lo.value;
        while next <= hi.value {
            if out.len() >= MAX_ENUMERATED {
                return None;
            }
            out.push(next);
            next = next.checked_add(step)?;
        }
        Some(out)
    }
}

impl Prover {
    fn new(max_states: usize) -> Self {
        Self {
            max_states,
            steps: 0,
            rules: BTreeSet::new(),
        }
    }

    fn by(&mut self, rule: &'static str) -> bool {
        self.rules.insert(rule);
        true
    }

    /// Whether every value satisfying all `hypotheses` satisfies `goal`.
    fn entails(&mut self, hypotheses: &[SchemaExpr], goal: &SchemaExpr) -> bool {
        if matches!(goal, SchemaExpr::Top) {
            return self.by("anything satisfies the true schema");
        }
        if hypotheses.iter().any(|h| h.same_meaning(goal)) {
            return self.by("reflexivity");
        }
        TypeMask::EACH
            .into_iter()
            .all(|kind| self.entails_for(kind, hypotheses, goal))
            && self.by("case split over JSON value kinds")
    }

    fn entails_for(
        &mut self,
        kind: TypeMask,
        hypotheses: &[SchemaExpr],
        goal: &SchemaExpr,
    ) -> bool {
        let restricted: Vec<SchemaExpr> = hypotheses.iter().map(|h| restrict(h, kind)).collect();
        if restricted.iter().any(|h| matches!(h, SchemaExpr::Bottom)) {
            return self.by("no value of this kind is accepted");
        }
        let goal = restrict(goal, kind);
        if matches!(goal, SchemaExpr::Top) {
            return self.by("every value of this kind is accepted");
        }
        let before = self.rules.clone();
        let holds = self.decide_kind(kind, restricted, &goal);
        if !holds {
            self.rules = before;
        }
        holds
    }

    fn decide_kind(
        &mut self,
        kind: TypeMask,
        restricted: Vec<SchemaExpr>,
        goal: &SchemaExpr,
    ) -> bool {
        let finite = match kind {
            TypeMask::NULL => Some(vec![JsonValue::Null]),
            TypeMask::BOOL => Some(vec![JsonValue::Bool(true), JsonValue::Bool(false)]),
            _ => None,
        };
        if let Some(values) = finite {
            return self.by_evaluation(&values, &restricted, goal);
        }
        if self.derive(kind, restricted.clone(), goal) {
            return true;
        }
        kind == TypeMask::STRING && self.by_automata(restricted, goal)
    }

    fn by_evaluation(
        &mut self,
        values: &[JsonValue],
        hypotheses: &[SchemaExpr],
        goal: &SchemaExpr,
    ) -> bool {
        values.iter().all(|value| {
            hypotheses.iter().any(|h| evaluate(h, value) == Some(false))
                || evaluate(goal, value) == Some(true)
        }) && self.by("evaluation of every member of a finite set")
    }

    fn by_automata(&mut self, hypotheses: Vec<SchemaExpr>, goal: &SchemaExpr) -> bool {
        let sub = strings::bounds(&SchemaExpr::AllOf(hypotheses)).outer_sfa(self.max_states);
        let sup = strings::bounds(goal).inner_sfa(self.max_states);
        sub.difference(&sup, self.max_states)
            .is_ok_and(|gap| gap.emptiness_certificate().is_some())
            && self.by("inclusion of string automata")
    }

    fn derive(&mut self, kind: TypeMask, hypotheses: Vec<SchemaExpr>, goal: &SchemaExpr) -> bool {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return false;
        }
        let before = self.rules.clone();
        let holds = self.derive_any(kind, hypotheses, goal);
        if !holds {
            self.rules = before;
        }
        holds
    }

    fn derive_any(
        &mut self,
        kind: TypeMask,
        hypotheses: Vec<SchemaExpr>,
        goal: &SchemaExpr,
    ) -> bool {
        let mut known = Vec::new();
        for hypothesis in hypotheses {
            assume(hypothesis, &mut known);
        }
        if known.iter().any(|h| matches!(h, SchemaExpr::Bottom)) {
            return self.by("contradictory hypotheses");
        }
        if known.iter().any(|h| h.same_meaning(goal)) {
            return self.by("reflexivity");
        }
        for hypothesis in &known {
            let values = match hypothesis {
                SchemaExpr::Const(value) => std::slice::from_ref(value),
                SchemaExpr::Enum(values) => values.as_slice(),
                _ => continue,
            };
            if self.by_evaluation(values, &known, goal) {
                return true;
            }
        }
        self.derive_goal(kind, &known, goal)
            || self.derive_contradiction(kind, &known)
            || self.split_hypotheses(kind, &known, goal)
    }

    fn derive_goal(&mut self, kind: TypeMask, known: &[SchemaExpr], goal: &SchemaExpr) -> bool {
        match goal {
            SchemaExpr::Top => self.by("anything satisfies the true schema"),
            SchemaExpr::AllOf(goals) => {
                goals.iter().all(|g| self.derive(kind, known.to_vec(), g))
                    && self.by("allOf holds when every member does")
            }
            SchemaExpr::AnyOf(goals) => {
                goals.iter().any(|g| self.derive(kind, known.to_vec(), g))
                    && self.by("anyOf holds when one member does")
            }
            SchemaExpr::OneOf(goals) => {
                exclusive_branches(goals)
                    .iter()
                    .any(|g| self.derive(kind, known.to_vec(), g))
                    && self.by("oneOf holds when one member does and the others cannot")
            }
            SchemaExpr::Not(negated) => {
                let mut extended = known.to_vec();
                extended.push((**negated).clone());
                self.derive(kind, extended, &SchemaExpr::Bottom)
                    && self.by("not holds when the negated schema is contradictory")
            }
            SchemaExpr::Number { .. }
            | SchemaExpr::Format(_)
            | SchemaExpr::Const(_)
            | SchemaExpr::Enum(_)
                if kind.intersect(TypeMask::NUMBER) == kind =>
            {
                self.derive_number(kind, known, goal)
            }
            SchemaExpr::String {
                min_len,
                max_len,
                pattern,
            } => self.derive_string(known, *min_len, *max_len, pattern.as_deref()),
            SchemaExpr::Object {
                required,
                properties,
                additional,
                min_props,
                max_props,
            } => {
                let facts = ObjectFacts::of(known);
                required.iter().all(|k| facts.required.contains(k.as_str()))
                    && min_props.is_none_or(|min| facts.min >= min)
                    && max_props.is_none_or(|max| self.at_most(&facts, max))
                    && self.derive_values(&facts, properties, additional)
                    && self.by("object width and depth")
            }
            SchemaExpr::Array {
                items,
                min_items,
                max_items,
            } => {
                let facts = ArrayFacts::of(known);
                min_items.is_none_or(|min| facts.min >= min)
                    && max_items.is_none_or(|max| facts.max.is_some_and(|m| m <= max))
                    && items.as_deref().is_none_or(|items| {
                        facts.max == Some(0) || self.entails(&facts.items, items)
                    })
                    && self.by("array length and items")
            }
            _ => false,
        }
    }

    fn derive_number(&mut self, kind: TypeMask, known: &[SchemaExpr], goal: &SchemaExpr) -> bool {
        let facts = NumberFacts::of(known, kind == TypeMask::INTEGER);
        if let Some(values) = facts.values() {
            let values: Option<Vec<JsonValue>> = values.into_iter().map(Decimal::to_json).collect();
            if values.is_some_and(|values| self.by_evaluation(&values, known, goal)) {
                return true;
            }
        }
        match goal {
            SchemaExpr::Number {
                min,
                max,
                multiple_of,
            } => {
                let above = min.is_none_or(|goal| {
                    facts.min.is_some_and(|b| {
                        b.value > goal.value
                            || (b.value == goal.value && (b.exclusive || !goal.exclusive))
                    })
                });
                let below = max.is_none_or(|goal| {
                    facts.max.is_some_and(|b| {
                        b.value < goal.value
                            || (b.value == goal.value && (b.exclusive || !goal.exclusive))
                    })
                });
                let divisible = multiple_of.is_none_or(|goal| {
                    facts
                        .steps
                        .iter()
                        .chain(&facts.lattice)
                        .any(|step| step.is_multiple_of(goal) == Some(true))
                });
                above && below && divisible && self.by("numeric interval and divisibility")
            }
            SchemaExpr::Format(name) => {
                kind == TypeMask::INTEGER
                    && strings::format_integer_range(name).is_some_and(|(lo, hi)| {
                        facts.min.is_some_and(|b| b.value >= lo)
                            && facts.max.is_some_and(|b| b.value <= hi)
                    })
                    && self.by("numeric interval and divisibility")
                    || (strings::format_integer_range(name).is_none()
                        && !strings::is_custom_format(name))
                        && self.by("format does not apply to this kind")
            }
            _ => false,
        }
    }

    fn derive_string(
        &mut self,
        known: &[SchemaExpr],
        min: Option<usize>,
        max: Option<usize>,
        pattern: Option<&str>,
    ) -> bool {
        let (mut shortest, mut longest, mut patterns) = (0usize, None::<usize>, Vec::new());
        for hypothesis in known {
            if let SchemaExpr::String {
                min_len,
                max_len,
                pattern,
            } = hypothesis
            {
                shortest = shortest.max(min_len.unwrap_or(0));
                longest = [longest, *max_len].into_iter().flatten().min();
                patterns.extend(pattern.as_deref());
            }
        }
        min.is_none_or(|min| shortest >= min)
            && max.is_none_or(|max| longest.is_some_and(|l| l <= max))
            && pattern.is_none_or(|p| patterns.contains(&p))
            && self.by("string length and identical pattern")
    }

    fn at_most(&mut self, facts: &ObjectFacts<'_>, max: usize) -> bool {
        if facts.max.is_some_and(|m| m <= max) {
            return true;
        }
        self.entails(&facts.value_of(None), &SchemaExpr::Bottom) && self.usable_keys(facts) <= max
    }

    fn usable_keys(&mut self, facts: &ObjectFacts<'_>) -> usize {
        facts
            .declared()
            .into_iter()
            .filter(|key| !self.entails(&facts.value_of(Some(key)), &SchemaExpr::Bottom))
            .count()
    }

    /// Every key an object can have carries a value the goal accepts there.
    fn derive_values(
        &mut self,
        facts: &ObjectFacts<'_>,
        properties: &BTreeMap<String, SchemaExpr>,
        additional: &AdditionalExpr,
    ) -> bool {
        if !properties
            .iter()
            .all(|(key, goal)| self.entails(&facts.value_of(Some(key)), goal))
        {
            return false;
        }
        let elsewhere = match additional {
            AdditionalExpr::AllowAll => return true,
            AdditionalExpr::Forbid => SchemaExpr::Bottom,
            AdditionalExpr::Schema(schema) => (**schema).clone(),
        };
        facts
            .declared()
            .into_iter()
            .filter(|key| !properties.contains_key(*key))
            .all(|key| self.entails(&facts.value_of(Some(key)), &elsewhere))
            && self.entails(&facts.value_of(None), &elsewhere)
    }

    /// Whether the hypotheses admit no value of `kind` at all.
    fn derive_contradiction(&mut self, kind: TypeMask, known: &[SchemaExpr]) -> bool {
        let empty = match kind {
            TypeMask::INTEGER | TypeMask::FRACTION => {
                let facts = NumberFacts::of(known, kind == TypeMask::INTEGER);
                facts.is_empty()
                    || (kind == TypeMask::FRACTION
                        && facts.lattice.is_some_and(Decimal::is_integer))
                    || facts.values().is_some_and(|values| {
                        values.into_iter().all(|v| {
                            v.to_json().is_some_and(|v| {
                                known.iter().any(|h| evaluate(h, &v) == Some(false))
                            })
                        })
                    })
            }
            TypeMask::STRING => known.iter().any(|h| {
                matches!(h, SchemaExpr::String { min_len: Some(min), max_len: Some(max), .. } if min > max)
            }),
            TypeMask::ARRAY => {
                let facts = ArrayFacts::of(known);
                facts.max.is_some_and(|max| max < facts.min)
                    || (facts.min > 0 && self.entails(&facts.items, &SchemaExpr::Bottom))
            }
            TypeMask::OBJECT => {
                let facts = ObjectFacts::of(known);
                facts.max.is_some_and(|max| max < facts.min)
                    || facts.required.iter().any(|key| {
                        self.entails(&facts.value_of(Some(key)), &SchemaExpr::Bottom)
                    })
                    || (facts.min > 0
                        && self.entails(&facts.value_of(None), &SchemaExpr::Bottom)
                        && self.usable_keys(&facts) < facts.min)
            }
            _ => false,
        };
        if empty {
            return self.by("contradictory hypotheses");
        }
        for (index, hypothesis) in known.iter().enumerate() {
            let SchemaExpr::Not(negated) = hypothesis else {
                continue;
            };
            let mut others = known.to_vec();
            others.remove(index);
            if self.derive(kind, others, negated) {
                return self.by("a negated schema that must hold is contradictory");
            }
        }
        false
    }

    fn split_hypotheses(
        &mut self,
        kind: TypeMask,
        known: &[SchemaExpr],
        goal: &SchemaExpr,
    ) -> bool {
        for (index, hypothesis) in known.iter().enumerate() {
            let branches = match hypothesis {
                SchemaExpr::AnyOf(items) => items.clone(),
                SchemaExpr::OneOf(items) => exclusive_branches(items),
                _ => continue,
            };
            let mut others = known.to_vec();
            others.remove(index);
            return branches.into_iter().all(|branch| {
                let mut extended = others.clone();
                extended.push(branch);
                self.derive(kind, extended, goal)
            }) && self.by("case split over alternatives");
        }
        false
    }
}
