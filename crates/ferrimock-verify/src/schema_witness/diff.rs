//! Breaking-change analysis between two versions of an OpenAPI document.

use std::collections::BTreeSet;

use ferrimock::spec::infer::openapi::document::{
    MediaTypeSpec, Operation, OperationTable, ParamIn, Parameter, ResponseSpec, SchemaBook,
    SchemaRef, Segment, StatusPattern, parse_openapi,
};
use ferrimock::spec::validate::ValidationDirection;
use serde_json::Value as JsonValue;

use super::expr::{SchemaExpr, evaluate};
use super::subtype::{SubtypeVerdict, decide_subtype};
use super::{ContractProofOutput, unchecked};
use crate::evidence::Proof;
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict,
};

/// Which part of an operation a change is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeLocation {
    Operation,
    Parameter,
    RequestBody,
    Response,
}

/// A breaking change between OpenAPI `v1` and `v2`, with a JSON value one
/// version accepts and the other rejects when the change is one of schema.
#[derive(Debug, Clone)]
pub struct BreakingChange {
    pub operation_id: String,
    pub method: String,
    pub path: String,
    pub direction: ValidationDirection,
    pub location: ChangeLocation,
    pub message: String,
    pub witness: Option<JsonValue>,
}

/// Part of an operation whose compatibility could not be decided.
#[derive(Debug, Clone)]
pub struct UncheckedChange {
    pub operation_id: String,
    pub method: String,
    pub path: String,
    /// What was being compared, such as ``parameter `limit` ``.
    pub part: String,
    pub reason: String,
}

/// Everything [`diff_openapi_breaking`] established.
#[derive(Debug, Clone, Default)]
pub struct OpenApiDiff {
    pub changes: Vec<BreakingChange>,
    pub unchecked: Vec<UncheckedChange>,
    /// One proof per operation with neither a breaking nor an undecided part.
    pub proofs: Vec<Proof>,
}

fn canonical_operation_path(op: &Operation) -> String {
    if op.segments.is_empty() {
        return "/".to_string();
    }
    let mut out = String::new();
    for seg in &op.segments {
        out.push('/');
        match seg {
            Segment::Literal(lit) => out.push_str(lit.as_str()),
            Segment::Param(_) => out.push_str("{}"),
        }
    }
    out
}

/// The parameter of `other` that `param` of `op` corresponds to: path
/// parameters by position, headers without regard to case.
fn counterpart<'a>(
    op: &Operation,
    param: &Parameter,
    other: &'a Operation,
) -> Option<&'a Parameter> {
    if param.location == ParamIn::Path
        && let Some(position) = op.path_params().position(|name| *name == param.name)
        && let Some(name) = other.path_params().nth(position)
    {
        return other
            .parameters
            .iter()
            .find(|p| p.location == ParamIn::Path && p.name == *name);
    }
    other.parameters.iter().find(|p| {
        p.location == param.location
            && if param.location == ParamIn::Header {
                p.name.eq_ignore_ascii_case(&param.name)
            } else {
                p.name == param.name
            }
    })
}

/// OpenAPI says header parameters with these names are ignored.
fn is_ignored_header(param: &Parameter) -> bool {
    param.location == ParamIn::Header
        && ["accept", "content-type", "authorization"]
            .iter()
            .any(|name| param.name.eq_ignore_ascii_case(name))
}

fn status_covered(op: &Operation, status: StatusPattern) -> bool {
    op.responses.iter().any(|r| r.status == status)
        || matches!(status, StatusPattern::Exact(code) if op.response_for_status(code).is_some())
}

pub(super) fn media_essence(media: &str) -> String {
    media
        .split(';')
        .next()
        .unwrap_or(media)
        .trim()
        .to_ascii_lowercase()
}

fn media_covers(range: &str, media: &str) -> bool {
    range == media
        || range == "*/*"
        || range
            .strip_suffix("/*")
            .zip(media.split_once('/'))
            .is_some_and(|(kind, (media_kind, _))| kind == media_kind)
}

/// The declared entry that applies to `media`, most specific first.
pub(super) fn find_media<'a>(
    content: &'a [MediaTypeSpec],
    media: &str,
) -> Option<&'a MediaTypeSpec> {
    content
        .iter()
        .filter(|entry| media_covers(&media_essence(&entry.media_type), media))
        .min_by_key(|entry| entry.media_type.matches('*').count())
}

/// Pairs of responses some status code selects in `v2` and in `v1`.
fn response_pairs<'a>(
    op1: &'a Operation,
    op2: &'a Operation,
) -> Vec<(&'a ResponseSpec, &'a ResponseSpec)> {
    let named: BTreeSet<u16> = op1
        .responses
        .iter()
        .chain(&op2.responses)
        .filter_map(|r| match r.status {
            StatusPattern::Exact(code) => Some(code),
            _ => None,
        })
        .collect();
    // Within a class every code nobody names behaves alike.
    let unnamed = (1u16..=5).filter_map(|class| {
        (class * 100..class * 100 + 100)
            .rev()
            .find(|code| !named.contains(code))
    });
    let mut pairs: Vec<(&ResponseSpec, &ResponseSpec)> = Vec::new();
    for code in named.iter().copied().chain(unnamed) {
        if let (Some(r1), Some(r2)) = (op1.response_for_status(code), op2.response_for_status(code))
            && !pairs
                .iter()
                .any(|(a, b)| std::ptr::eq(*a, r1) && std::ptr::eq(*b, r2))
        {
            pairs.push((r1, r2));
        }
    }
    pairs
}

struct OperationDiff<'a> {
    op: &'a Operation,
    old_book: &'a SchemaBook,
    new_book: &'a SchemaBook,
    max_states: usize,
    changes: Vec<BreakingChange>,
    unchecked: Vec<UncheckedChange>,
    rules: BTreeSet<String>,
}

impl OperationDiff<'_> {
    fn breaking(
        &mut self,
        location: ChangeLocation,
        message: impl Into<String>,
        witness: Option<JsonValue>,
    ) {
        self.changes.push(BreakingChange {
            operation_id: self.op.id.to_string(),
            method: self.op.method.as_str().to_string(),
            path: self.op.path.to_string(),
            direction: if location == ChangeLocation::Response {
                ValidationDirection::Response
            } else {
                ValidationDirection::Request
            },
            location,
            message: format!(
                "{} for `{} {}`",
                message.into(),
                self.op.method,
                self.op.path
            ),
            witness,
        });
    }

    fn undecided(&mut self, part: impl Into<String>, reason: impl Into<String>) {
        self.unchecked.push(UncheckedChange {
            operation_id: self.op.id.to_string(),
            method: self.op.method.as_str().to_string(),
            path: self.op.path.to_string(),
            part: part.into(),
            reason: reason.into(),
        });
    }

    /// Request data has to stay accepted; response data has to stay expected.
    fn compare_schemas(
        &mut self,
        old: Option<&SchemaRef>,
        new: Option<&SchemaRef>,
        location: ChangeLocation,
        part: &str,
        as_text: bool,
    ) {
        let direction = if location == ChangeLocation::Response {
            ValidationDirection::Response
        } else {
            ValidationDirection::Request
        };
        let lower = |schema: Option<&SchemaRef>, book: &SchemaBook| {
            schema.map_or(SchemaExpr::Top, |s| {
                SchemaExpr::lower_schema_ref(s, book, direction)
            })
        };
        let old = lower(old, self.old_book);
        let new = lower(new, self.new_book);
        let (sub, sup) = match direction {
            ValidationDirection::Request => (&old, &new),
            ValidationDirection::Response => (&new, &old),
        };
        match decide_subtype(sub, sup, self.max_states) {
            SubtypeVerdict::Proved { rules } => self.rules.extend(rules),
            SubtypeVerdict::Violated { witness } => {
                let spelled = match &witness {
                    JsonValue::Number(_) | JsonValue::Bool(_) if as_text => {
                        Some(JsonValue::String(witness.to_string()))
                    }
                    _ => None,
                };
                if spelled.is_some_and(|text| evaluate(sup, &text) != Some(false)) {
                    self.undecided(
                        part,
                        format!("`{witness}` has the wrong JSON type but is sent as text, which the other version may accept"),
                    );
                    return;
                }
                let message = match location {
                    ChangeLocation::Parameter => format!(
                        "breaking parameter narrowing on {part}: v1-valid value `{witness}` is rejected by v2"
                    ),
                    ChangeLocation::Response => format!(
                        "breaking response widening of {part}: v2-valid value `{witness}` is rejected by v1 clients"
                    ),
                    _ => format!(
                        "breaking request narrowing of {part}: v1-valid payload `{witness}` is rejected by v2"
                    ),
                };
                self.breaking(location, message, Some(witness));
            }
            SubtypeVerdict::Unchecked(reason) => self.undecided(part, reason.to_string()),
        }
    }

    fn parameters(&mut self, op1: &Operation, op2: &Operation) {
        for p2 in op2.parameters.iter().filter(|p| !is_ignored_header(p)) {
            let p1 = counterpart(op2, p2, op1);
            if p2.required && p1.is_none_or(|p| !p.required) {
                self.breaking(
                    ChangeLocation::Parameter,
                    format!("parameter `{}` became required in v2", p2.name),
                    None,
                );
            }
            if let Some(p1) = p1 {
                self.compare_schemas(
                    p1.schema.as_ref(),
                    p2.schema.as_ref(),
                    ChangeLocation::Parameter,
                    &format!("`{}`", p2.name),
                    true,
                );
            }
        }
        for p1 in op1.parameters.iter().filter(|p| !is_ignored_header(p)) {
            if counterpart(op1, p1, op2).is_none() {
                self.undecided(
                    format!("parameter `{}`", p1.name),
                    "v2 no longer declares it, and whether it ignores or rejects it is not stated",
                );
            }
        }
    }

    fn request_body(&mut self, op1: &Operation, op2: &Operation) {
        if op2.request_body_required && !op1.request_body_required {
            self.breaking(
                ChangeLocation::RequestBody,
                "request body became required in v2",
                None,
            );
        }
        for old in &op1.request_content_types {
            let media = media_essence(&old.media_type);
            match find_media(&op2.request_content_types, &media) {
                Some(new) => self.compare_schemas(
                    old.schema.as_ref(),
                    new.schema.as_ref(),
                    ChangeLocation::RequestBody,
                    &format!("the `{media}` request body"),
                    false,
                ),
                None => self.breaking(
                    ChangeLocation::RequestBody,
                    format!("request media type `{media}` is no longer accepted in v2"),
                    None,
                ),
            }
        }
    }

    fn responses(&mut self, op1: &Operation, op2: &Operation) {
        for r1 in &op1.responses {
            if !status_covered(op2, r1.status) {
                self.breaking(
                    ChangeLocation::Response,
                    format!("response status {:?} was removed in v2", r1.status),
                    None,
                );
            }
        }
        for r2 in &op2.responses {
            let has_default = op1
                .responses
                .iter()
                .any(|r| r.status == StatusPattern::Default);
            let expected = status_covered(op1, r2.status)
                || (has_default && r2.status != StatusPattern::Default);
            if !expected {
                self.breaking(
                    ChangeLocation::Response,
                    format!(
                        "response status {:?} was added in v2 (unexpected by v1 clients)",
                        r2.status
                    ),
                    None,
                );
            }
        }
        for (r1, r2) in response_pairs(op1, op2) {
            self.response(r1, r2);
        }
    }

    fn response(&mut self, r1: &ResponseSpec, r2: &ResponseSpec) {
        let status = r2.status;
        if r1.content.is_empty() && !r2.content.is_empty() {
            self.undecided(
                format!("response body (status {status:?})"),
                "v1 declares no content for it, so what its clients expect is not stated",
            );
        } else {
            for new in &r2.content {
                let media = media_essence(&new.media_type);
                match find_media(&r1.content, &media) {
                    Some(old) => self.compare_schemas(
                        old.schema.as_ref(),
                        new.schema.as_ref(),
                        ChangeLocation::Response,
                        &format!("the `{media}` body (status {status:?})"),
                        false,
                    ),
                    None => self.breaking(
                        ChangeLocation::Response,
                        format!(
                            "response media type `{media}` (status {status:?}) is new in v2 and unexpected by v1 clients"
                        ),
                        None,
                    ),
                }
            }
        }
        for old in &r1.content {
            let media = media_essence(&old.media_type);
            let still_offered = r2.content.iter().any(|new| {
                let new = media_essence(&new.media_type);
                media_covers(&new, &media) || media_covers(&media, &new)
            });
            if !still_offered {
                self.breaking(
                    ChangeLocation::Response,
                    format!("response media type `{media}` (status {status:?}) is gone in v2"),
                    None,
                );
            }
        }
        for old in &r1.headers {
            let new = r2
                .headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case(&old.name));
            if old.required && !new.is_some_and(|h| h.required) {
                self.breaking(
                    ChangeLocation::Response,
                    format!(
                        "response header `{}` (status {status:?}) is no longer guaranteed in v2",
                        old.name
                    ),
                    None,
                );
            }
            if let Some(new) = new {
                self.compare_schemas(
                    old.schema.as_ref(),
                    new.schema.as_ref(),
                    ChangeLocation::Response,
                    &format!("header `{}` (status {status:?})", old.name),
                    true,
                );
            }
        }
    }
}

/// Compare two versions of an API for changes that break existing clients.
///
/// Requests have to stay accepted (`v1 request ⊆ v2 request`) and responses
/// have to stay expected (`v2 response ⊆ v1 response`). A part that cannot be
/// decided is listed in [`OpenApiDiff::unchecked`] and never stops the rest.
/// Security, servers, callbacks, links and parameter serialization styles are
/// not compared.
#[must_use]
pub fn diff_openapi_breaking(
    v1: &OperationTable,
    v2: &OperationTable,
    max_states: usize,
) -> OpenApiDiff {
    let mut out = OpenApiDiff::default();
    for op1 in &v1.operations {
        let path = canonical_operation_path(op1);
        let mut diff = OperationDiff {
            op: op1,
            old_book: &v1.schemas,
            new_book: &v2.schemas,
            max_states,
            changes: Vec::new(),
            unchecked: Vec::new(),
            rules: BTreeSet::from([
                "the operation, its status codes and media types exist in both versions"
                    .to_string(),
            ]),
        };
        match v2
            .operations
            .iter()
            .find(|o| o.method == op1.method && canonical_operation_path(o) == path)
        {
            Some(op2) => {
                diff.parameters(op1, op2);
                diff.request_body(op1, op2);
                diff.responses(op1, op2);
            }
            None => diff.breaking(
                ChangeLocation::Operation,
                format!("operation `{}` was removed in v2", op1.id),
                None,
            ),
        }
        if diff.changes.is_empty() && diff.unchecked.is_empty() {
            out.proofs.extend(
                Proof::by_derivation(
                    CheckCategory::Contract,
                    format!("{} {}", op1.method, op1.path),
                    "every request valid under the baseline stays valid, and every response the new version allows was allowed by the baseline",
                    diff.rules.into_iter().collect(),
                )
                .map(|proof| {
                    proof.assuming("security, servers, callbacks, links and parameter styles are unchanged")
                }),
            );
        }
        out.changes.extend(diff.changes);
        out.unchecked.extend(diff.unchecked);
    }
    out
}

/// Report [`diff_openapi_breaking`] as `V014` and `U008` findings.
#[must_use]
pub fn check_openapi_baseline(
    baseline: &OperationTable,
    current: &OperationTable,
    config: &CheckConfig,
) -> ContractProofOutput {
    let diff = diff_openapi_breaking(baseline, current, config.max_states);
    let mut findings = breaking_changes_to_findings(diff.changes);
    findings.extend(diff.unchecked.into_iter().map(|u| {
        unchecked(
            "U008",
            "unchecked-openapi-change",
            format!("{} {}", u.method, u.path),
            format!("compatibility of {} is undecided: {}", u.part, u.reason),
        )
    }));
    if baseline.operations.is_empty() {
        findings.push(unchecked(
            "U008",
            "unchecked-openapi-change",
            baseline.title.to_string(),
            "the baseline document declares no operations to compare",
        ));
    }
    ContractProofOutput {
        findings,
        proofs: diff.proofs,
        sampled_ok_count: 0,
    }
}

/// [`check_openapi_baseline`] on document sources, also reporting the parts of
/// either document that could not be read.
pub fn check_openapi_baseline_str(
    baseline: &str,
    current: &str,
    config: &CheckConfig,
) -> ferrimock::Result<ContractProofOutput> {
    let (old, old_defects) = parse_openapi(baseline)?;
    let (new, new_defects) = parse_openapi(current)?;
    let mut out = check_openapi_baseline(&old, &new, config);
    for (which, defects) in [("baseline", old_defects), ("current", new_defects)] {
        out.findings.extend(defects.iter().map(|defect| {
            unchecked(
                "U008",
                "unchecked-openapi-change",
                defect.location.to_string(),
                format!("the {which} document could not be read completely: {defect}"),
            )
        }));
    }
    Ok(out)
}

/// Convert [`BreakingChange`]s into [`CheckFinding`]s.
#[must_use]
pub fn breaking_changes_to_findings(changes: Vec<BreakingChange>) -> Vec<CheckFinding> {
    changes
        .into_iter()
        .map(|change| {
            let counterexample = change.witness.map(|witness| {
                let mut request = ConcreteRequest::new(&change.method, &change.path);
                if change.location == ChangeLocation::RequestBody {
                    request.body = Some(witness.to_string());
                }
                Counterexample::single(
                    format!("Breaking {} witness: {witness}", change.direction.as_str()),
                    request,
                    Some("backward-compatible schema evolution".to_string()),
                    Some(change.message.clone()),
                    false,
                )
            });
            CheckFinding {
                code: "V014".to_string(),
                rule: "openapi-breaking-change".to_string(),
                category: CheckCategory::Contract,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: format!("{} {}", change.method, change.path),
                message: change.message,
                location: None,
                fix_hint: Some(
                    "Keep accepting every request the baseline accepted, and keep answering with responses it allowed."
                        .to_string(),
                ),
                counterexample,
            }
        })
        .collect()
}
