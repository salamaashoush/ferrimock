//! Consolidate and optimize mock collections

use super::ui;
use ferrimock::consolidator::{ConsolidationStats, DeclarativeProfile, FidelityReport};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ConsolidateArgs {
    pub input: String,
    pub output: String,
    pub format: String,
    pub min_pattern: usize,
    pub enable_templates: bool,
    pub generalize: bool,
    pub verify: Option<String>,
    pub fail_under: Option<f64>,
    pub profile: Option<DeclarativeProfile>,
    pub profile_path: Option<PathBuf>,
    pub verbose: bool,
}

impl Default for ConsolidateArgs {
    fn default() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            format: "json".to_string(),
            min_pattern: 3,
            enable_templates: true,
            generalize: false,
            verify: None,
            fail_under: None,
            profile: None,
            profile_path: None,
            verbose: false,
        }
    }
}

pub async fn consolidate_mocks(args: ConsolidateArgs) -> anyhow::Result<()> {
    let spinner = ui::spinner("Consolidating mocks...");
    let done = Box::pin(ferrimock_ops::consolidate(ferrimock_ops::Consolidate {
        input: args.input,
        output: args.output.clone(),
        format: args.format,
        min_pattern: args.min_pattern,
        enable_templates: args.enable_templates,
        generalize: args.generalize,
        verify: args.verify,
        profile: args.profile,
        profile_path: args.profile_path,
    }))
    .await?;
    spinner.finish_and_clear();

    let stats = &done.stats;
    crate::say!(
        "{}  {} from {}, {:.0}% fewer",
        ui::success(&args.output),
        ui::count(stats.consolidated_count, "mock"),
        stats.original_count,
        stats.reduction_ratio * 100.0
    );
    if args.verbose {
        print_stats(stats);
    }

    if let Some(report) = &done.fidelity {
        crate::say!();
        print_fidelity(report, args.verbose);

        if let Some(threshold) = args.fail_under
            && !report.passes(threshold)
        {
            anyhow::bail!(
                "Behavioural fidelity {:.1}% is below the required {:.1}%",
                report.score.behavioral_ratio() * 100.0,
                threshold * 100.0
            );
        }
    }

    Ok(())
}

fn print_stats(stats: &ConsolidationStats) {
    for (name, value) in [
        ("patterns", stats.patterns_detected),
        ("duplicates", stats.duplicates_removed),
        ("templates", stats.templates_created),
    ] {
        crate::say!("{}", ui::kv(name, &ui::number(value)));
    }
}

/// Render the replay report.
///
/// The reduction number above is meaningless on its own -- collapsing every mock
/// into one would score 99% -- so this is the half that says whether the
/// collection still behaves like the traffic it came from.
fn print_fidelity(report: &FidelityReport, verbose: bool) {
    crate::say!(
        "{}",
        ui::header("Fidelity (replayed against the recording)")
    );

    let level = |label: &str, part: usize, total: usize, ratio: f64| {
        crate::say!(
            "{}",
            ui::kv(label, &format!("{part}/{total} ({:.1}%)", ratio * 100.0))
        );
    };

    let total = report.score.total;
    level(
        "  Matched",
        report.score.matched,
        total,
        report.score.matched_ratio(),
    );
    level(
        "  Right lineage",
        report.score.no_cross_talk,
        total,
        report.score.no_cross_talk_ratio(),
    );
    level(
        "  Status exact",
        report.score.status_exact,
        total,
        report.score.status_exact_ratio(),
    );
    level(
        "  Shape equal",
        report.score.shape_equal,
        total,
        report.score.shape_equal_ratio(),
    );
    level(
        "  Constants held",
        report.score.constants_held,
        total,
        report.score.constants_held_ratio(),
    );
    // The level templating deliberately trades away, and the one a request-echo
    // wins back. Without it on screen, a template that answers about the thing
    // that was asked for looks identical to one that invents a value.
    level(
        "  Values equal",
        report.score.value_equal,
        total,
        report.score.value_equal_ratio(),
    );
    // Whole-response equality is all-or-nothing, so one field answering
    // correctly moves nothing. Per-leaf agreement is where that shows.
    level(
        "  Leaf values equal",
        report.score.leaves_equal,
        report.score.leaves,
        report.score.leaves_equal_ratio(),
    );
    crate::say!();
    crate::say!(
        "{}",
        ui::kv(
            "  Behavioural",
            &format!("{:.1}%", report.score.behavioral_ratio() * 100.0)
        )
    );
    crate::say!(
        "{}",
        ui::kv(
            "  Cost vs unconsolidated",
            &format!("{:+.1} pts", report.behavioral_delta() * 100.0)
        )
    );

    if report.baseline.behavioral < report.baseline.total {
        crate::say!(
            "{}",
            ui::warning(&format!(
                "{} of {} requests already replayed wrong before consolidation; \
                 those are recording or matching gaps, and consolidation cannot fix them",
                report.baseline.total - report.baseline.behavioral,
                report.baseline.total
            ))
        );
    }

    let sections: [(&str, usize); 5] = [
        ("unmatched", report.unmatched.len()),
        ("cross-talk", report.cross_talk.len()),
        ("status", report.status_mismatch.len()),
        ("shape", report.shape_mismatch.len()),
        ("constant drift", report.constant_drift.len()),
    ];
    if sections.iter().any(|(_, count)| *count > 0) {
        crate::say!();
        crate::say!("{}", ui::header("Divergences"));
    }

    for reference in &report.unmatched {
        crate::say!(
            "{}",
            ui::dim(&format!(
                "  unmatched  {} {}",
                reference.method, reference.target
            ))
        );
    }
    for cross in &report.cross_talk {
        crate::say!(
            "{}",
            ui::dim(&format!(
                "  cross-talk {} {} -> {} (expected lineage {})",
                cross.interaction.method,
                cross.interaction.target,
                cross.matched_mock,
                cross.expected_origin
            ))
        );
    }
    for (label, divergences) in [
        ("status", &report.status_mismatch),
        ("shape", &report.shape_mismatch),
        ("constant", &report.constant_drift),
        ("render", &report.render_errors),
    ] {
        for divergence in divergences {
            crate::say!(
                "{}",
                ui::dim(&format!(
                    "  {label:<10} {} {} :: {}",
                    divergence.interaction.method, divergence.interaction.target, divergence.detail
                ))
            );
        }
    }

    if report.examples_capped && !verbose {
        crate::say!(
            "{}",
            ui::dim("  (example lists truncated; the counts above are complete)")
        );
    }
}
