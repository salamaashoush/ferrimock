//! Turns a run into steps a person can follow and a script they can run.

use std::fmt::Write as _;

use serde_json::Value as JsonValue;

use super::model::Model;
use super::runner::{Act, Run};
use crate::verdict::{ConcreteRequest, Counterexample, TraceStep};

pub(super) fn counterexample(
    model: &Model<'_>,
    base_url: &str,
    word: &[Act],
    run: &Run,
    together: Option<usize>,
    confirmed: bool,
) -> Counterexample {
    let labels: Vec<String> = word.iter().map(|&act| model.label(act)).collect();
    let mut tracker = model.track();
    let mut steps = vec![step(run, 0, "a fresh instance".to_string())];
    let mut timeline = String::new();
    let _ = writeln!(timeline, "{:>3}  create", 0);
    for (at, (&act, answer)) in word.iter().zip(&run.answers).enumerate() {
        let expected = tracker.expect(act).say();
        tracker.advance(act, answer);
        let mark = if expected == answer.say() {
            ""
        } else {
            "   <--"
        };
        let label = labels.get(at).map_or("", String::as_str);
        let _ = writeln!(
            timeline,
            "{:>3}  {label:<24} {} (model: {expected}){mark}",
            at + 1,
            answer.say(),
        );
        steps.push(step(run, at + 1, expected));
    }
    Counterexample {
        summary: format!("create, {}", labels.join(", ")),
        steps,
        loop_start: None,
        self_verified: confirmed,
        timeline_ascii: Some(timeline),
        script: Some(script(model, base_url, word, run, together)),
    }
}

fn is_credential(header: &str) -> bool {
    header.eq_ignore_ascii_case("authorization") || header.eq_ignore_ascii_case("cookie")
}

/// Reports end up in CI artifacts, so credentials are left out of them.
fn step(run: &Run, at: usize, expected: String) -> TraceStep {
    let exchange = run.log.get(at);
    let mut request =
        exchange.map_or_else(|| ConcreteRequest::new("GET", "/"), |x| x.request.clone());
    for (name, value) in &mut request.headers {
        if is_credential(name) {
            *value = "$AUTH".to_string();
        }
    }
    TraceStep {
        request,
        advance_clock_ms: None,
        expected_note: Some(expected),
        actual_note: exchange.map(|x| x.summary.clone()),
    }
}

/// Bash that creates its own instance, so that it works more than once.
fn script(
    model: &Model<'_>,
    base_url: &str,
    word: &[Act],
    run: &Run,
    together: Option<usize>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "BASE=\"${{BASE:-{}}}\"",
        base_url.trim_end_matches('/')
    );
    let chooses_id = model.binding.client_chooses_id();
    let uses_uuid = chooses_id
        || run.log.iter().any(|x| {
            let json = x.template.json.as_ref().map(ToString::to_string);
            x.template.path.contains("{uuid}") || json.is_some_and(|j| j.contains("{uuid}"))
        });
    if uses_uuid {
        out.push_str("UUID=\"$(uuidgen | tr 'A-Z' 'a-z')\"\n");
    }
    if chooses_id {
        out.push_str("ID=\"$UUID\"\n");
    }
    let Some(created) = run.log.first() else {
        return out;
    };
    if created
        .request
        .headers
        .iter()
        .any(|(n, _)| is_credential(n))
    {
        out.push_str(": \"${AUTH:?set AUTH to the credential to send}\"\n");
    }
    let create = curl(
        &created.template.path,
        &created.request,
        created.template.json.as_ref(),
        run,
    );
    if chooses_id {
        let _ = writeln!(out, "{create} >/dev/null");
    } else {
        let _ = writeln!(
            out,
            "ID=\"$({create} | jq -r '{}')\"",
            model.binding.id_filter()
        );
    }
    let _ = writeln!(out, "echo \"instance: $ID\"");
    let mut tracker = model.track();
    for (at, &act) in word.iter().enumerate() {
        let (Some(exchange), Some(answer)) = (run.log.get(at + 1), run.answers.get(at)) else {
            break;
        };
        let expected = tracker.expect(act).say();
        tracker.advance(act, answer);
        let _ = writeln!(
            out,
            "# {}: the model expects {expected}, the server gave {}",
            model.label(act),
            answer.say()
        );
        let line = curl(
            &exchange.template.path,
            &exchange.request,
            exchange.template.json.as_ref(),
            run,
        );
        let line = format!("{line} -w ' [%{{http_code}}]\\n'");
        match together {
            Some(first) if at == first => {
                let _ = writeln!(out, "{line} &");
            }
            Some(first) if at == first + 1 => {
                let _ = writeln!(out, "{line} &\nwait");
            }
            _ => {
                let _ = writeln!(out, "{line}");
            }
        }
    }
    out
}

fn curl(path: &str, request: &ConcreteRequest, json: Option<&JsonValue>, run: &Run) -> String {
    let query = request.url.split_once('?').map(|(_, q)| q);
    let path = match query {
        Some(query) if !path.contains('?') => format!("{path}?{query}"),
        _ => path.to_string(),
    };
    let mut out = format!(
        "curl -sS -X {} \"$BASE{}\"",
        request.method,
        open_slots(&path)
    );
    for (name, value) in &request.headers {
        let value = if is_credential(name) {
            "$AUTH".to_string()
        } else if value == &run.id {
            "$ID".to_string()
        } else {
            quoted(value)
        };
        let _ = write!(out, " -H \"{name}: {value}\"");
    }
    if let Some(json) = json {
        let _ = write!(
            out,
            " --data-raw \"{}\"",
            open_slots(&quoted(&json.to_string()))
        );
    }
    out
}

/// Escaped for use between double quotes.
fn quoted(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let escape = matches!(c, '"' | '\\' | '$' | '`').then_some('\\');
            escape.into_iter().chain([c])
        })
        .collect()
}

fn open_slots(text: &str) -> String {
    text.replace("{id}", "$ID").replace("{uuid}", "$UUID")
}
