//! Verification report aggregation and output renderers (text, JSON, SARIF 2.1.0, JUnit XML).

use std::fmt::Write as _;

use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::evidence::Proof;
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, DiagnosticSeverity, FindingVerdict,
};

/// Aggregate severity counts for a [`CheckReport`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryCounts {
    pub errors: usize,
    pub warnings: usize,
    pub info: usize,
    pub accepted: usize,
}

/// Complete verification report produced by [`crate::Verifier::run`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    /// All diagnostic findings (violations, unchecked obligations, and optional info notes).
    pub findings: Vec<CheckFinding>,
    /// Obligations discharged with re-checked evidence.
    pub proofs: Vec<Proof>,
    /// Always `proofs.len()`.
    pub proved_count: usize,
    /// Checks over sampled traffic or inputs that observed no violation.
    /// Evidence about the samples, never about the inputs that were not tried.
    pub sampled_ok_count: usize,
    /// Number of violated findings.
    pub violated_count: usize,
    /// Number of bounded-ok obligations.
    pub bounded_ok_count: usize,
    /// Number of unchecked obligations (opaque handlers, state limits, unsupported features).
    pub unchecked_count: usize,
    /// Wall-clock verification time in milliseconds.
    pub elapsed_ms: u64,
    /// Breakdown of findings by severity and acceptance.
    pub summary_counts: SummaryCounts,
    /// Accepted rule names/codes carried from [`CheckConfig`] for [`Self::is_ok`].
    #[serde(skip)]
    accepted_rules: FxHashSet<String>,
    /// Lenient mode flag carried from [`CheckConfig`] for [`Self::is_ok`].
    #[serde(skip)]
    lenient: bool,
    /// Deny-unchecked flag carried from [`CheckConfig`] for [`Self::is_ok`].
    #[serde(skip)]
    deny_unchecked: bool,
}

/// Raw results of a verification run, before policy is applied.
#[derive(Debug, Clone, Default)]
pub struct CheckOutcome {
    pub findings: Vec<CheckFinding>,
    pub proofs: Vec<Proof>,
    pub sampled_ok_count: usize,
    pub bounded_ok_count: usize,
    pub elapsed_ms: u64,
}

impl CheckReport {
    /// Construct a report from a run's outcome and the caller's policy.
    ///
    /// A run that decided nothing at all gains an `E001` finding: silence about
    /// an empty input is indistinguishable from a clean bill.
    #[must_use]
    pub fn from_outcome(outcome: CheckOutcome, config: &CheckConfig) -> Self {
        let CheckOutcome {
            mut findings,
            proofs,
            sampled_ok_count,
            bounded_ok_count,
            elapsed_ms,
        } = outcome;
        let decided = !proofs.is_empty()
            || sampled_ok_count > 0
            || bounded_ok_count > 0
            || findings.iter().any(|f| {
                f.verdict != FindingVerdict::Unchecked || f.severity == DiagnosticSeverity::Error
            });
        if !decided {
            findings.push(CheckFinding {
                code: "E001".to_string(),
                rule: "nothing-verified".to_string(),
                category: config
                    .rules
                    .first()
                    .copied()
                    .unwrap_or(CheckCategory::Routing),
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Unchecked,
                subject: "report".to_string(),
                message: "no obligation was decided: nothing was loaded, or nothing that was loaded could be checked".to_string(),
                location: None,
                fix_hint: Some(
                    "Point the check at a directory or file that declares mocks, and check the `--only` filter."
                        .to_string(),
                ),
                counterexample: None,
            });
        }
        let proved_count = proofs.len();

        let mut violated_count = 0usize;
        let mut unchecked_count = 0usize;
        let mut summary_counts = SummaryCounts::default();

        for f in &findings {
            match f.verdict {
                FindingVerdict::Violated => violated_count += 1,
                FindingVerdict::Unchecked => unchecked_count += 1,
                FindingVerdict::Proved | FindingVerdict::BoundedOk => {}
            }
            if config.is_accepted(f) {
                summary_counts.accepted += 1;
                continue;
            }
            match f.severity {
                DiagnosticSeverity::Error => summary_counts.errors += 1,
                DiagnosticSeverity::Warning => summary_counts.warnings += 1,
                DiagnosticSeverity::Info => summary_counts.info += 1,
            }
        }

        Self {
            findings,
            proofs,
            proved_count,
            sampled_ok_count,
            violated_count,
            bounded_ok_count,
            unchecked_count,
            elapsed_ms,
            summary_counts,
            accepted_rules: config.accepted_rules.clone(),
            lenient: config.lenient,
            deny_unchecked: config.deny_unchecked,
        }
    }

    /// Re-apply another policy, optionally keeping only its categories.
    #[must_use]
    pub fn reconfigured(self, config: &CheckConfig, filter_categories: bool) -> Self {
        let keep = |category: CheckCategory| !filter_categories || config.includes(category);
        // The run that decided nothing knows best what it was missing.
        let undecided = self
            .findings
            .iter()
            .find(|f| f.rule == "nothing-verified")
            .cloned();
        let mut report = Self::from_outcome(
            CheckOutcome {
                findings: self
                    .findings
                    .into_iter()
                    .filter(|f| keep(f.category) && f.rule != "nothing-verified")
                    .collect(),
                proofs: self
                    .proofs
                    .into_iter()
                    .filter(|p| keep(p.category()))
                    .collect(),
                sampled_ok_count: self.sampled_ok_count,
                bounded_ok_count: self.bounded_ok_count,
                elapsed_ms: self.elapsed_ms,
            },
            config,
        );
        if let Some(undecided) = undecided {
            report.explain_undecided(&undecided.message, undecided.fix_hint.as_deref());
        }
        report
    }

    /// Say why a run decided nothing, if that is how it ended.
    pub(crate) fn explain_undecided(&mut self, message: &str, hint: Option<&str>) {
        for finding in &mut self.findings {
            if finding.rule == "nothing-verified" {
                finding.message = message.to_string();
                finding.fix_hint = hint.map(str::to_string);
            }
        }
    }

    /// Combine with the outcome of a check that ran on its own.
    #[must_use]
    pub fn merged(mut self, extra: CheckOutcome, config: &CheckConfig) -> Self {
        self.findings.extend(extra.findings);
        self.proofs.extend(extra.proofs);
        self.sampled_ok_count += extra.sampled_ok_count;
        self.bounded_ok_count += extra.bounded_ok_count;
        self.elapsed_ms += extra.elapsed_ms;
        self.reconfigured(config, false)
    }

    /// Add findings produced outside the run itself, such as inputs that never loaded.
    #[must_use]
    pub fn with_findings(mut self, extra: Vec<CheckFinding>, config: &CheckConfig) -> Self {
        if extra.is_empty() {
            return self;
        }
        self.findings.extend(extra);
        self.reconfigured(config, false)
    }

    /// Returns `true` if a finding was explicitly accepted by config.
    #[must_use]
    pub fn is_accepted(&self, finding: &CheckFinding) -> bool {
        self.accepted_rules.contains(&finding.rule) || self.accepted_rules.contains(&finding.code)
    }

    /// Returns `true` if `finding` is an unaccepted blocking failure under the
    /// report's strict/lenient policy (exact predicate used by both [`Self::is_ok`]
    /// and [`Self::to_junit_xml`]).
    #[must_use]
    fn is_blocking_failure(&self, finding: &CheckFinding) -> bool {
        if self.is_accepted(finding) {
            return false;
        }
        match finding.verdict {
            FindingVerdict::Violated => {}
            FindingVerdict::Unchecked => {
                return self.deny_unchecked || finding.severity == DiagnosticSeverity::Error;
            }
            FindingVerdict::Proved | FindingVerdict::BoundedOk => return false,
        }
        match finding.severity {
            DiagnosticSeverity::Error => true,
            DiagnosticSeverity::Warning => !self.lenient,
            DiagnosticSeverity::Info => false,
        }
    }

    /// Returns `true` if no unaccepted blocking violations were found.
    ///
    /// - An `Unchecked` finding of severity `Error` (input that failed to load, a
    ///   run that decided nothing) always fails; with `deny_unchecked` every
    ///   unaccepted `Unchecked` finding does.
    /// - In strict mode (`lenient == false`): fails on any unaccepted `Violated` finding
    ///   with severity `Error` or `Warning`.
    /// - In lenient mode (`lenient == true`): fails only on unaccepted `Violated` findings
    ///   with severity `Error`.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        !self.findings.iter().any(|f| self.is_blocking_failure(f))
    }

    /// Iterator over all `Violated` findings (including accepted ones).
    pub fn violations(&self) -> impl Iterator<Item = &CheckFinding> {
        self.findings
            .iter()
            .filter(|f| f.verdict == FindingVerdict::Violated)
    }

    /// Render a concise, human-readable text report.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        let status = if self.is_ok() { "PASS" } else { "FAIL" };
        let counts: Vec<String> = [
            (self.proved_count, "proved"),
            (self.violated_count, "violated"),
            (self.sampled_ok_count, "sampled_ok"),
            (self.bounded_ok_count, "bounded_ok"),
            (self.unchecked_count, "unchecked"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, verdict)| format!("{n} {verdict}"))
        .collect();
        let _ = writeln!(
            out,
            "{status}  {}  ({}ms)",
            counts.join(", "),
            self.elapsed_ms
        );

        for finding in &self.findings {
            let accepted_tag = if self.is_accepted(finding) {
                " [accepted]"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "  [{} {} {}]{accepted_tag} {}: {}",
                finding.severity, finding.code, finding.rule, finding.subject, finding.message
            );
            if let Some(ref loc) = finding.location {
                let _ = writeln!(out, "    at: {loc}");
            }
            if let Some(ref cx) = finding.counterexample {
                let verified = if cx.self_verified {
                    "self-verified"
                } else {
                    "unverified"
                };
                let _ = writeln!(out, "    witness ({verified}): {}", cx.summary);
                for (i, step) in cx.steps.iter().enumerate() {
                    let _ = writeln!(
                        out,
                        "      step {}: {} {}",
                        i + 1,
                        step.request.method,
                        step.request.url
                    );
                }
                if let Some(ref timeline) = cx.timeline_ascii
                    && !timeline.trim().is_empty()
                {
                    let _ = writeln!(out, "    timeline:");
                    for line in timeline.lines() {
                        let _ = writeln!(out, "      {line}");
                    }
                }
            }
            if let Some(ref hint) = finding.fix_hint {
                let _ = writeln!(out, "    hint: {hint}");
            }
        }
        out
    }

    /// Serialize this report to pretty JSON.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Render a valid SARIF 2.1.0 JSON document for GitHub Code Scanning / IDE integration.
    pub fn to_sarif_json(&self) -> Result<String, serde_json::Error> {
        let mut seen_rules = FxHashSet::default();
        let mut rules_json: Vec<Value> = Vec::new();
        let mut results_json: Vec<Value> = Vec::new();

        for finding in &self.findings {
            if seen_rules.insert(finding.rule.clone()) {
                rules_json.push(json!({
                    "id": finding.rule,
                    "name": finding.code,
                    "shortDescription": {
                        "text": format!("{} ({})", finding.rule, finding.category),
                    },
                    "defaultConfiguration": {
                        "level": finding.severity.sarif_level(),
                    },
                    "properties": {
                        "code": finding.code,
                        "category": finding.category.as_str(),
                    }
                }));
            }

            let uri = finding
                .location
                .as_deref()
                .unwrap_or("ferrimock-registry.yaml");

            let mut msg_text = format!(
                "[{}] {}: {}",
                finding.code, finding.subject, finding.message
            );
            if let Some(ref cx) = finding.counterexample {
                let _ = write!(msg_text, " | Witness: {}", cx.summary);
            }
            if let Some(ref hint) = finding.fix_hint {
                let _ = write!(msg_text, " | Fix: {hint}");
            }

            let mut props = serde_json::Map::new();
            props.insert("code".to_string(), json!(finding.code));
            props.insert("category".to_string(), json!(finding.category.as_str()));
            props.insert("verdict".to_string(), json!(finding.verdict.as_str()));
            props.insert("subject".to_string(), json!(finding.subject));
            if self.is_accepted(finding) {
                props.insert("accepted".to_string(), json!(true));
            }
            if let Some(ref cx) = finding.counterexample {
                props.insert("selfVerified".to_string(), json!(cx.self_verified));
            }

            results_json.push(json!({
                "ruleId": finding.rule,
                "level": finding.severity.sarif_level(),
                "message": { "text": msg_text },
                "locations": [
                    {
                        "physicalLocation": {
                            "artifactLocation": { "uri": uri },
                            "region": { "startLine": 1 }
                        }
                    }
                ],
                "properties": Value::Object(props),
            }));
        }

        let sarif = json!({
            "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
            "version": "2.1.0",
            "runs": [
                {
                    "tool": {
                        "driver": {
                            "name": "ferrimock-verify",
                            "version": env!("CARGO_PKG_VERSION"),
                            "informationUri": "https://github.com/salamaashoush/ferrimock",
                            "rules": rules_json,
                        }
                    },
                    "results": results_json,
                }
            ]
        });

        serde_json::to_string_pretty(&sarif)
    }

    /// Render a valid JUnit XML report for CI test dashboards.
    #[must_use]
    pub fn to_junit_xml(&self) -> String {
        let failures = self
            .findings
            .iter()
            .filter(|f| self.is_blocking_failure(f))
            .count();
        let skipped = self
            .findings
            .iter()
            .filter(|f| {
                !self.is_blocking_failure(f)
                    && (f.verdict == FindingVerdict::Unchecked || self.is_accepted(f))
            })
            .count();
        let tests = self.findings.len() + self.proofs.len();
        let secs = self.elapsed_ms / 1000;
        let millis = self.elapsed_ms % 1000;
        let time_secs = format!("{secs}.{millis:03}");

        let mut xml = String::new();
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        let _ = writeln!(
            xml,
            "<testsuites name=\"ferrimock-verify\" tests=\"{tests}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{time_secs}\">"
        );
        let _ = writeln!(
            xml,
            "  <testsuite name=\"ferrimock-verify\" tests=\"{tests}\" failures=\"{failures}\" skipped=\"{skipped}\" time=\"{time_secs}\">"
        );

        for proof in &self.proofs {
            let _ = writeln!(
                xml,
                "    <testcase classname=\"ferrimock.verify.{}\" name=\"{}\"/>",
                proof.category(),
                xml_escape(&format!("proved: {} ({})", proof.claim(), proof.subject())),
            );
        }

        {
            for finding in &self.findings {
                let classname = xml_escape(&format!("ferrimock.verify.{}", finding.category));
                let name = xml_escape(&format!(
                    "[{}] {} ({})",
                    finding.code, finding.rule, finding.subject
                ));

                if self.is_blocking_failure(finding) {
                    let msg = xml_escape(&finding.message);
                    let mut body = finding.message.clone();
                    if let Some(ref cx) = finding.counterexample {
                        let _ = write!(body, "\nWitness: {}", cx.summary);
                        for (i, step) in cx.steps.iter().enumerate() {
                            let _ = write!(
                                body,
                                "\n  Step {}: {} {}",
                                i + 1,
                                step.request.method,
                                step.request.url
                            );
                        }
                    }
                    if let Some(ref hint) = finding.fix_hint {
                        let _ = write!(body, "\nHint: {hint}");
                    }
                    let escaped_body = xml_escape(&body);
                    let _ = writeln!(
                        xml,
                        "    <testcase classname=\"{classname}\" name=\"{name}\">"
                    );
                    let _ = writeln!(
                        xml,
                        "      <failure type=\"{}\" message=\"{msg}\">{escaped_body}</failure>",
                        xml_escape(&finding.rule)
                    );
                    xml.push_str("    </testcase>\n");
                } else if finding.verdict == FindingVerdict::Unchecked || self.is_accepted(finding)
                {
                    let reason = xml_escape(&finding.message);
                    let _ = writeln!(
                        xml,
                        "    <testcase classname=\"{classname}\" name=\"{name}\">"
                    );
                    let _ = writeln!(xml, "      <skipped message=\"{reason}\"/>");
                    xml.push_str("    </testcase>\n");
                } else {
                    let info_out = xml_escape(&finding.message);
                    let _ = writeln!(
                        xml,
                        "    <testcase classname=\"{classname}\" name=\"{name}\">"
                    );
                    let _ = writeln!(xml, "      <system-out>{info_out}</system-out>");
                    xml.push_str("    </testcase>\n");
                }
            }
        }

        xml.push_str("  </testsuite>\n");
        xml.push_str("</testsuites>\n");
        xml
    }
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}
