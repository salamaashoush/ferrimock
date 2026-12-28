//! Whether mock responses conform to the operation or tool they answer for.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ferrimock::config::{MockCollectionConfig, ReturnConfig};
use ferrimock::engine::MockRegistry;
use ferrimock::mcp::manifest::McpManifest;
use ferrimock::spec::infer::openapi::document::{
    Operation, OperationTable, ParamIn, ResponseHeader, SchemaRef, Segment,
};
use ferrimock::spec::validate::{
    ContractValidator, ValidationDirection, validate_value_against_json_schema,
};
use ferrimock::template::render_template;
use ferrimock::types::{
    BodySource, DynamicResponse, MockDefinition, RequestContext, RequestMatcher, ResponseMode,
    StreamingResponse, looks_like_response_envelope,
};
use http::{Method, StatusCode};
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::diff::{find_media, media_essence};
use super::expr::{SchemaExpr, evaluate};
use super::subtype::generate_witness;
use super::template_flow::{self, capture_patterns, references};
use super::wire::{
    PathLanguage, parameter_schema, path_language, sample_text, server_bases, template_shape,
};
use super::{ContractProofOutput, unchecked, violated};
use crate::evidence::Proof;
use crate::lattice::{LowerResult, RequestDomain};
use crate::sfa::Sfa;
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
};

/// Captured text long and varied enough to miss a bound a short one meets.
const LONG_CAPTURE: &str = "sample-value-0123456789";

/// Check static, templated and `states:` responses against the attached
/// OpenAPI operations and MCP output schemas, and templates on their own.
#[must_use]
pub fn check_response_contracts(
    registry: &MockRegistry,
    openapi_tables: &[Arc<OperationTable>],
    mcp_manifests: &[Arc<McpManifest>],
    collection_configs: &[MockCollectionConfig],
    config: &CheckConfig,
) -> ContractProofOutput {
    let mut output = ContractProofOutput::default();
    let mocks = registry.get_enabled_mocks();
    let max_states = config.max_states;
    let tables: Vec<Routes<'_>> = openapi_tables
        .iter()
        .map(|table| Routes::new(table, max_states, &mut output))
        .collect();

    for mock in &mocks {
        if let BodySource::Template { source, .. } = &mock.response.body {
            template_flow::check_injection(mock, source, max_states, &mut output);
            check_envelope_hijack(mock, source, &tables, max_states, &mut output);
        }
    }
    for routes in &tables {
        for mock in &mocks {
            routes.check_mock(mock, &mut output);
        }
        for collection in collection_configs {
            for mock in &collection.mocks {
                routes.check_states(mock, &mut output);
            }
        }
    }
    for manifest in mcp_manifests {
        for mock in &mocks {
            check_mcp_output(manifest, mock, max_states, &mut output);
        }
    }
    say_once_per_mount(&mocks, &mut output.findings);
    output
}

/// A `serve:` mount answers every operation from its document. That is one fact
/// about the mount, not one about each operation in each document.
fn say_once_per_mount(mocks: &[Arc<MockDefinition>], findings: &mut Vec<CheckFinding>) {
    let mut operations: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    findings.retain(|finding| {
        let served = finding.rule == "opaque-handler"
            && mocks
                .iter()
                .any(|m| m.id == finding.subject.as_str() && crate::lattice::is_served_part(m));
        if let Some((mount, operation)) = finding.subject.split_once('#').filter(|_| served) {
            let mount = operations.entry(mount.to_string()).or_default();
            mount.insert(operation.to_string());
        }
        !served
    });
    for (mount, operations) in operations {
        let file = mocks
            .iter()
            .find(|m| m.id.split_once('#').is_some_and(|(id, _)| id == mount))
            .and_then(|m| m.source_file.clone());
        let mut finding = unchecked(
            "U001",
            "served-from-document",
            mount.clone(),
            format!(
                "`{mount}` makes up its answers from its document, for {} operation{}. That they fit it was not proved",
                operations.len(),
                if operations.len() == 1 { "" } else { "s" },
            ),
        );
        finding.location = file;
        finding.fix_hint = Some(
            "`ferrimock check live` tests a running mock, and `behaviour: { validate: strict }` checks each answer as it is sent.".to_string(),
        );
        findings.push(finding);
    }
}

fn at(mut finding: CheckFinding, mock: &MockDefinition) -> CheckFinding {
    finding.location.clone_from(&mock.source_file);
    finding
}

fn opaque_handler(mock: &MockDefinition, what: &str) -> CheckFinding {
    at(
        unchecked(
            "U001",
            "opaque-handler",
            mock.id.to_string(),
            format!(
                "{what} of `{0}` was not checked: it is answered by code, which cannot be looked into",
                mock.id
            ),
        ),
        mock,
    )
}

fn file_body(mock: &MockDefinition) -> CheckFinding {
    at(
        unchecked(
            "U007",
            "unchecked-file-body",
            mock.id.to_string(),
            format!(
                "mock `{}` reads its response from an external file that was not loaded; its body was not checked",
                mock.id
            ),
        ),
        mock,
    )
}

/// Why the body of a mock is not the one its definition holds, if it is not.
fn unmodelled_response(mock: &MockDefinition) -> Option<&'static str> {
    if mock.streaming.is_some() {
        Some("it streams its response, and events are not compared with a response schema")
    } else if matches!(mock.response.mode, ResponseMode::Patch { .. }) {
        Some("it patches an upstream response that is not known here")
    } else if mock.request_transforms.is_some() {
        Some("it forwards to an upstream whose response is not known here")
    } else {
        None
    }
}

struct Route<'a> {
    op: &'a Operation,
    /// Request paths this operation is the most specific match for, per base.
    paths: Vec<Sfa>,
}

struct Routes<'a> {
    table: &'a Arc<OperationTable>,
    validator: ContractValidator,
    operations: Vec<Route<'a>>,
    max_states: usize,
}

/// Whether OpenAPI prefers `a` over `b` on a path both templates match: at the
/// first segment where they differ, `a` is the concrete one.
fn is_more_specific(a: &Operation, b: &Operation) -> bool {
    a.method == b.method
        && a.segments.len() == b.segments.len()
        && a.segments
            .iter()
            .zip(&b.segments)
            .find_map(|(a, b)| match (a, b) {
                (Segment::Literal(_), Segment::Param(_)) => Some(true),
                (Segment::Param(_), Segment::Literal(_)) => Some(false),
                _ => None,
            })
            .unwrap_or(false)
}

struct Answer<'a> {
    status: StatusCode,
    content_type: Option<&'a str>,
    headers: Vec<(&'a str, &'a str)>,
    body: &'a [u8],
}

enum Judgement {
    Conforms,
    Violates(String),
    Undecided(String),
}

impl<'a> Routes<'a> {
    fn new(
        table: &'a Arc<OperationTable>,
        max_states: usize,
        output: &mut ContractProofOutput,
    ) -> Self {
        let bases = server_bases(table);
        let mut routes = Vec::new();
        for op in &table.operations {
            let paths: Result<Vec<Sfa>, _> = bases
                .iter()
                .map(|base| {
                    let PathLanguage { mut outer, .. } =
                        path_language(op, table, base, max_states)?;
                    for other in table.operations.iter().filter(|o| is_more_specific(o, op)) {
                        outer = outer
                            .difference(&template_shape(other, base, max_states)?, max_states)?;
                    }
                    Ok::<_, crate::verdict::UncheckedReason>(outer)
                })
                .collect();
            match paths {
                Ok(paths) => routes.push(Route { op, paths }),
                Err(reason) => output.findings.push(unchecked(
                    "U006",
                    "unchecked-openapi-operation",
                    format!("{} {}", op.method, op.path),
                    format!(
                        "responses of `{}` were not checked: its paths could not be modelled ({reason})",
                        op.id
                    ),
                )),
            }
        }
        Self {
            table,
            validator: ContractValidator::new(Arc::clone(table)),
            operations: routes,
            max_states,
        }
    }

    /// Operations a request to one of these paths can be answered for.
    fn operations(
        &self,
        request: &RequestMatcher,
    ) -> Result<Vec<&'a Operation>, crate::verdict::UncheckedReason> {
        let mut paths = if request.url_patterns.is_empty() {
            Sfa::all_utf8()
        } else {
            Sfa::empty()
        };
        for pattern in &request.url_patterns {
            let language = Sfa::from_url_path_pattern(pattern, self.max_states)?;
            paths = paths.union(&language, self.max_states)?;
        }
        let bases = self.operations.first().map_or(0, |r| r.paths.len());
        for base in 0..bases {
            let mut matching = Vec::new();
            for route in &self.operations {
                let Some(language) = route.paths.get(base) else {
                    continue;
                };
                if (request.methods.is_empty() || request.methods.contains(&route.op.method))
                    && !language.intersect(&paths, self.max_states)?.is_empty()
                {
                    matching.push(route.op);
                }
            }
            if !matching.is_empty() {
                return Ok(matching);
            }
        }
        Ok(Vec::new())
    }

    fn judge(&self, op: &Operation, answer: &Answer<'_>) -> Judgement {
        if op.responses.is_empty() {
            return Judgement::Undecided(format!("operation `{}` declares no responses", op.id));
        }
        let mut problems: Vec<String> = self
            .validator
            .validate_response(op, answer.status, answer.content_type, answer.body)
            .iter()
            .map(|v| format!("{} [{}]: {}", v.pointer, v.keyword, v.message))
            .collect();
        let mut doubts: Vec<String> = Vec::new();
        let Some(spec) = op.response_for_status(answer.status.as_u16()) else {
            return Judgement::Violates(problems.join("; "));
        };

        let media = answer
            .content_type
            .and_then(|ct| find_media(&spec.content, &media_essence(ct)));
        if let Some((entry, schema)) = media.and_then(|m| Some((m, m.schema.as_ref()?))) {
            let essence = media_essence(&entry.media_type);
            let is_json = essence.ends_with("/json") || essence.ends_with("+json");
            if is_json || essence == "*/*" {
                if let Ok(body) = serde_json::from_slice::<JsonValue>(answer.body) {
                    self.judge_body(schema, &body, &mut problems, &mut doubts);
                }
            } else {
                doubts.push(format!("the schema of `{essence}` bodies is not evaluated"));
            }
        }

        for header in &spec.headers {
            self.judge_header(header, answer, &mut problems, &mut doubts);
        }
        if !problems.is_empty() {
            Judgement::Violates(problems.join("; "))
        } else if doubts.is_empty() {
            Judgement::Conforms
        } else {
            Judgement::Undecided(doubts.join("; "))
        }
    }

    fn judge_body(
        &self,
        schema: &SchemaRef,
        body: &JsonValue,
        problems: &mut Vec<String>,
        doubts: &mut Vec<String>,
    ) {
        let expr = SchemaExpr::lower_for_value(
            schema,
            &self.table.schemas,
            ValidationDirection::Response,
            body,
        );
        match evaluate(&expr, body) {
            Some(true) => {}
            Some(false) => {
                if problems.is_empty() {
                    problems.push("body does not satisfy the declared schema".to_string());
                }
            }
            None => {
                // The runtime validator reads `additionalProperties` and `items`
                // without the keywords that modify them, so on such schemas its
                // complaints may be about valid data.
                let misread = expr.any(&mut |e| {
                    matches!(e, SchemaExpr::Opaque { keyword, .. }
                        if matches!(*keyword, "patternProperties" | "prefixItems" | "properties" | "items"))
                });
                if misread {
                    problems.clear();
                }
                if problems.is_empty() {
                    doubts.push(expr.first_opaque().map_or_else(
                        || "part of the schema has no exact meaning here".to_string(),
                        |keyword| format!("`{keyword}` is not evaluated"),
                    ));
                }
            }
        }
    }

    fn judge_header(
        &self,
        header: &ResponseHeader,
        answer: &Answer<'_>,
        problems: &mut Vec<String>,
        doubts: &mut Vec<String>,
    ) {
        let sent = answer
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&header.name));
        let Some((_, value)) = sent else {
            if header.required {
                problems.push(format!(
                    "/{} [header]: required response header is missing",
                    header.name
                ));
            }
            return;
        };
        let Some(schema) = &header.schema else { return };
        if value.contains("{{") || value.contains("{%") {
            doubts.push(format!("header `{}` is a template", header.name));
            return;
        }
        let schema = SchemaExpr::lower_schema_ref(
            schema,
            &self.table.schemas,
            ValidationDirection::Response,
        );
        // A header carries text; it conforms when some reading of it does.
        let mut readings = vec![JsonValue::from(*value)];
        if let Ok(scalar @ (JsonValue::Number(_) | JsonValue::Bool(_))) =
            serde_json::from_str::<JsonValue>(value)
        {
            readings.push(scalar);
        }
        let verdicts: Vec<Option<bool>> = readings.iter().map(|r| evaluate(&schema, r)).collect();
        if verdicts.contains(&Some(true)) {
            return;
        }
        if verdicts.contains(&None) {
            doubts.push(format!(
                "the schema of header `{}` is not modelled",
                header.name
            ));
        } else {
            problems.push(format!(
                "/{} [header]: `{value}` does not satisfy the declared schema",
                header.name
            ));
        }
    }

    /// Judge a response that is the same for every request.
    fn check_fixed(
        &self,
        subject: &str,
        op: &Operation,
        answer: &Answer<'_>,
        chaos: bool,
        output: &mut ContractProofOutput,
    ) {
        let label = format!("{subject} -> {}", op.id);
        match self.judge(op, answer) {
            Judgement::Conforms => output.proofs.extend(
                Proof::by_exhaustion(
                    CheckCategory::Contract,
                    label,
                    format!(
                        "the fixed response (status {}) has a declared status, media type, headers and body",
                        answer.status.as_u16()
                    ),
                    [answer],
                    |answer| matches!(self.judge(op, answer), Judgement::Conforms),
                )
                .map(|p| {
                    if chaos {
                        p.assuming("no fault is injected by the mock's chaos profile")
                    } else {
                        p
                    }
                }),
            ),
            Judgement::Violates(details) => {
                output.findings.push(drift(label, format!(
                    "static response of `{subject}` violates OpenAPI operation `{}`: {details}",
                    op.id
                )));
            }
            Judgement::Undecided(reason) => output.findings.push(unchecked(
                "U011",
                "unchecked-response-contract",
                label,
                format!(
                    "conformance of `{subject}` to OpenAPI operation `{}` is undecided: {reason}",
                    op.id
                ),
            )),
        }
    }

    fn check_mock(&self, mock: &MockDefinition, output: &mut ContractProofOutput) {
        let ops = match self.operations(&mock.request) {
            Ok(ops) => ops,
            Err(reason) => {
                output.findings.push(at(
                    unchecked(
                        "U011",
                        "unchecked-response-contract",
                        mock.id.to_string(),
                        format!(
                            "responses of `{}` were not checked against `{}`: its URL pattern could not be modelled ({reason})",
                            mock.id, self.table.title
                        ),
                    ),
                    mock,
                ));
                return;
            }
        };
        if ops.is_empty() {
            return;
        }
        if let Some(reason) = unmodelled_response(mock) {
            output.findings.push(at(
                unchecked(
                    "U011",
                    "unchecked-response-contract",
                    mock.id.to_string(),
                    format!("responses of `{}` were not checked: {reason}", mock.id),
                ),
                mock,
            ));
            return;
        }
        let first_new = output.findings.len();
        match &mock.response.body {
            BodySource::Handler { .. } | BodySource::ForeignHandler(_) => {
                output
                    .findings
                    .push(opaque_handler(mock, "response contract"));
            }
            BodySource::File(_) | BodySource::Folder(_) => {
                output.findings.push(file_body(mock));
            }
            BodySource::Inline(_) | BodySource::FileCached(_) => {
                let Some(bytes) = mock.response.body.fixed() else {
                    return;
                };
                let content_type = content_type(mock, bytes);
                let answer = Answer {
                    status: mock.response.status,
                    content_type: content_type.as_deref(),
                    headers: own_headers(mock),
                    body: bytes,
                };
                for op in ops {
                    self.check_fixed(&mock.id, op, &answer, mock.chaos.is_some(), output);
                }
            }
            BodySource::Template { source, .. } => {
                for op in ops {
                    self.check_template(mock, source, op, output);
                }
            }
        }
        for finding in output.findings.iter_mut().skip(first_new) {
            finding.location.clone_from(&mock.source_file);
        }
    }

    fn check_template(
        &self,
        mock: &MockDefinition,
        source: &str,
        op: &Operation,
        output: &mut ContractProofOutput,
    ) {
        let samples = self.samples(&mock.request, mock.vars.as_ref(), source, op);
        let mut rendered: Vec<(String, String)> = Vec::new();
        let mut failure = None;
        let mut whole = 0usize;
        for sample in &samples {
            match render_template(source, &sample.context) {
                Ok(text) => {
                    whole += 1;
                    if !rendered.iter().any(|(_, known)| *known == text) {
                        rendered.push((sample.label.clone(), text));
                    }
                }
                Err(error) => failure = failure.or(Some((sample, error.to_string()))),
            }
        }
        for (index, branch) in extract_tera_branches(source).iter().enumerate() {
            for sample in &samples {
                if let Ok(text) = render_template(branch, &sample.context) {
                    if !text.trim().is_empty() && !rendered.iter().any(|(_, known)| *known == text)
                    {
                        rendered.push((format!("branch#{}", index + 1), text));
                    }
                    break;
                }
            }
        }

        if let Some((sample, error)) = failure {
            output
                .findings
                .push(Self::render_failure(mock, op, sample, &error, whole > 0));
        }
        for (label, text) in rendered {
            let response = DynamicResponse::from_rendered_string(text);
            let status = response.status.unwrap_or(mock.response.status);
            let mut headers = own_headers(mock);
            for (name, value) in response.headers.iter().flatten() {
                headers.retain(|(known, _)| !known.eq_ignore_ascii_case(name));
                headers.push((name.as_str(), value.as_str()));
            }
            let content_type = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .map(|(_, value)| (*value).to_string())
                .or_else(|| sniffed_type(&response.body));
            let answer = Answer {
                status,
                content_type: content_type.as_deref(),
                headers,
                body: &response.body,
            };
            let subject = format!("{} ({label}) -> {}", mock.id, op.id);
            match self.judge(op, &answer) {
                Judgement::Conforms => output.sampled_ok_count += 1,
                Judgement::Violates(details) => output.findings.push(drift(
                    subject,
                    format!(
                        "template of mock `{}` rendered for `{label}` violates OpenAPI operation `{}`: {details}",
                        mock.id, op.id
                    ),
                )),
                Judgement::Undecided(reason) => output.findings.push(unchecked(
                    "U011",
                    "unchecked-response-contract",
                    subject,
                    format!(
                        "conformance of mock `{}` rendered for `{label}` is undecided: {reason}",
                        mock.id
                    ),
                )),
            }
        }
    }

    fn render_failure(
        mock: &MockDefinition,
        op: &Operation,
        sample: &Sample,
        error: &str,
        renders_otherwise: bool,
    ) -> CheckFinding {
        let reason = error
            .lines()
            .find_map(|l| l.trim().strip_prefix("Message:"))
            .unwrap_or(error)
            .trim();
        let subject = format!("{} ({}) -> {}", mock.id, sample.label, op.id);
        if renders_otherwise && sample.is_minimal {
            let request = ConcreteRequest::new(op.method.as_str(), sample.context.uri.clone());
            let mut finding = drift(
                subject,
                format!(
                    "template of mock `{}` fails to render for a valid request to `{}` that leaves out optional query parameters: {reason}",
                    mock.id, op.id
                ),
            );
            finding.counterexample = Some(Counterexample::single(
                format!("rendering mock `{}` fails: {reason}", mock.id),
                request,
                Some("a rendered response".to_string()),
                Some(reason.to_string()),
                true,
            ));
            return finding;
        }
        unchecked(
            "U009",
            "unchecked-template",
            subject,
            format!(
                "template of mock `{}` could not be rendered for a sampled request ({}): {reason}",
                mock.id, sample.label
            ),
        )
    }

    /// Requests to render a template for. Values come from the operation's
    /// parameter schemas where it declares them.
    fn samples(
        &self,
        request: &RequestMatcher,
        vars: Option<&JsonMap<String, JsonValue>>,
        source: &str,
        op: &Operation,
    ) -> Vec<Sample> {
        let book = &self.table.schemas;
        let captures = request_captures(request);
        let declared = |location: ParamIn, name: &str| {
            op.parameters
                .iter()
                .find(|p| p.location == location && p.name == name)
        };
        let mut minimal = RequestContext::new();
        minimal.method = op.method.as_str().to_string();
        minimal.vars = vars.cloned();
        minimal
            .headers
            .insert("host".to_string(), "localhost".to_string());
        minimal.path = request
            .url_patterns
            .first()
            .and_then(|p| Sfa::from_url_path_pattern(p, self.max_states).ok())
            .and_then(|l| l.shortest_witness())
            .unwrap_or_else(|| op.path.to_string());

        let mut varied = minimal.clone();
        // A pattern need not call its parameters what the document does.
        let in_order: Vec<&str> = op.path_params().map(AsRef::as_ref).collect();
        let same_number = in_order.len() == captures.len();
        for (at, (name, regex)) in captures.iter().enumerate() {
            let language = Sfa::from_anchored_regex(regex, self.max_states).ok();
            let accepts = |text: &str| language.as_ref().is_some_and(|l| l.accepts(text));
            let param = declared(ParamIn::Path, name).or_else(|| {
                let there = in_order.get(at).filter(|_| same_number)?;
                declared(ParamIn::Path, there)
            });
            let typical = param
                .and_then(|p| sample_text(p, book, self.max_states))
                .filter(|text| accepts(text))
                .or_else(|| language.as_ref().and_then(Sfa::shortest_witness))
                .unwrap_or_else(|| "1".to_string());
            let long_is_valid = param.is_none_or(|p| {
                evaluate(&parameter_schema(p, book), &LONG_CAPTURE.into()) == Some(true)
            });
            let long = if accepts(LONG_CAPTURE) && long_is_valid {
                LONG_CAPTURE.to_string()
            } else {
                typical.clone()
            };
            minimal.captures.insert(name.clone(), typical);
            varied.captures.insert(name.clone(), long);
        }

        if let Some(body) = self.sample_body(op) {
            for context in [&mut minimal, &mut varied] {
                context.body = Some(body.to_string());
                context.body_json = Some(body.clone());
            }
        }

        let mut gated = false;
        for gate in &request.query_matchers {
            let value = declared(ParamIn::Query, &gate.name)
                .and_then(|p| sample_text(p, book, self.max_states))
                .unwrap_or_else(|| "1".to_string());
            gated = true;
            minimal.query.insert(gate.name.clone(), value);
        }
        for param in &op.parameters {
            if param.required
                && param.location == ParamIn::Query
                && let Some(value) = sample_text(param, book, self.max_states)
            {
                minimal.query.insert(param.name.to_string(), value);
            }
        }
        varied.query.clone_from(&minimal.query);
        for name in references(source, "query").0 {
            varied.query.entry(name.clone()).or_insert_with(|| {
                declared(ParamIn::Query, &name)
                    .and_then(|p| sample_text(p, book, self.max_states))
                    .unwrap_or_else(|| "1".to_string())
            });
        }
        for name in references(source, "headers").0 {
            varied
                .headers
                .entry(name)
                .or_insert_with(|| "1".to_string());
        }
        for context in [&mut minimal, &mut varied] {
            let query: Vec<String> = context
                .query
                .iter()
                .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
                .collect();
            context.uri = if query.is_empty() {
                context.path.clone()
            } else {
                format!("{}?{}", context.path, query.join("&"))
            };
        }
        // Headers and bodies a gate demands are not reproduced, so a failure
        // is only pinned on a request when nothing but the path was asked for.
        let faithful = !gated
            && request.header_matchers.is_empty()
            && request.body_matcher.is_none()
            && references(source, "headers").0.is_empty();
        vec![
            Sample {
                label: "every referenced parameter present".to_string(),
                context: varied,
                is_minimal: false,
            },
            Sample {
                label: "required parameters only".to_string(),
                context: minimal,
                is_minimal: faithful,
            },
        ]
    }

    fn sample_body(&self, op: &Operation) -> Option<JsonValue> {
        let schema = op.request_body.as_ref()?;
        let expr =
            SchemaExpr::lower_schema_ref(schema, &self.table.schemas, ValidationDirection::Request);
        generate_witness(&expr, self.max_states).ok()?
    }

    /// Check the `states:` and `on_conflict:` responses of a collection entry.
    fn check_states(&self, mock: &ferrimock::config::MockConfig, output: &mut ContractProofOutput) {
        let mut answers: Vec<(String, &ReturnConfig, u16)> = Vec::new();
        for (state, answer) in mock.states.iter().flatten() {
            answers.push((format!("{}.states.{state}", mock.id), answer, 200));
        }
        if let Some(answer) = &mock.on_conflict {
            answers.push((format!("{}.on_conflict", mock.id), answer, 409));
        }
        if answers.is_empty() {
            return;
        }
        let Some(matcher) = &mock.match_config else {
            return;
        };
        let undecided = |reason: String| {
            unchecked(
                "U011",
                "unchecked-response-contract",
                mock.id.clone(),
                format!(
                    "state responses of `{}` were not checked: {reason}",
                    mock.id
                ),
            )
        };
        let request = match matcher.clone().into_request_config().into_request_matcher() {
            Ok(request) => request,
            Err(error) => {
                output.findings.push(undecided(error.to_string()));
                return;
            }
        };
        let ops = match self.operations(&request) {
            Ok(ops) => ops,
            Err(reason) => {
                output.findings.push(undecided(reason.to_string()));
                return;
            }
        };
        for (label, answer, default_status) in answers {
            if matches!(answer, ReturnConfig::Structured { mcp: Some(_), .. }) {
                output
                    .findings
                    .push(undecided(format!("`{label}` is an MCP response")));
                continue;
            }
            for (status, content_type, body) in state_cases(answer, default_status) {
                let Ok(status) = StatusCode::from_u16(status) else {
                    output.findings.push(undecided(format!(
                        "`{label}` names the invalid status {status}"
                    )));
                    continue;
                };
                for op in &ops {
                    self.check_state(
                        &label,
                        &request,
                        op,
                        &Answer {
                            status,
                            content_type: Some(&content_type),
                            headers: state_headers(answer),
                            body: body.as_bytes(),
                        },
                        output,
                    );
                }
            }
        }
    }

    fn check_state(
        &self,
        label: &str,
        request: &RequestMatcher,
        op: &Operation,
        answer: &Answer<'_>,
        output: &mut ContractProofOutput,
    ) {
        let source = std::str::from_utf8(answer.body).unwrap_or("");
        if !source.contains("{{") && !source.contains("{%") {
            self.check_fixed(label, op, answer, false, output);
            return;
        }
        for sample in self.samples(request, None, source, op) {
            let subject = format!("{label} ({}) -> {}", sample.label, op.id);
            let text = match render_template(source, &sample.context) {
                Ok(text) => text,
                Err(error) => {
                    output.findings.push(unchecked(
                        "U009",
                        "unchecked-template",
                        subject,
                        format!("`{label}` could not be rendered for a sampled request: {error}"),
                    ));
                    continue;
                }
            };
            let rendered = Answer {
                status: answer.status,
                content_type: answer.content_type,
                headers: answer.headers.clone(),
                body: text.as_bytes(),
            };
            match self.judge(op, &rendered) {
                Judgement::Conforms => output.sampled_ok_count += 1,
                Judgement::Violates(details) => output.findings.push(drift(
                    subject,
                    format!(
                        "response `{label}` violates OpenAPI operation `{}`: {details}",
                        op.id
                    ),
                )),
                Judgement::Undecided(reason) => output.findings.push(unchecked(
                    "U011",
                    "unchecked-response-contract",
                    subject,
                    format!("conformance of `{label}` is undecided: {reason}"),
                )),
            }
        }
    }
}

struct Sample {
    label: String,
    context: RequestContext,
    /// Whether a real request produces exactly this context.
    is_minimal: bool,
}

fn drift(subject: String, message: String) -> CheckFinding {
    let mut finding = violated(
        "V011",
        "response-contract-drift",
        DiagnosticSeverity::Error,
        subject,
        message,
    );
    finding.fix_hint = Some(
        "Change the response status, headers or body to what the specification declares, or the specification to what is served."
            .to_string(),
    );
    finding
}

fn request_captures(request: &RequestMatcher) -> Vec<(String, String)> {
    request
        .url_patterns
        .iter()
        .filter_map(|pattern| match pattern {
            ferrimock::types::UrlPattern::Regex(regex) => {
                Some(crate::sfa::extract_named_capture_patterns(regex.as_str()))
            }
            _ => None,
        })
        .flatten()
        .collect()
}

/// The status, media type and body template of a per-state response.
fn state_cases(answer: &ReturnConfig, default_status: u16) -> Vec<(u16, String, String)> {
    let json = || "application/json".to_string();
    match answer {
        ReturnConfig::Template(body) => vec![(default_status, json(), body.clone())],
        ReturnConfig::StatusShortcuts(cases) => cases
            .iter()
            .map(|(status, body)| (*status, json(), body.clone()))
            .collect(),
        ReturnConfig::Structured {
            status,
            headers,
            body,
            template,
            json: value,
            ..
        } => {
            let content_type = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .map_or_else(json, |(_, value)| value.clone());
            let body = if value.is_null() {
                template
                    .clone()
                    .or_else(|| body.clone())
                    .unwrap_or_else(|| "{}".to_string())
            } else {
                value.to_string()
            };
            vec![(status.unwrap_or(default_status), content_type, body)]
        }
    }
}

fn state_headers(answer: &ReturnConfig) -> Vec<(&str, &str)> {
    match answer {
        ReturnConfig::Structured { headers, .. } => headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect(),
        _ => Vec::new(),
    }
}

fn own_headers(mock: &MockDefinition) -> Vec<(&str, &str)> {
    mock.response
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

fn sniffed_type(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?.trim_start();
    (text.starts_with('{') || text.starts_with('[')).then(|| "application/json".to_string())
}

fn content_type(mock: &MockDefinition, body: &[u8]) -> Option<String> {
    own_headers(mock)
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.to_string())
        .or_else(|| sniffed_type(body))
}

fn check_mcp_output(
    manifest: &McpManifest,
    mock: &MockDefinition,
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    let Some(pattern) = mock
        .request
        .mcp_matcher
        .as_ref()
        .and_then(|m| m.tool.as_ref())
    else {
        return;
    };
    if let LowerResult::Unsat(_) = RequestDomain::from_mock(mock, max_states) {
        return;
    }
    for tool in manifest.tools.iter().filter(|t| pattern.matches(&t.name)) {
        let Some(schema) = &tool.output_schema else {
            continue;
        };
        let subject = format!("{} -> mcp:{}", mock.id, tool.name);
        let undecided = |code: &str, rule: &str, reason: String| {
            at(
                unchecked(
                    code,
                    rule,
                    subject.clone(),
                    format!(
                        "conformance of mock `{}` to the outputSchema of MCP tool `{}` is undecided: {reason}",
                        mock.id, tool.name
                    ),
                ),
                mock,
            )
        };
        // Every MCP mock answers through a transport that carries its body.
        let through_transport = mock
            .streaming
            .as_ref()
            .is_some_and(StreamingResponse::is_dynamic_stream);
        if let Some(reason) = unmodelled_response(mock).filter(|_| !through_transport) {
            output.findings.push(undecided(
                "U011",
                "unchecked-response-contract",
                reason.to_string(),
            ));
            continue;
        }
        let (texts, is_fixed) = match &mock.response.body {
            BodySource::Inline(bytes) => (vec![bytes.to_vec()], true),
            BodySource::FileCached(file) => (vec![file.bytes.to_vec()], true),
            BodySource::Handler { .. } | BodySource::ForeignHandler(_) => {
                output
                    .findings
                    .push(opaque_handler(mock, "MCP outputSchema"));
                continue;
            }
            BodySource::File(_) | BodySource::Folder(_) => {
                output.findings.push(file_body(mock));
                continue;
            }
            BodySource::Template { source, .. } => {
                match render_template(source, &tool_context(mock, tool, max_states)) {
                    Ok(text) => (
                        vec![DynamicResponse::from_rendered_string(text).body.to_vec()],
                        false,
                    ),
                    Err(error) => {
                        output.findings.push(undecided(
                            "U009",
                            "unchecked-template",
                            format!(
                                "the template could not be rendered for a sampled call: {error}"
                            ),
                        ));
                        continue;
                    }
                }
            }
        };
        for bytes in texts {
            match judge_tool_output(schema, &bytes) {
                Judgement::Conforms if is_fixed => output.proofs.extend(
                    Proof::by_exhaustion(
                        CheckCategory::Contract,
                        &subject,
                        "the fixed tool result satisfies the declared outputSchema",
                        [bytes.as_slice()],
                        |bytes| matches!(judge_tool_output(schema, bytes), Judgement::Conforms),
                    )
                    .map(|p| {
                        if through_transport {
                            p.assuming(
                                "the MCP transport delivers the defined body as the tool result",
                            )
                        } else {
                            p
                        }
                    }),
                ),
                Judgement::Conforms => output.sampled_ok_count += 1,
                Judgement::Violates(details) => output.findings.push(at(
                    drift(
                        subject.clone(),
                        format!(
                            "response of mock `{}` violates MCP tool `{}` outputSchema: {details}",
                            mock.id, tool.name
                        ),
                    ),
                    mock,
                )),
                Judgement::Undecided(reason) => {
                    output
                        .findings
                        .push(undecided("U011", "unchecked-response-contract", reason));
                }
            }
        }
    }
}

fn tool_context(
    mock: &MockDefinition,
    tool: &ferrimock::mcp::protocol::McpToolDef,
    max_states: usize,
) -> RequestContext {
    let arguments = generate_witness(
        &SchemaExpr::lower_json_schema(&tool.input_schema),
        max_states,
    )
    .ok()
    .flatten()
    .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    let mut context = RequestContext::new();
    context.method = Method::POST.as_str().to_string();
    context.path = "/mcp".to_string();
    context.uri = "/mcp".to_string();
    context.vars.clone_from(&mock.vars);
    context
        .headers
        .insert("content-type".to_string(), "application/json".to_string());
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": tool.name, "arguments": arguments },
    });
    context.body = Some(body.to_string());
    context.body_json = Some(body);
    for (name, regex) in capture_patterns(mock) {
        let value = Sfa::from_anchored_regex(&regex, max_states)
            .ok()
            .and_then(|l| l.shortest_witness())
            .unwrap_or_else(|| "1".to_string());
        context.captures.insert(name, value);
    }
    context
}

/// Compare a JSON-RPC tool result with the tool's `outputSchema`.
fn judge_tool_output(schema: &JsonValue, bytes: &[u8]) -> Judgement {
    let Ok(parsed) = serde_json::from_slice::<JsonValue>(bytes) else {
        return Judgement::Undecided(
            "the body is not a single JSON document, so its result was not found".to_string(),
        );
    };
    let result = parsed.get("result");
    if parsed.get("error").is_some()
        || result
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool)
            == Some(true)
    {
        return Judgement::Undecided(
            "it answers with an error, which an outputSchema does not describe".to_string(),
        );
    }
    let structured = result.and_then(|r| {
        r.get("structuredContent").cloned().or_else(|| {
            let text = r
                .get("content")?
                .as_array()?
                .first()?
                .get("text")?
                .as_str()?;
            serde_json::from_str::<JsonValue>(text).ok()
        })
    });
    let value = structured.unwrap_or(parsed);
    let problems: Vec<String> =
        validate_value_against_json_schema(schema, &value, ValidationDirection::Response)
            .iter()
            .map(|v| format!("{} [{}]: {}", v.pointer, v.keyword, v.message))
            .collect();
    let expr = SchemaExpr::lower_json_schema(schema);
    match (evaluate(&expr, &value), problems.is_empty()) {
        (Some(true), true) => Judgement::Conforms,
        (Some(false), true) => {
            Judgement::Violates("the result does not satisfy the declared schema".to_string())
        }
        (Some(_), false) => Judgement::Violates(problems.join("; ")),
        (None, _) => Judgement::Undecided(expr.first_opaque().map_or_else(
            || "part of the schema has no exact meaning here".to_string(),
            |keyword| format!("`{keyword}` is not evaluated"),
        )),
    }
}

/// Report templates whose output the engine takes for a response envelope
/// although the author meant it as the body.
fn check_envelope_hijack(
    mock: &MockDefinition,
    source: &str,
    tables: &[Routes<'_>],
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    let mut context = RequestContext::new();
    context.method = mock
        .request
        .methods
        .first()
        .map_or("GET", Method::as_str)
        .to_string();
    context.path = "/".to_string();
    context.uri = "/".to_string();
    context.vars.clone_from(&mock.vars);
    for (name, regex) in capture_patterns(mock) {
        let value = Sfa::from_anchored_regex(&regex, max_states)
            .ok()
            .and_then(|l| l.shortest_witness())
            .unwrap_or_else(|| "1".to_string());
        context.captures.insert(name, value);
    }
    let mut varied = context.clone();
    for name in references(source, "query").0 {
        varied.query.insert(name, "1".to_string());
    }

    let mut sources = vec![source.to_string()];
    sources.extend(extract_tera_branches(source));
    for text in &sources {
        let Ok(rendered) =
            render_template(text, &context).or_else(|_| render_template(text, &varied))
        else {
            continue;
        };
        let trimmed = rendered.trim();
        if !looks_like_response_envelope(trimmed) {
            continue;
        }
        let Ok(JsonValue::Object(object)) = serde_json::from_str::<JsonValue>(trimmed) else {
            continue;
        };
        let odd_status = object
            .get("status")
            .is_some_and(|v| v.as_u64().and_then(|n| u16::try_from(n).ok()).is_none());
        let odd_headers = object.get("headers").is_some_and(|v| !v.is_object());
        let meant_as_body = tables.iter().any(|routes| {
            routes
                .operations(&mock.request)
                .unwrap_or_default()
                .into_iter()
                .any(|op| {
                    op.response_for_status(mock.response.status.as_u16())
                        .and_then(|r| r.schema.as_ref())
                        .and_then(|s| routes.table.schemas.effective(s))
                        .is_some_and(|node| object.keys().all(|k| node.property(k).is_some()))
                })
        });
        if !(odd_status || odd_headers || meant_as_body) {
            continue;
        }
        let keys: Vec<&str> = object.keys().map(String::as_str).collect();
        let mut finding = violated(
            "V013",
            "envelope-hijack",
            DiagnosticSeverity::Warning,
            mock.id.to_string(),
            format!(
                "template of mock `{}` renders a JSON object with keys [{}], all of them envelope keys (`status`, `headers`, `body`), so it is served as a response envelope instead of as the body",
                mock.id,
                keys.join(", ")
            ),
        );
        finding.fix_hint = Some(
            "Wrap the payload as `{ \"status\": 200, \"body\": ... }` or include a field that is not an envelope key."
                .to_string(),
        );
        output.findings.push(at(finding, mock));
        return;
    }
}

fn normalize_tera_tag_body(raw: &str) -> &str {
    raw.trim()
        .strip_prefix('-')
        .unwrap_or_else(|| raw.trim())
        .strip_suffix('-')
        .unwrap_or_else(|| raw.trim().strip_prefix('-').unwrap_or_else(|| raw.trim()))
        .trim()
}

fn is_pure_machine_preamble(prefix: &str) -> bool {
    let trimmed = prefix.trim();
    !trimmed.is_empty()
        && trimmed.starts_with("{%")
        && trimmed.ends_with("%}")
        && (trimmed.contains("machine_state(")
            || trimmed.contains("machine_fire(")
            || trimmed.contains("machine_try_fire("))
}

/// Extract individual branch templates from `{% if ... %} ... {% elif ... %} ... {% else %} ... {% endif %}`
/// blocks (including whitespace-control tags `{%- ... -%}`), preserving any surrounding JSON wrapper!
fn extract_tera_branches(source: &str) -> Vec<String> {
    const MAX_BRANCHES: usize = 16;
    let mut results = Vec::new();
    let mut worklist = vec![source.to_string()];
    let mut expanded_any = false;

    while let Some(cur) = worklist.pop() {
        if results.len() >= MAX_BRANCHES {
            break;
        }
        let Some((prefix, segs, has_else, suffix)) = split_first_tera_if(&cur) else {
            if expanded_any {
                let trimmed = cur.trim();
                if !trimmed.is_empty() && !results.iter().any(|r| r == trimmed) {
                    results.push(trimmed.to_string());
                }
            }
            continue;
        };
        expanded_any = true;

        // If `prefix` is purely a lowered `{%- set _at = machine_state(...) -%}` preamble with no
        // literal JSON wrapper, omit it so standalone `render_template` succeeds on every branch.
        let eff_prefix = if is_pure_machine_preamble(prefix) {
            ""
        } else {
            prefix
        };

        for seg in segs {
            let combined = format!("{eff_prefix}{seg}{suffix}");
            if worklist.len() + results.len() < MAX_BRANCHES {
                worklist.push(combined);
            }
        }
        if !has_else {
            let combined = format!("{eff_prefix}{suffix}");
            if !combined.trim().is_empty() && worklist.len() + results.len() < MAX_BRANCHES {
                worklist.push(combined);
            }
        }
    }

    results
}

fn split_first_tera_if(source: &str) -> Option<(&str, Vec<&str>, bool, &str)> {
    let mut cursor = 0usize;

    while let Some(if_rel) = source.get(cursor..).and_then(|s| s.find("{%")) {
        let tag_start = cursor + if_rel;
        let tag_end_rel = source.get(tag_start + 2..)?.find("%}")?;
        let tag_raw = source.get(tag_start + 2..tag_start + 2 + tag_end_rel)?;
        let tag_body = normalize_tera_tag_body(tag_raw);
        let after_tag = tag_start + 2 + tag_end_rel + 2;

        // Which turn of a loop it is follows from the loop, and is not a case of
        // its own: a comma after every item is no answer that anybody gets.
        let is_about_turn = tag_body.contains("loop.");
        if tag_body.starts_with("if ") && !is_about_turn {
            let prefix = source.get(..tag_start).unwrap_or("");
            let mut segs: Vec<&str> = Vec::new();
            let mut has_else = false;
            let mut depth = 1usize;
            let mut scan = after_tag;
            let mut seg_start = after_tag;

            while let Some(next_rel) = source.get(scan..).and_then(|s| s.find("{%")) {
                let ns = scan + next_rel;
                let ne_rel = source.get(ns + 2..)?.find("%}")?;
                let inner_raw = source.get(ns + 2..ns + 2 + ne_rel)?;
                let inner = normalize_tera_tag_body(inner_raw);
                let next_after = ns + 2 + ne_rel + 2;

                if inner.starts_with("if ") {
                    depth += 1;
                } else if inner == "endif" {
                    depth -= 1;
                    if depth == 0 {
                        segs.push(source.get(seg_start..ns).unwrap_or(""));
                        let suffix = source.get(next_after..).unwrap_or("");
                        return Some((prefix, segs, has_else, suffix));
                    }
                } else if depth == 1 && (inner == "else" || inner.starts_with("elif ")) {
                    if inner == "else" {
                        has_else = true;
                    }
                    segs.push(source.get(seg_start..ns).unwrap_or(""));
                    seg_start = next_after;
                }
                scan = next_after;
            }
            return None;
        }
        cursor = after_tag;
    }

    None
}
