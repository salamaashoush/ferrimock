//! Whether every request an API description allows reaches a mock.

use std::collections::BTreeSet;
use std::sync::Arc;

use ferrimock::engine::MockRegistry;
use ferrimock::graphql::introspection::ParsedSchema;
use ferrimock::mcp::manifest::McpManifest;
use ferrimock::spec::infer::openapi::document::{
    Operation, OperationTable, ParamIn, Parameter, SchemaRef,
};
use ferrimock::spec::validate::ValidationDirection;
use ferrimock::types::{
    GraphQLOperationType, MockDefinition, UrlPattern, compile_uri_template_regex,
};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use super::diff::media_essence;
use super::expr::{AdditionalExpr, SchemaExpr, all_of, not};
use super::subtype::generate_witness;
use super::wire::{
    PathLanguage, parameter_schema, path_language, sample_text, server_bases, text_bounds,
};
use super::{ContractProofOutput, unchecked, violated};
use crate::evidence::Proof;
use crate::lattice::{LowerResult, RequestDomain, run_witness_against_mocks};
use crate::sfa::{OptionSfa, RegAst, Sfa};
use crate::verdict::{
    CheckCategory, CheckConfig, ConcreteRequest, Counterexample, DiagnosticSeverity,
};

const MAX_BODY_SAMPLES: usize = 24;

/// Check that every operation, tool, resource, prompt and root field of the
/// attached descriptions is answered by some permanently enabled mock.
#[must_use]
pub fn check_api_surface_completeness(
    registry: &MockRegistry,
    openapi_tables: &[Arc<OperationTable>],
    mcp_manifests: &[Arc<McpManifest>],
    graphql_schemas: &[Arc<ParsedSchema>],
    config: &CheckConfig,
) -> ContractProofOutput {
    let mocks = Mocks::new(&registry.get_enabled_mocks(), config.max_states);
    let mut output = ContractProofOutput::default();
    for table in openapi_tables {
        for op in &table.operations {
            OperationCoverage {
                table,
                op,
                mocks: &mocks,
                max_states: config.max_states,
            }
            .check(&mut output);
        }
    }
    for manifest in mcp_manifests {
        check_mcp(manifest, &mocks, config.max_states, &mut output);
    }
    for schema in graphql_schemas {
        check_graphql(schema, &mocks, &mut output);
    }
    output
}

struct Candidate {
    mock: Arc<MockDefinition>,
    /// `None` when the matcher could not be modelled exactly.
    domain: Option<Box<RequestDomain>>,
}

struct Mocks {
    /// Mocks that keep answering however often they matched.
    permanent: Vec<Arc<MockDefinition>>,
    candidates: Vec<Candidate>,
}

impl Mocks {
    fn new(all: &[Arc<MockDefinition>], max_states: usize) -> Self {
        let permanent: Vec<Arc<MockDefinition>> = all
            .iter()
            .filter(|m| m.effective_times().is_none())
            .cloned()
            .collect();
        let candidates = permanent
            .iter()
            .filter_map(|mock| {
                let domain = match RequestDomain::from_mock(mock, max_states) {
                    LowerResult::Domain(domain) => Some(domain),
                    LowerResult::Unsat(_) => return None,
                    LowerResult::Unchecked(_) => None,
                };
                Some(Candidate {
                    mock: Arc::clone(mock),
                    domain,
                })
            })
            .collect();
        Self {
            permanent,
            candidates,
        }
    }

    fn answers(&self, request: &ConcreteRequest) -> bool {
        run_witness_against_mocks(&self.permanent, request).is_some()
    }
}

fn is_protocol_gated(mock: &MockDefinition) -> bool {
    mock.request.mcp_matcher.is_some()
        || mock.request.ai_matcher.is_some()
        || mock.request.graphql_matcher.is_some()
}

fn handler_assumption(proof: Proof, mocks: &[&Arc<MockDefinition>]) -> Proof {
    let handlers: Vec<&str> = mocks
        .iter()
        .filter(|m| m.response.body.may_decline())
        .map(|m| m.id.as_str())
        .collect();
    if handlers.is_empty() {
        proof
    } else {
        proof.assuming(format!(
            "handlers [{}] answer instead of falling through",
            handlers.join(", ")
        ))
    }
}

/// Where requests are sent: a host some mock is pinned to, or any host.
struct Target<'a> {
    pinned: Option<&'a Candidate>,
    host: Option<String>,
    base: String,
}

impl Target<'_> {
    fn reaches(&self, mock: &MockDefinition) -> bool {
        mock.request.host.is_none()
            || self.pinned.is_some_and(|pin| {
                format!("{:?}", pin.mock.request.host) == format!("{:?}", mock.request.host)
            })
    }

    fn address(&self, mut request: ConcreteRequest) -> ConcreteRequest {
        request.host.clone_from(&self.host);
        let scheme = self.pinned.and_then(|pin| {
            pin.domain
                .as_ref()?
                .schemes
                .as_ref()?
                .iter()
                .next()
                .cloned()
        });
        match scheme {
            Some(scheme) => request.with_scheme(&scheme),
            None => request,
        }
    }
}

struct OperationCoverage<'a> {
    table: &'a OperationTable,
    op: &'a Operation,
    mocks: &'a Mocks,
    max_states: usize,
}

struct Gap {
    paths: PathLanguage,
    uncovered: Sfa,
    covering: usize,
}

impl OperationCoverage<'_> {
    fn check(&self, output: &mut ContractProofOutput) {
        let mut best: Option<(Target<'_>, Gap)> = None;
        let mut failure = None;
        for target in self.targets() {
            match self.gap(&target) {
                Ok((gap, covering)) => {
                    if let Some(proof) = self.proof(&target, &gap, &covering) {
                        output.proofs.push(proof);
                        return;
                    }
                    if best
                        .as_ref()
                        .is_none_or(|(_, known)| gap.covering > known.covering)
                    {
                        best = Some((target, gap));
                    }
                }
                Err(reason) => failure = Some(reason),
            }
        }
        let Some((target, gap)) = best else {
            let reason = failure.map_or_else(String::new, |r| r.to_string());
            output.findings.push(self.unchecked(format!(
                "the request paths of `{}` could not be modelled: {reason}",
                self.op.id
            )));
            return;
        };
        self.look_for_uncovered(&target, &gap, output);
    }

    fn unchecked(&self, message: String) -> crate::verdict::CheckFinding {
        unchecked(
            "U006",
            "unchecked-openapi-operation",
            format!("{} {}", self.op.method, self.op.path),
            message,
        )
    }

    fn targets(&self) -> Vec<Target<'_>> {
        let mut bases = server_bases(self.table);
        let suffix = format!("#{}", self.op.id);
        for candidate in &self.mocks.candidates {
            if candidate.mock.id.ends_with(&suffix)
                && candidate.mock.response.body.is_handler()
                && let Some(base) = self.mounted_base(candidate)
                && !bases.contains(&base)
            {
                bases.push(base);
            }
        }
        let mut pins: Vec<Option<&Candidate>> = vec![None];
        let mut seen = BTreeSet::new();
        for candidate in &self.mocks.candidates {
            if candidate.mock.request.host.is_some()
                && seen.insert(format!("{:?}", candidate.mock.request.host))
            {
                pins.push(Some(candidate));
            }
        }
        let mut targets = Vec::new();
        for base in bases {
            for pinned in &pins {
                let host =
                    pinned.and_then(|pin| pin.domain.as_ref()?.host.as_ref()?.shortest_witness());
                if pinned.is_some() && host.is_none() {
                    continue;
                }
                targets.push(Target {
                    pinned: *pinned,
                    host,
                    base: base.clone(),
                });
            }
        }
        targets
    }

    /// The prefix a `serve: rest` mount put in front of this operation's path.
    fn mounted_base(&self, candidate: &Candidate) -> Option<String> {
        let path = candidate.domain.as_ref()?.path.shortest_witness()?;
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let prefix = parts.len().checked_sub(self.op.segments.len())?;
        let mut base = String::new();
        for part in parts.get(..prefix)? {
            base.push('/');
            base.push_str(part);
        }
        Some(base)
    }

    /// Paths no mock is known to answer for every request on them.
    fn gap(
        &self,
        target: &Target<'_>,
    ) -> Result<(Gap, Vec<&Arc<MockDefinition>>), crate::verdict::UncheckedReason> {
        let paths = path_language(self.op, self.table, &target.base, self.max_states)?;
        let mut covered = Sfa::empty();
        let mut covering = Vec::new();
        for candidate in &self.mocks.candidates {
            let Some(domain) = &candidate.domain else {
                continue;
            };
            if !target.reaches(&candidate.mock)
                || !domain.methods.contains(&self.op.method)
                || !self.admits_every_request(&candidate.mock, domain)
            {
                continue;
            }
            if let Ok(union) = covered.union(&domain.path, self.max_states) {
                covered = union;
                covering.push(&candidate.mock);
            }
        }
        let uncovered = paths.outer.difference(&covered, self.max_states)?;
        let touched = self
            .mocks
            .candidates
            .iter()
            .filter(|c| target.reaches(&c.mock))
            .filter_map(|c| c.domain.as_ref())
            .filter(|d| {
                d.methods.contains(&self.op.method)
                    && d.path
                        .intersect(&paths.outer, self.max_states)
                        .is_ok_and(|both| !both.is_empty())
            })
            .count();
        Ok((
            Gap {
                paths,
                uncovered,
                covering: touched,
            },
            covering,
        ))
    }

    /// Whether the constraints other than method, host and path hold for every
    /// request the operation allows.
    fn admits_every_request(&self, mock: &MockDefinition, domain: &RequestDomain) -> bool {
        if domain.exact_embedded_query.is_some()
            || domain.exact_embedded_queries.is_some()
            || mock.request.body_matcher.is_some()
            || is_protocol_gated(mock)
        {
            return false;
        }
        let admits = |location: ParamIn, name: &str, gate: &OptionSfa| {
            let declared = self.op.parameters.iter().find(|p| {
                p.location == location
                    && (p.name == name
                        || (location == ParamIn::Header && p.name.eq_ignore_ascii_case(name)))
            });
            let Some(param) = declared else {
                // An undeclared parameter may still be sent, so only a gate
                // that lets everything through is implied.
                return gate.allows_absent && gate.present_lang == Sfa::all_utf8();
            };
            (param.required || gate.allows_absent)
                && text_bounds(&parameter_schema(param, &self.table.schemas))
                    .outer_sfa(self.max_states)
                    .is_subset_of(&gate.present_lang, self.max_states)
                    .unwrap_or(false)
        };
        domain
            .query
            .iter()
            .all(|(name, gate)| admits(ParamIn::Query, name, gate))
            && domain
                .headers
                .iter()
                .all(|(name, gate)| admits(ParamIn::Header, name, gate))
    }

    fn proof(
        &self,
        target: &Target<'_>,
        gap: &Gap,
        covering: &[&Arc<MockDefinition>],
    ) -> Option<Proof> {
        let certificate = gap.uncovered.emptiness_certificate()?;
        let mut proof = Proof::by_empty_languages(
            CheckCategory::Contract,
            format!("{} {}", self.op.method, self.op.path),
            "every request of the operation matches a mock with an unlimited match budget",
            &[(&gap.uncovered, &certificate)],
        )?
        .assuming("numbers and booleans in the path or query are sent in canonical decimal form")
        .assuming("path parameters are not empty");
        if let Some(host) = &target.host {
            proof = proof.assuming(format!("requests are sent to `{host}`"));
        }
        if !target.base.is_empty() {
            proof = proof.assuming(format!("the API is mounted under `{}`", target.base));
        }
        Some(handler_assumption(proof, covering))
    }

    fn look_for_uncovered(&self, target: &Target<'_>, gap: &Gap, output: &mut ContractProofOutput) {
        let certain = gap.uncovered.intersect(&gap.paths.inner, self.max_states);
        let Some(path) = certain.ok().and_then(|paths| paths.shortest_witness()) else {
            output.findings.push(self.unchecked(format!(
                "coverage of `{}` is undecided: the paths that may be missed are not certainly valid for its path parameters",
                self.op.id
            )));
            return;
        };
        let Some(base_request) = self.request(target, &path) else {
            output.findings.push(self.unchecked(format!(
                "coverage of `{}` is undecided: no valid value could be produced for its required parameters",
                self.op.id
            )));
            return;
        };

        let samples = self.body_samples();
        let mut reported = false;
        let mut tried = 0usize;
        for sample in &samples.bodies {
            let mut request = base_request.clone();
            if let Some((media, body)) = &sample.body {
                request
                    .headers
                    .push(("content-type".to_string(), media.clone()));
                request.body = Some(body.to_string());
            }
            tried += 1;
            if self.mocks.answers(&request) || (reported && !sample.is_branch) {
                continue;
            }
            reported = true;
            output.findings.push(self.uncovered(&path, sample, request));
        }
        if reported {
            return;
        }
        let gated: Vec<&str> = self
            .mocks
            .candidates
            .iter()
            .filter(|c| {
                target.reaches(&c.mock)
                    && (c.mock.request.methods.is_empty()
                        || c.mock.request.methods.contains(&self.op.method))
                    && c.domain.as_ref().is_none_or(|d| d.path.accepts(&path))
            })
            .map(|c| c.mock.id.as_str())
            .collect();
        output.findings.push(self.unchecked(if samples.complete {
            format!(
                "coverage of `{}` is undecided: {tried} sampled request(s) matched, but mocks [{}] have conditions the operation does not guarantee",
                self.op.id,
                gated.join(", ")
            )
        } else {
            format!(
                "coverage of `{}` is undecided: no valid request body could be produced to test mocks [{}]",
                self.op.id,
                gated.join(", ")
            )
        }));
    }

    fn uncovered(
        &self,
        path: &str,
        sample: &BodySample,
        request: ConcreteRequest,
    ) -> crate::verdict::CheckFinding {
        let operation = format!("{} {}", self.op.method, self.op.path);
        let (subject, message, summary) = match &sample.label {
            Some(label) => (
                format!("{operation} [{label}]"),
                format!(
                    "OpenAPI operation `{}` accepts request body `{label}`, and no permanent mock matches it",
                    self.op.id
                ),
                format!("request body `{label}` of `{}` is uncovered", self.op.id),
            ),
            None => (
                operation.clone(),
                format!(
                    "OpenAPI operation `{}` ({operation}) is not completely covered: no permanent mock matches a valid request to `{path}`",
                    self.op.id
                ),
                format!(
                    "`{path}` is a valid request of `{}` that no mock answers",
                    self.op.id
                ),
            ),
        };
        let counterexample = Counterexample::single(
            summary,
            request,
            Some(format!("a permanent mock covering `{}`", self.op.id)),
            Some("no permanent mock matched this request".to_string()),
            true,
        );
        let mut finding = violated(
            "V010",
            "api-surface-incomplete",
            DiagnosticSeverity::Warning,
            subject,
            message,
        );
        finding.fix_hint = Some(format!(
            "Add or widen a permanent mock for `{operation}` so its conditions hold for every valid request."
        ));
        finding.counterexample = Some(counterexample);
        finding
    }

    /// A request to `path` carrying a valid value for every required parameter.
    fn request(&self, target: &Target<'_>, path: &str) -> Option<ConcreteRequest> {
        let required = |location: ParamIn| {
            self.op
                .parameters
                .iter()
                .filter(move |p| p.required && p.location == location)
        };
        let value = |p: &Parameter| sample_text(p, &self.table.schemas, self.max_states);
        let mut query = Vec::new();
        for param in required(ParamIn::Query) {
            query.push(format!(
                "{}={}",
                urlencoding::encode(&param.name),
                urlencoding::encode(&value(param)?)
            ));
        }
        let url = if query.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{}", query.join("&"))
        };
        let mut request = ConcreteRequest::new(self.op.method.as_str(), url);
        for param in required(ParamIn::Header) {
            request
                .headers
                .push((param.name.to_string(), value(param)?));
        }
        let mut cookies = Vec::new();
        for param in required(ParamIn::Cookie) {
            cookies.push(format!("{}={}", param.name, value(param)?));
        }
        if !cookies.is_empty() {
            request
                .headers
                .push(("cookie".to_string(), cookies.join("; ")));
        }
        Some(target.address(request))
    }

    fn body_samples(&self) -> BodySamples {
        let none = BodySamples {
            bodies: vec![BodySample::default()],
            complete: true,
        };
        let content = &self.op.request_content_types;
        let json = content
            .iter()
            .find(|entry| media_essence(&entry.media_type).contains("json"));
        let Some(entry) = json else {
            return BodySamples {
                complete: !self.op.request_body_required,
                bodies: if self.op.request_body_required {
                    Vec::new()
                } else {
                    none.bodies
                },
            };
        };
        let media = media_essence(&entry.media_type).replace('*', "json");
        let schema = entry
            .schema
            .as_ref()
            .map_or(SchemaExpr::Top, |s| self.lower(s));
        let mut bodies = Vec::new();
        for (label, branch) in self.branches(entry.schema.as_ref()) {
            let conjunction = all_of(vec![schema.clone(), branch]);
            if let Ok(Some(body)) = generate_witness(&conjunction, self.max_states) {
                bodies.push(BodySample {
                    label: Some(label),
                    is_branch: true,
                    body: Some((media.clone(), body)),
                });
            }
        }
        for body in distinct_witnesses(&schema, self.max_states) {
            bodies.push(BodySample {
                label: (!bodies.is_empty()).then(|| body.to_string()),
                is_branch: false,
                body: Some((media.clone(), body)),
            });
        }
        if let Some(plain) = bodies.iter_mut().find(|b| !b.is_branch) {
            plain.label = None;
        }
        let complete = !bodies.is_empty();
        if !self.op.request_body_required {
            bodies.push(BodySample::default());
        }
        BodySamples { bodies, complete }
    }

    fn lower(&self, schema: &SchemaRef) -> SchemaExpr {
        SchemaExpr::lower_schema_ref(schema, &self.table.schemas, ValidationDirection::Request)
    }

    fn branches(&self, schema: Option<&SchemaRef>) -> Vec<(String, SchemaExpr)> {
        let Some(node) = schema.and_then(|s| self.table.schemas.effective(s)) else {
            return Vec::new();
        };
        let Some(rules) = &node.validation else {
            return Vec::new();
        };
        let branches = if rules.one_of.is_empty() {
            &rules.any_of
        } else {
            &rules.one_of
        };
        branches
            .iter()
            .enumerate()
            .map(|(index, branch)| {
                let label = branch
                    .name()
                    .map_or_else(|| format!("variant #{index}"), ToString::to_string);
                (label, self.lower(branch))
            })
            .collect()
    }
}

#[derive(Default)]
struct BodySample {
    /// Which part of the body space this stands for, when there is more than one.
    label: Option<String>,
    is_branch: bool,
    body: Option<(String, JsonValue)>,
}

struct BodySamples {
    bodies: Vec<BodySample>,
    /// Whether a body could be produced for everything that needs one.
    complete: bool,
}

/// A value satisfying `schema`, then values that differ from it in each of its
/// members in turn, which is what a mock pinned to one literal misses.
fn distinct_witnesses(schema: &SchemaExpr, max_states: usize) -> Vec<JsonValue> {
    let Ok(Some(first)) = generate_witness(schema, max_states) else {
        return Vec::new();
    };
    let differs = |value: &JsonValue| not(SchemaExpr::Const(value.clone()));
    let mut wanted = vec![differs(&first)];
    if let JsonValue::Object(object) = &first {
        wanted.extend(object.iter().map(|(key, value)| SchemaExpr::Object {
            required: [key.clone()].into(),
            properties: [(key.clone(), differs(value))].into(),
            additional: AdditionalExpr::AllowAll,
            min_props: None,
            max_props: None,
        }));
    }
    let mut out = vec![first];
    for difference in wanted.into_iter().take(MAX_BODY_SAMPLES) {
        let conjunction = all_of(vec![schema.clone(), difference]);
        if let Ok(Some(witness)) = generate_witness(&conjunction, max_states)
            && !out.contains(&witness)
        {
            out.push(witness);
        }
    }
    out
}

/// Whether a mock's conditions outside its protocol matcher hold for every
/// protocol request sent to `path`.
fn admits_protocol_requests(candidate: &Candidate, path: &str) -> bool {
    let Some(domain) = &candidate.domain else {
        return false;
    };
    let open = |gate: &OptionSfa| gate.allows_absent && gate.present_lang == Sfa::all_utf8();
    domain.path.accepts(path)
        && domain.exact_embedded_query.is_none()
        && domain.exact_embedded_queries.is_none()
        && domain.query.values().all(open)
        && domain.headers.values().all(open)
        && candidate.mock.request.body_matcher.is_none()
        && candidate.mock.request.ai_matcher.is_none()
}

fn endpoint_path(
    mocks: &Mocks,
    is_endpoint: impl Fn(&MockDefinition) -> bool,
    default: &str,
) -> (String, Option<String>) {
    mocks
        .candidates
        .iter()
        .filter(|c| is_endpoint(&c.mock))
        .find_map(|c| {
            let path = match c.mock.request.url_patterns.first()? {
                UrlPattern::Exact(s) | UrlPattern::Prefix(s) => s.clone(),
                _ => c.domain.as_ref()?.path.shortest_witness()?,
            };
            let host = c
                .domain
                .as_ref()
                .and_then(|d| d.host.as_ref()?.shortest_witness());
            Some((path, host))
        })
        .unwrap_or_else(|| (default.to_string(), None))
}

fn post_json(path: &str, host: Option<&String>, body: &JsonValue) -> ConcreteRequest {
    let mut request = ConcreteRequest::new("POST", path);
    request.host = host.cloned();
    request
        .headers
        .push(("content-type".to_string(), "application/json".to_string()));
    request.body = Some(body.to_string());
    request
}

struct McpSurface<'a> {
    mocks: &'a Mocks,
    path: String,
    host: Option<String>,
}

/// One tool, resource, resource template or prompt.
struct McpItem {
    kind: &'static str,
    method: &'static str,
    name: String,
    fix_field: &'static str,
}

impl McpSurface<'_> {
    fn call(&self, item: &McpItem, params: &JsonValue) -> ConcreteRequest {
        post_json(
            &self.path,
            self.host.as_ref(),
            &json!({ "jsonrpc": "2.0", "id": 1, "method": item.method, "params": params }),
        )
    }

    /// Mocks whose MCP matcher accepts every call of `item` once `arguments`
    /// are as given (`None`: whatever they are).
    fn covering(
        &self,
        item: &McpItem,
        arguments: Option<(&str, &JsonValue)>,
    ) -> Vec<&Arc<MockDefinition>> {
        self.mocks
            .candidates
            .iter()
            .filter(|c| admits_protocol_requests(c, &self.path))
            .filter(|c| c.mock.request.graphql_matcher.is_none())
            .filter(|c| {
                c.domain
                    .as_ref()
                    .is_some_and(|d| d.methods.contains(&http::Method::POST))
            })
            .filter(|c| {
                let Some(matcher) = &c.mock.request.mcp_matcher else {
                    return true;
                };
                if matcher.match_any {
                    return true;
                }
                let own = match item.method {
                    "tools/call" => &matcher.tool,
                    "prompts/get" => &matcher.prompt,
                    _ => &matcher.resource,
                };
                let named = [&matcher.tool, &matcher.prompt, &matcher.resource]
                    .iter()
                    .filter(|p| p.is_some())
                    .count();
                let arguments_open = match arguments {
                    None => matcher.arguments.is_empty(),
                    Some((name, value)) => {
                        matcher.arguments.is_empty()
                            || (matcher.arguments.len() == 1
                                && matcher.arguments.get(name) == Some(value)
                                && !value.as_str().is_some_and(|s| s.starts_with('~')))
                    }
                };
                matcher
                    .method
                    .as_ref()
                    .is_none_or(|m| m.matches(item.method))
                    && named == usize::from(own.is_some())
                    && own.as_ref().is_none_or(|p| p.matches(&item.name))
                    && arguments_open
                    && matcher.params.is_empty()
            })
            .map(|c| &c.mock)
            .collect()
    }

    fn assume_host(&self, proof: Proof) -> Proof {
        match &self.host {
            Some(host) => proof.assuming(format!("requests are sent to `{host}`")),
            None => proof,
        }
    }

    fn check(
        &self,
        item: &McpItem,
        samples: &[(String, JsonValue)],
        choices: Option<(&str, &[JsonValue])>,
        output: &mut ContractProofOutput,
    ) {
        let subject = format!("mcp:{}:{}", item.kind, item.name);
        let mut missed = false;
        for (label, params) in samples {
            let request = self.call(item, params);
            if self.mocks.answers(&request) {
                continue;
            }
            missed = true;
            let suffix = if label.is_empty() {
                String::new()
            } else {
                format!("[{label}]")
            };
            let mut finding = violated(
                "V010",
                "api-surface-incomplete",
                DiagnosticSeverity::Warning,
                format!("{subject}{suffix}"),
                format!(
                    "MCP {} `{}` {suffix} is not covered by any permanent mock",
                    item.kind, item.name
                ),
            );
            finding.fix_hint = Some(format!(
                "Add a permanent mock with `match.mcp.{}: \"{}\"`.",
                item.fix_field, item.name
            ));
            finding.counterexample = Some(Counterexample::single(
                format!(
                    "MCP {} `{}` has no matching mock on `{}`",
                    item.kind, item.name, self.path
                ),
                request,
                Some(format!("a permanent mock matching `{}`", item.name)),
                Some(format!(
                    "no permanent mock matched this {} request",
                    item.method
                )),
                true,
            ));
            output.findings.push(finding);
        }
        if missed {
            return;
        }
        let claim = "every call matches a mock with an unlimited match budget";
        let covering = self.covering(item, None);
        let proof = if covering.is_empty() {
            choices.and_then(|(name, values)| {
                Proof::by_exhaustion(CheckCategory::Contract, &subject, claim, values, |value| {
                    !self.covering(item, Some((name, value))).is_empty()
                })
                .map(|p| p.assuming(format!("`{name}` is one of its declared enum values")))
            })
        } else {
            Proof::by_derivation(
                CheckCategory::Contract,
                &subject,
                claim,
                vec![
                    "a covering mock constrains nothing but the endpoint, the JSON-RPC method and the name"
                        .to_string(),
                    "its method and name patterns match this item".to_string(),
                ],
            )
            .map(|p| handler_assumption(p, &covering))
        };
        match proof {
            Some(proof) => output.proofs.push(self.assume_host(proof)),
            None => output.findings.push(unchecked(
                "U010",
                "unchecked-coverage",
                subject,
                format!(
                    "coverage of MCP {} `{}` is undecided: {} sampled call(s) matched, but only mocks with further conditions",
                    item.kind,
                    item.name,
                    samples.len()
                ),
            )),
        }
    }
}

fn check_mcp(
    manifest: &McpManifest,
    mocks: &Mocks,
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    let (path, host) = endpoint_path(mocks, |m| m.request.mcp_matcher.is_some(), "/mcp");
    let surface = McpSurface { mocks, path, host };

    for tool in &manifest.tools {
        let schema = SchemaExpr::lower_json_schema(&tool.input_schema);
        let item = McpItem {
            kind: "tool",
            method: "tools/call",
            name: tool.name.clone(),
            fix_field: "tool",
        };
        let mut samples = Vec::new();
        let mut choices = None;
        let properties = tool
            .input_schema
            .get("properties")
            .and_then(JsonValue::as_object);
        for (name, property) in properties.into_iter().flatten() {
            let Some(values) = property.get("enum").and_then(JsonValue::as_array) else {
                continue;
            };
            let required = matches!(&schema, SchemaExpr::AllOf(parts) if parts.iter().any(|p| {
                matches!(p, SchemaExpr::Object { required, .. } if required.contains(name))
            }));
            if required {
                choices = Some((name.as_str(), values.as_slice()));
            }
            for value in values {
                let pinned = SchemaExpr::Object {
                    required: [name.clone()].into(),
                    properties: [(name.clone(), SchemaExpr::Const(value.clone()))].into(),
                    additional: AdditionalExpr::AllowAll,
                    min_props: None,
                    max_props: None,
                };
                if let Ok(Some(arguments)) =
                    generate_witness(&all_of(vec![schema.clone(), pinned]), max_states)
                {
                    samples.push((format!("{name}={value}"), arguments));
                }
            }
        }
        for arguments in distinct_witnesses(&schema, max_states) {
            if !samples.iter().any(|(_, known)| *known == arguments) {
                let label = if samples.is_empty() {
                    String::new()
                } else {
                    arguments.to_string()
                };
                samples.push((label, arguments));
            }
        }
        if samples.is_empty() {
            output.findings.push(unchecked(
                "U010",
                "unchecked-coverage",
                format!("mcp:tool:{}", tool.name),
                format!(
                    "coverage of MCP tool `{}` is undecided: no valid arguments could be produced from its inputSchema",
                    tool.name
                ),
            ));
            continue;
        }
        let calls: Vec<(String, JsonValue)> = samples
            .into_iter()
            .map(|(label, arguments)| (label, json!({ "name": tool.name, "arguments": arguments })))
            .collect();
        surface.check(&item, &calls, choices, output);
    }

    for resource in &manifest.resources {
        let item = McpItem {
            kind: "resource",
            method: "resources/read",
            name: resource.uri.clone(),
            fix_field: "resource",
        };
        let sample = (String::new(), json!({ "uri": resource.uri }));
        surface.check(&item, &[sample], None, output);
    }

    for template in &manifest.resource_templates {
        check_resource_template(&surface, &template.uri_template, max_states, output);
    }

    for prompt in &manifest.prompts {
        let item = McpItem {
            kind: "prompt",
            method: "prompts/get",
            name: prompt.name.clone(),
            fix_field: "prompt",
        };
        let samples: Vec<(String, JsonValue)> = ["sample", "another value"]
            .into_iter()
            .map(|value| {
                let arguments: JsonMap<String, JsonValue> = prompt
                    .arguments
                    .iter()
                    .filter(|argument| argument.required)
                    .map(|argument| (argument.name.clone(), value.into()))
                    .collect();
                let label = if value == "sample" { "" } else { value };
                (
                    label.to_string(),
                    json!({ "name": prompt.name, "arguments": arguments }),
                )
            })
            .collect();
        surface.check(&item, &samples, None, output);
    }
}

fn check_resource_template(
    surface: &McpSurface<'_>,
    template: &str,
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    let subject = format!("mcp:resource_template:{template}");
    let language = compile_uri_template_regex(template)
        .ok()
        .and_then(|regex| Sfa::from_regex(regex.as_str(), max_states).ok());
    let Some(language) = language else {
        output.findings.push(unchecked(
            "U010",
            "unchecked-coverage",
            subject,
            format!(
                "MCP resource template `{template}` could not be modelled as a language of URIs"
            ),
        ));
        return;
    };
    let mut covered = Sfa::empty();
    let mut covering = Vec::new();
    for candidate in &surface.mocks.candidates {
        let matcher = candidate.mock.request.mcp_matcher.as_ref();
        let open = matcher.is_none_or(|m| {
            m.match_any
                || (m.tool.is_none()
                    && m.prompt.is_none()
                    && m.arguments.is_empty()
                    && m.params.is_empty()
                    && m.method
                        .as_ref()
                        .is_none_or(|p| p.matches("resources/read")))
        });
        if !open
            || candidate.mock.request.graphql_matcher.is_some()
            || !admits_protocol_requests(candidate, &surface.path)
        {
            continue;
        }
        let uris = match matcher
            .filter(|m| !m.match_any)
            .and_then(|m| m.resource.as_ref())
        {
            Some(pattern) => Sfa::from_mcp_pattern(pattern, max_states),
            None => Ok(Sfa::all_utf8()),
        };
        if let Ok(union) = uris.and_then(|uris| covered.union(&uris, max_states)) {
            covered = union;
            covering.push(&candidate.mock);
        }
    }
    let Ok(gap) = language.difference(&covered, max_states) else {
        output.findings.push(unchecked(
            "U010",
            "unchecked-coverage",
            subject,
            format!("coverage of MCP resource template `{template}` exceeded the state limit"),
        ));
        return;
    };
    if let Some(certificate) = gap.emptiness_certificate() {
        output.proofs.extend(
            Proof::by_empty_languages(
                CheckCategory::Contract,
                &subject,
                "every URI of the template matches a mock with an unlimited match budget",
                &[(&gap, &certificate)],
            )
            .map(|p| surface.assume_host(handler_assumption(p, &covering))),
        );
        return;
    }
    let plain = Sfa::compile(
        &RegAst::Repeat {
            inner: Box::new(RegAst::CharSet(crate::sfa::ByteSet::range(0x21, 0x7E))),
            min: 1,
            max: None,
        },
        max_states,
    );
    let sample = plain
        .and_then(|plain| gap.intersect(&plain, max_states))
        .ok()
        .and_then(|gap| gap.shortest_witness());
    let Some(uri) = sample else {
        output.findings.push(unchecked(
            "U010",
            "unchecked-coverage",
            subject,
            format!("only unusual URIs of MCP resource template `{template}` are uncovered"),
        ));
        return;
    };
    let item = McpItem {
        kind: "resource_template",
        method: "resources/read",
        name: template.to_string(),
        fix_field: "resource",
    };
    let params = json!({ "uri": uri });
    surface.check(&item, &[(String::new(), params)], None, output);
}

fn check_graphql(schema: &ParsedSchema, mocks: &Mocks, output: &mut ContractProofOutput) {
    let (path, host) = endpoint_path(mocks, |m| m.request.graphql_matcher.is_some(), "/graphql");
    let roots = [
        ("query", GraphQLOperationType::Query, &schema.query_type),
        (
            "mutation",
            GraphQLOperationType::Mutation,
            &schema.mutation_type,
        ),
        (
            "subscription",
            GraphQLOperationType::Subscription,
            &schema.subscription_type,
        ),
    ];
    for (keyword, kind, root) in roots {
        let Some((root, root_type)) = root
            .as_ref()
            .and_then(|name| Some((name, schema.types.get(name.as_str())?)))
        else {
            continue;
        };
        for field in root_type
            .fields
            .iter()
            .filter(|f| !f.name.starts_with("__"))
        {
            let name = field.name.as_str();
            let subject = format!("graphql:{root}.{name}");
            let body = json!({
                "query": format!("{keyword} {name} {{ {name} }}"),
                "operationName": name,
            });
            let request = post_json(&path, host.as_ref(), &body);
            if !mocks.answers(&request) {
                let mut finding = violated(
                    "V010",
                    "api-surface-incomplete",
                    DiagnosticSeverity::Warning,
                    subject,
                    format!(
                        "GraphQL {keyword} field `{root}.{name}` has no permanent matching mock"
                    ),
                );
                finding.fix_hint = Some(format!(
                    "Add a permanent mock with `match.graphql.{keyword}: \"{name}\"`."
                ));
                finding.counterexample = Some(Counterexample::single(
                    format!("GraphQL {keyword} field `{root}.{name}` is not covered by any mock"),
                    request,
                    Some(format!(
                        "a permanent mock matching GraphQL {keyword} `{name}`"
                    )),
                    Some("no permanent mock matched this GraphQL request".to_string()),
                    true,
                ));
                output.findings.push(finding);
                continue;
            }
            let covering: Vec<&Arc<MockDefinition>> = mocks
                .candidates
                .iter()
                .filter(|c| admits_protocol_requests(c, &path))
                .filter(|c| c.mock.request.mcp_matcher.is_none())
                .filter(|c| {
                    c.mock.request.graphql_matcher.as_ref().is_none_or(|m| {
                        m.variable_matchers.is_empty()
                            && m.introspection_matcher.is_none()
                            && m.operation_type.is_none_or(|t| t == kind)
                            && m.operation_name.as_ref().is_none_or(|n| n == name)
                            && m.operation_name_regex
                                .as_ref()
                                .is_none_or(|r| r.is_match(name))
                    })
                })
                .map(|c| &c.mock)
                .collect();
            if covering.is_empty() {
                output.findings.push(unchecked(
                    "U010",
                    "unchecked-coverage",
                    subject,
                    format!(
                        "coverage of GraphQL {keyword} field `{root}.{name}` is undecided: one sampled operation matched, but only mocks with further conditions"
                    ),
                ));
                continue;
            }
            output.proofs.extend(
                Proof::by_derivation(
                    CheckCategory::Contract,
                    subject,
                    "every operation selecting only this field matches a mock with an unlimited match budget",
                    vec![
                        "a covering mock constrains nothing but the endpoint, the operation type and its name"
                            .to_string(),
                        "its operation type and name match this field".to_string(),
                    ],
                )
                .map(|proof| {
                    let proof = handler_assumption(proof, &covering)
                        .assuming(format!("clients name the operation `{name}` after the field"));
                    match &host {
                        Some(host) => proof.assuming(format!("requests are sent to `{host}`")),
                        None => proof,
                    }
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::expr::evaluate;
    use super::*;

    #[test]
    fn distinct_witnesses_differ_and_satisfy() {
        let schema = SchemaExpr::lower_json_schema(&json!({
            "type": "object",
            "required": ["amount"],
            "properties": { "amount": { "type": "integer" } }
        }));
        let samples = distinct_witnesses(&schema, 4096);
        assert!(samples.len() > 1, "{samples:?}");
        assert!(samples.iter().all(|s| evaluate(&schema, s) == Some(true)));
    }
}
