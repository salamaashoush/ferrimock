//! Differential tests for schema inclusion and witness generation against an
//! evaluator that shares no code with the crate.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::cell::Cell;

use ferrimock_verify::{SchemaExpr, check_subtype, generate_witness};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Map, Value, json};

const MAX_STATES: usize = 4096;

/// Numbers in thousandths, which represents everything generated here exactly.
fn thousandths(value: &Value) -> Option<i128> {
    let text = match value {
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    if text.contains(['e', 'E']) {
        let (mantissa, exponent) = text.split_once(['e', 'E'])?;
        let exponent: i32 = exponent.parse().ok()?;
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits: i128 = format!("{whole}{fraction}").parse().ok()?;
        let shift = exponent + 3 - i32::try_from(fraction.len()).ok()?;
        return if shift >= 0 {
            digits.checked_mul(10i128.checked_pow(shift.unsigned_abs())?)
        } else {
            let divisor = 10i128.checked_pow(shift.unsigned_abs())?;
            (digits % divisor == 0).then(|| digits / divisor)
        };
    }
    let negative = text.starts_with('-');
    let digits = text.trim_start_matches('-');
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let fraction = fraction.trim_end_matches('0');
    if fraction.len() > 3 {
        return None;
    }
    let scaled: i128 = format!("{whole}{fraction:0<3}").parse().ok()?;
    Some(if negative { -scaled } else { scaled })
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => match (thousandths(a), thousandths(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

fn has_type(value: &Value, name: &str) -> bool {
    match name {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "number" => value.is_number(),
        "integer" => value.is_number() && thousandths(value).is_some_and(|n| n % 1000 == 0),
        other => panic!("unexpected type {other}"),
    }
}

/// `None` when the value needs more precision than the evaluator has.
fn valid(schema: &Value, value: &Value) -> Option<bool> {
    let Some(schema) = schema.as_object() else {
        return Some(schema.as_bool().unwrap());
    };
    if value.is_number() {
        thousandths(value)?;
    }
    let size = |key: &str| {
        schema
            .get(key)
            .map(|n| usize::try_from(n.as_u64().unwrap()).unwrap())
    };
    let list = |key: &str| schema.get(key).and_then(Value::as_array);
    let mut ok = true;

    if let Some(declared) = schema.get("type") {
        ok &= match declared {
            Value::Array(names) => names.iter().any(|n| has_type(value, n.as_str().unwrap())),
            name => has_type(value, name.as_str().unwrap()),
        };
    }
    if let Some(expected) = schema.get("const") {
        ok &= same(value, expected);
    }
    if let Some(allowed) = list("enum") {
        ok &= allowed.iter().any(|v| same(value, v));
    }
    if let Some(n) = thousandths(value) {
        let bound = |key: &str| schema.get(key).map(|b| thousandths(b).unwrap());
        ok &= bound("minimum").is_none_or(|b| n >= b);
        ok &= bound("maximum").is_none_or(|b| n <= b);
        ok &= bound("exclusiveMinimum").is_none_or(|b| n > b);
        ok &= bound("exclusiveMaximum").is_none_or(|b| n < b);
        ok &= bound("multipleOf").is_none_or(|b| n % b == 0);
    }
    if let Some(text) = value.as_str() {
        let length = text.chars().count();
        ok &= size("minLength").is_none_or(|n| length >= n);
        ok &= size("maxLength").is_none_or(|n| length <= n);
        if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
            ok &= match pattern {
                "^a" => text.starts_with('a'),
                "b$" => text.ends_with('b'),
                "a" => text.contains('a'),
                "^[ab]*$" => text.chars().all(|c| c == 'a' || c == 'b'),
                "^[0-9]+$" => !text.is_empty() && text.chars().all(|c| c.is_ascii_digit()),
                other => panic!("unexpected pattern {other}"),
            };
        }
    }
    if let Some(items) = value.as_array() {
        ok &= size("minItems").is_none_or(|n| items.len() >= n);
        ok &= size("maxItems").is_none_or(|n| items.len() <= n);
        if let Some(schema) = schema.get("items") {
            for item in items {
                ok &= valid(schema, item)?;
            }
        }
    }
    if let Some(object) = value.as_object() {
        ok &= size("minProperties").is_none_or(|n| object.len() >= n);
        ok &= size("maxProperties").is_none_or(|n| object.len() <= n);
        ok &= list("required")
            .into_iter()
            .flatten()
            .all(|key| object.contains_key(key.as_str().unwrap()));
        let declared = schema.get("properties").and_then(Value::as_object);
        for (key, inner) in object {
            let rule = declared
                .and_then(|p| p.get(key))
                .or_else(|| schema.get("additionalProperties"));
            if let Some(rule) = rule {
                ok &= valid(rule, inner)?;
            }
        }
    }
    let hits = |key: &str| -> Option<Option<usize>> {
        let Some(members) = list(key) else {
            return Some(None);
        };
        let mut hits = 0;
        for member in members {
            hits += usize::from(valid(member, value)?);
        }
        Some(Some(hits))
    };
    ok &= hits("allOf")?.is_none_or(|n| n == list("allOf").unwrap().len());
    ok &= hits("anyOf")?.is_none_or(|n| n > 0);
    ok &= hits("oneOf")?.is_none_or(|n| n == 1);
    if let Some(negated) = schema.get("not") {
        ok &= !valid(negated, value)?;
    }
    Some(ok)
}

fn scalar() -> impl Strategy<Value = Value> {
    prop::sample::select(vec![
        json!(null),
        json!(true),
        json!(false),
        json!(-2),
        json!(-1),
        json!(-0.5),
        json!(0),
        json!(0.001),
        json!(0.01),
        json!(0.25),
        json!(0.5),
        json!(1),
        json!(1.0),
        json!(1.5),
        json!(2),
        json!(2.75),
        json!(3),
        json!(4),
        json!(5),
        json!(6),
        json!(7),
        json!(12),
        json!(100),
        json!(""),
        json!("a"),
        json!("b"),
        json!("ab"),
        json!("ba"),
        json!("abb"),
        json!("c"),
        json!("7"),
        json!("42"),
        json!("\n"),
    ])
}

fn instance() -> impl Strategy<Value = Value> {
    scalar().prop_recursive(2, 12, 3, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map(
                prop::sample::select(vec!["a", "b", "c", "z"]),
                inner,
                0..4
            )
            .prop_map(|m| {
                Value::Object(m.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
            }),
        ]
    })
}

fn build(pairs: Vec<(&'static str, Option<Value>)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_string(), v?)))
            .collect::<Map<_, _>>(),
    )
}

fn number_schema() -> impl Strategy<Value = Value> {
    let bound = || {
        prop::option::weighted(
            0.4,
            prop::sample::select(vec![
                json!(-1),
                json!(0),
                json!(0.5),
                json!(1),
                json!(2.5),
                json!(3),
                json!(10),
            ]),
        )
    };
    (
        prop::option::weighted(
            0.8,
            prop::sample::select(vec![json!("integer"), json!("number")]),
        ),
        bound(),
        bound(),
        bound(),
        bound(),
        prop::option::weighted(
            0.3,
            prop::sample::select(vec![
                json!(0.01),
                json!(0.25),
                json!(0.5),
                json!(1),
                json!(2),
                json!(3),
            ]),
        ),
    )
        .prop_map(|(kind, min, max, xmin, xmax, step)| {
            build(vec![
                ("type", kind),
                ("minimum", min),
                ("maximum", max),
                ("exclusiveMinimum", xmin),
                ("exclusiveMaximum", xmax),
                ("multipleOf", step),
            ])
        })
}

fn string_schema() -> impl Strategy<Value = Value> {
    let size = || prop::option::weighted(0.4, (0u64..4).prop_map(Value::from));
    (
        prop::option::weighted(0.8, Just(json!("string"))),
        size(),
        size(),
        prop::option::weighted(
            0.5,
            prop::sample::select(vec![
                json!("^a"),
                json!("b$"),
                json!("a"),
                json!("^[ab]*$"),
                json!("^[0-9]+$"),
            ]),
        ),
    )
        .prop_map(|(kind, min, max, pattern)| {
            build(vec![
                ("type", kind),
                ("minLength", min),
                ("maxLength", max),
                ("pattern", pattern),
            ])
        })
}

fn schema() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        1 => any::<bool>().prop_map(Value::Bool),
        3 => prop::sample::subsequence(
            vec!["null", "boolean", "string", "integer", "number", "array", "object"], 1..3)
            .prop_map(|names| json!({ "type": names })),
        3 => prop::collection::vec(scalar(), 1..4).prop_map(|v| json!({ "enum": v })),
        1 => instance().prop_map(|v| json!({ "const": v })),
        4 => number_schema(),
        3 => string_schema(),
    ];
    leaf.prop_recursive(3, 24, 3, |inner| {
        let size = || prop::option::weighted(0.3, (0u64..4).prop_map(Value::from));
        let object = (
            prop::option::weighted(0.8, Just(json!("object"))),
            prop::collection::btree_map(
                prop::sample::select(vec!["a", "b", "c"]),
                inner.clone(),
                0..3,
            ),
            prop::sample::subsequence(vec!["a", "b", "c"], 0..3),
            prop::option::weighted(0.5, prop_oneof![Just(json!(false)), inner.clone()]),
            size(),
            size(),
        )
            .prop_map(|(kind, props, required, additional, min, max)| {
                build(vec![
                    ("type", kind),
                    ("properties", Some(json!(props))),
                    ("required", Some(json!(required))),
                    ("additionalProperties", additional),
                    ("minProperties", min),
                    ("maxProperties", max),
                ])
            });
        let array = (
            prop::option::weighted(0.8, Just(json!("array"))),
            prop::option::weighted(0.8, inner.clone()),
            size(),
            size(),
        )
            .prop_map(|(kind, items, min, max)| {
                build(vec![
                    ("type", kind),
                    ("items", items),
                    ("minItems", min),
                    ("maxItems", max),
                ])
            });
        let combined = (
            prop::sample::select(vec!["allOf", "anyOf", "oneOf"]),
            prop::collection::vec(inner.clone(), 1..4),
        )
            .prop_map(|(key, members)| json!({ key: members }));
        prop_oneof![
            3 => object,
            2 => array,
            3 => combined,
            1 => inner.prop_map(|s| json!({ "not": s })),
        ]
    })
}

/// Pairs biased towards ones where the first really is included in the second.
fn pair() -> impl Strategy<Value = (Value, Value)> {
    let composed = (schema(), schema(), 0..5u8).prop_map(|(a, b, shape)| match shape {
        0 => (a, b),
        1 => (json!({ "allOf": [a, b] }), b),
        2 => (a.clone(), json!({ "anyOf": [b, a] })),
        3 => (
            json!({ "type": "object", "required": ["a"], "properties": { "a": a } }),
            json!({ "type": "object", "properties": { "a": b } }),
        ),
        _ => (
            json!({ "type": "array", "items": a }),
            json!({ "type": "array", "items": b }),
        ),
    });
    prop_oneof![
        4 => composed,
        2 => (number_schema(), number_schema()),
        1 => (string_schema(), string_schema()),
    ]
}

fn runner(cases: u32) -> TestRunner {
    TestRunner::new(Config {
        cases: Config::default().cases.max(cases),
        failure_persistence: None,
        ..Config::default()
    })
}

#[test]
fn inclusion_agrees_with_an_independent_evaluator() {
    let (proved, violated, undecided) = (Cell::new(0u32), Cell::new(0u32), Cell::new(0u32));
    let values = prop::collection::vec(instance(), 60);
    runner(6000)
        .run(&(pair(), values), |((sub, sup), values)| {
            let a = SchemaExpr::from_json_schema(&sub).unwrap();
            let b = SchemaExpr::from_json_schema(&sup).unwrap();
            match check_subtype(&a, &b, MAX_STATES) {
                Ok(None) => {
                    proved.set(proved.get() + 1);
                    for value in &values {
                        prop_assert!(
                            valid(&sub, value) != Some(true) || valid(&sup, value) != Some(false),
                            "false proof: {sub} <: {sup}, refuted by {value}"
                        );
                    }
                }
                Ok(Some(witness)) => {
                    violated.set(violated.get() + 1);
                    prop_assert!(
                        valid(&sub, &witness) != Some(false) && valid(&sup, &witness) != Some(true),
                        "false violation: {sub} <: {sup}, witness {witness}"
                    );
                }
                Err(_) => undecided.set(undecided.get() + 1),
            }
            Ok(())
        })
        .unwrap();
    println!(
        "proved {} violated {} undecided {}",
        proved.get(),
        violated.get(),
        undecided.get()
    );
    assert!(proved.get() > 500 && violated.get() > 500, "vacuous run");
    assert!(undecided.get() < 400, "too many pairs left undecided");
}

#[test]
fn witnesses_agree_with_an_independent_evaluator() {
    let (found, empty, undecided) = (Cell::new(0u32), Cell::new(0u32), Cell::new(0u32));
    let values = prop::collection::vec(instance(), 60);
    runner(4000)
        .run(&(schema(), values), |(schema, values)| {
            let expr = SchemaExpr::from_json_schema(&schema).unwrap();
            match generate_witness(&expr, MAX_STATES) {
                Ok(Some(witness)) => {
                    found.set(found.get() + 1);
                    prop_assert!(
                        valid(&schema, &witness) != Some(false),
                        "bad witness {witness} for {schema}"
                    );
                }
                Ok(None) => {
                    empty.set(empty.get() + 1);
                    for value in &values {
                        prop_assert!(
                            valid(&schema, value) != Some(true),
                            "{schema} was called unsatisfiable but accepts {value}"
                        );
                    }
                }
                Err(_) => undecided.set(undecided.get() + 1),
            }
            Ok(())
        })
        .unwrap();
    println!(
        "found {} empty {} undecided {}",
        found.get(),
        empty.get(),
        undecided.get()
    );
    assert!(found.get() > 1000 && empty.get() > 50, "vacuous run");
    assert!(undecided.get() < 200, "too many schemas left undecided");
}
