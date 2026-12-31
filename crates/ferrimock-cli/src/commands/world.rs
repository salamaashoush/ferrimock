//! Explaining the entity world a mocks directory builds.
//!
//! There is no `serve` here. A schema declares entities, not routes, so the
//! way to serve one is a mock with `serve` and `at` — which is also
//! the only place that can say the API lives behind `https://api.example.com`
//! rather than on localhost.

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Args, Subcommand, ValueHint};
use ferrimock::core::World;
use ferrimock::core::world::model::{Cardinality, ValueSpec};
use ferrimock::engine::MockRegistry;

use super::ui;

/// The records behind the mocks that serve
///
/// The types of a mock file or of a spec say how records relate. ferrimock fills
/// them with records that fit together, the same for every protocol that serves them.
#[derive(Args)]
pub struct WorldCommand {
    #[command(subcommand)]
    pub action: WorldAction,
}

#[derive(Subcommand)]
pub enum WorldAction {
    /// Print the entities, how they relate, and which part of a spec said so
    Explain {
        /// Mock file or directory [default: ./mocks]
        #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
        path: Option<PathBuf>,

        /// Add the fields of every entity
        #[arg(short = 'l', long)]
        long: bool,
    },

    /// Find what gives the data away as generated
    Doctor {
        /// Mock file or directory [default: ./mocks]
        #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
        path: Option<PathBuf>,

        /// Do not fail because of this check (repeatable)
        #[arg(long, value_name = "CHECK")]
        accept: Vec<String>,

        /// Only fail for data no real service would return
        #[arg(long)]
        lenient: bool,
    },

    /// Measure recordings, and write settings that make the data look like them
    ///
    /// Examples:
    ///   ferrimock world fit session.har -o mocks/world.yaml
    #[command(verbatim_doc_comment)]
    Fit {
        /// Recordings to measure, sessions or HAR files
        #[arg(required = true, value_name = "RECORDING", value_hint = ValueHint::FilePath)]
        recordings: Vec<PathBuf>,

        /// Mock file or directory with the spec [default: ./mocks]
        #[arg(short = 'm', long, value_name = "PATH", value_hint = ValueHint::AnyPath)]
        mocks: Option<PathBuf>,

        /// File to write [default: stdout]
        #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
        output: Option<PathBuf>,
    },
}

/// The registry of the mocks at `path`, and where that is.
async fn load(path: Option<PathBuf>) -> anyhow::Result<(MockRegistry, PathBuf, usize)> {
    let path = crate::cli::mocks_path(path.as_deref())?;
    let registry = MockRegistry::new();
    let mocks = ferrimock_ops::load_path(&registry, &path).await?;
    Ok((registry, path, mocks))
}

pub async fn execute(command: WorldCommand) -> anyhow::Result<()> {
    match command.action {
        WorldAction::Explain { path, long } => {
            let (registry, path, mocks) = load(path).await?;
            let world = registry.world();
            report(world, &path, mocks);
            explain(world, long);
            Ok(())
        }
        WorldAction::Fit {
            recordings,
            mocks,
            output,
        } => {
            let (registry, path, _) = load(mocks).await?;
            let world = registry.world();
            anyhow::ensure!(
                !world.is_empty(),
                "no schemas in {}: a fit measures a recording against a world, and there is no world here",
                path.display()
            );
            fit(world, &recordings, output.as_deref()).await
        }
        WorldAction::Doctor {
            path,
            accept,
            lenient,
        } => {
            let (registry, path, _) = load(path).await?;
            let world = registry.world();
            if world.is_empty() {
                crate::say!(
                    "{}",
                    ui::warning(&format!(
                        "no schemas in {}: nothing to look at",
                        path.display()
                    ))
                );
                return Ok(());
            }
            diagnose(&world.store(), lenient, &accept)
        }
    }
}

/// Measure a recording and write the world that would have produced it.
///
/// Every default in the value layer is a defensible prior and none of them
/// knows what this API's `status` field actually holds. What comes out is an
/// ordinary overrides file — reviewable, diffable, committable — rather than
/// anything the engine applies behind the caller's back.
async fn fit(
    world: &Arc<World>,
    recordings: &[PathBuf],
    out: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    use ferrimock::spec::fit;

    let mut interactions = Vec::new();
    for recording in recordings {
        let held = ferrimock::recorder::load_interactions(recording)
            .await
            .map_err(|e| anyhow::anyhow!("could not read {}: {e}", recording.display()))?;
        interactions.extend(held);
    }

    crate::say!("{}", ui::header("World fit"));
    crate::say!();
    let fitted = fit::fit(&world.graph(), &interactions);
    crate::say!(
        "{}",
        ui::info(&format!(
            "{} interaction(s) read · {} response(s) parsed · {} record(s) recognised",
            interactions.len(),
            fitted.read,
            fitted.recognised
        ))
    );

    if fitted.recognised == 0 {
        crate::say!(
            "{}",
            ui::warning(
                "nothing in the recording looked like an entity this world knows — check that \
                 the schema and the recording are of the same API"
            )
        );
    }

    // Measured and reported rather than emitted: no override can say how often
    // a field was absent or null, so saying it here is better than dropping it.
    let mut missing: Vec<(&String, &(usize, usize))> = fitted
        .missing
        .iter()
        .filter(|(_, (absent, nulled))| *absent > 0 || *nulled > 0)
        .collect();
    missing.sort_by_key(|(_, (absent, nulled))| std::cmp::Reverse(absent + nulled));
    if !missing.is_empty() {
        crate::say!();
        crate::say!("{}", ui::header("Measured, with nowhere to put it yet"));
        for (target, (absent, nulled)) in missing.iter().take(10) {
            crate::say!(
                "{}",
                ui::dim(&format!("  {target} — absent {absent}, null {nulled}"))
            );
        }
    }

    let written = fit::to_yaml(&fitted);
    if let Some(path) = out {
        std::fs::write(path, &written)?;
        crate::say!();
        crate::say!(
            "{}",
            ui::success(&format!("wrote {}", ui::path(&path.display().to_string())))
        );
    } else {
        crate::say!();
        crate::say!("{written}");
    }
    Ok(())
}

/// Print what a client could tell about this world, worst first.
///
/// Every proposal against the engine either moves a number here or does not
/// ship, so the report leads with the counts rather than with the prose.
fn diagnose(
    store: &ferrimock::core::world::store::EntityStore,
    lenient: bool,
    accepted: &[String],
) -> anyhow::Result<()> {
    use ferrimock::core::world::doctor::{self, Severity};

    let report = doctor::examine(store);

    crate::say!("{}", ui::header("World doctor"));
    crate::say!();
    crate::say!(
        "{}",
        ui::info(&format!(
            "{} record(s) read · {} defect(s) · {} tell(s) · {} check(s) the world is too small for",
            report.sampled,
            report.broken(),
            report.findings.len() - report.broken(),
            report.unmeasured.len()
        ))
    );

    for severity in [Severity::Broken, Severity::Tell] {
        let group: Vec<_> = report
            .findings
            .iter()
            .filter(|finding| finding.check.severity() == severity)
            .collect();
        if group.is_empty() {
            continue;
        }
        crate::say!();
        crate::say!(
            "{}",
            ui::header(match severity {
                Severity::Broken => "Defects",
                Severity::Tell => "Tells",
            })
        );
        for finding in group {
            let line = format!(
                "{} {} — {}",
                finding.check.name(),
                finding.subject,
                finding.check.tell()
            );
            crate::say!(
                "{}",
                match severity {
                    Severity::Broken => ui::error(&line),
                    Severity::Tell => ui::warning(&line),
                }
            );
            crate::say!("{}", ui::dim(&format!("    {}", finding.measured)));
        }
    }

    if !report.unmeasured.is_empty() {
        crate::say!();
        crate::say!("{}", ui::header("Not measurable in this world"));
        for item in &report.unmeasured {
            crate::say!(
                "{}",
                ui::dim(&format!(
                    "  {} {} — needs {}",
                    item.check.name(),
                    item.subject,
                    item.needs
                ))
            );
        }
    }

    // A tell fails by default. Reporting one and exiting zero makes the whole
    // thing advisory, and an advisory lint is one nobody runs — which is how a
    // world acquires the tells this exists to name.
    let unaccepted: Vec<&doctor::Finding> = report
        .findings
        .iter()
        .filter(|finding| !accepted.iter().any(|name| name == finding.check.name()))
        .collect();
    let accepted_count = report.findings.len() - unaccepted.len();
    if accepted_count > 0 {
        crate::say!();
        crate::say!(
            "{}",
            ui::dim(&format!(
                "{accepted_count} finding(s) accepted by name and not failing this run: {}",
                accepted.join(", ")
            ))
        );
    }
    let broken = unaccepted
        .iter()
        .filter(|finding| finding.check.severity() == Severity::Broken)
        .count();
    if broken > 0 || (!lenient && !unaccepted.is_empty()) {
        anyhow::bail!("world doctor reported {} finding(s)", unaccepted.len());
    }
    Ok(())
}

fn report(world: &Arc<World>, dir: &std::path::Path, mocks: usize) {
    crate::say!("{}", ui::header("World"));
    crate::say!();

    if world.is_empty() {
        crate::say!(
            "{}",
            ui::warning(&format!(
                "no schemas in {} — a `.graphql` beside the mocks, or a `world.schemas` \
                 entry in a collection, is what puts entities here",
                dir.display()
            ))
        );
        return;
    }

    crate::say!(
        "{}",
        ui::info(&format!(
            "{} entities from {} schema(s), seed {} · {mocks} mock(s) loaded",
            world.entities().len(),
            world.schemas().len(),
            world.seed()
        ))
    );

    for schema in world.schemas() {
        let endpoints = schema
            .binding
            .endpoints()
            .map_or_else(String::new, |count| format!(", {count} endpoint(s)"));
        crate::say!(
            "{}",
            ui::dim(&format!(
                "  {} → {} entities{endpoints}, served as {}",
                schema.path.display(),
                schema.entities.len(),
                schema.binding.protocol()
            ))
        );
        report_coverage(world, &schema);
    }

    // Merging is usually right and never right silently.
    for collision in world.collisions() {
        crate::say!(
            "{}",
            ui::warning(&format!(
                "{collision} — their fields are merged into one entity"
            ))
        );
    }

    // A rule that did not apply is nearly always a typo or a renamed field, and
    // the payload it silently fails to change looks almost right.
    for rejected in world.rejected_overrides() {
        crate::say!("{}", ui::warning(&format!("{rejected}")));
    }

    let pending = world.pending_writes();
    if pending > 0 {
        crate::say!(
            "{}",
            ui::dim(&format!("{pending} write(s) laid over the seeded world"))
        );
    }
}

/// How much of a document is answered from the store, and how much is
/// invented.
///
/// The honest way to present a generated backend is to lead with that number.
/// A mock that makes up half an API must not look like one that does not.
fn report_coverage(world: &Arc<World>, schema: &ferrimock::core::world::LoadedSchema) {
    use ferrimock::core::world::Binding;
    use ferrimock::spec::bind::rest::RestBackend;

    let Binding::OpenApi(table) = &schema.binding else {
        return;
    };

    let backend = RestBackend::build(table, world);
    let coverage = backend.coverage();
    let unclassified = coverage.unclassified().len();
    if unclassified == 0 {
        return;
    }

    let line = format!(
        "    {:.0}% answered from the world; {unclassified} operation(s) answer from their \
         declared shape alone",
        coverage.ratio() * 100.0
    );
    crate::say!("{}", ui::warning(&line));
    for id in coverage.unclassified().iter().take(5) {
        crate::say!("{}", ui::dim(&format!("      {id}")));
    }
    if unclassified > 5 {
        crate::say!(
            "{}",
            ui::dim(&format!("      … and {} more", unclassified - 5))
        );
    }
}

fn explain(world: &World, verbose: bool) {
    if world.is_empty() {
        return;
    }

    let graph = world.graph();
    crate::say!();
    crate::say!("{}", ui::header("Entities"));

    for entity in graph.entities() {
        let key = entity
            .key
            .iter()
            .map(|part| part.field.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        crate::say!();
        crate::say!(
            "{} {}",
            entity.name.as_str(),
            ui::dim(&format!(
                "key {key} · {} instance(s) · {}",
                world.count(entity.name.as_str()),
                entity.provenance.rule
            ))
        );

        for (field, relation) in entity.relations() {
            let arity = match relation.cardinality {
                Cardinality::One => "one",
                Cardinality::Many => "many",
            };
            crate::say!(
                "  {} {} {}",
                ui::dim("→"),
                format_args!("{}: {arity} {}", field.name, relation.target),
                ui::dim(&format!(
                    "[{} {:.0}%]",
                    relation.provenance.rule,
                    relation.confidence.value() * 100.0
                ))
            );
        }

        let scalars: Vec<&str> = entity
            .value_fields()
            .filter(|f| {
                matches!(
                    f.value,
                    ValueSpec::Scalar(_) | ValueSpec::Enum(_) | ValueSpec::Lifecycle(_)
                )
            })
            .map(|f| f.name.as_str())
            .collect();
        if !scalars.is_empty() {
            if verbose {
                crate::say!("  {} {}", ui::dim("·"), ui::dim(&scalars.join(", ")));
            } else {
                crate::say!("  {} {} value field(s)", ui::dim("·"), scalars.len());
            }
        }
    }

    // Only an unsatisfiable cut is worth a reader's attention: a to-many edge
    // can always be empty, so breaking one costs nothing.
    let order = graph.seed_order();
    let unsatisfiable: Vec<_> = order
        .broken_cycles
        .iter()
        .filter(|cut| cut.is_unsatisfiable())
        .collect();
    if !unsatisfiable.is_empty() {
        crate::say!();
        crate::say!("{}", ui::header("Unsatisfiable relations"));
        for cut in unsatisfiable {
            crate::say!(
                "{}",
                ui::warning(&format!(
                    "{}.{} → {} is non-nullable inside a cycle; no finite world can fill it",
                    cut.from, cut.field, cut.to
                ))
            );
        }
    }
}
