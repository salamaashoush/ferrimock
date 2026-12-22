//! Model checking of `machines:` and `invariants:`.
//!
//! Each machine is explored as one instance and one property at a time. The
//! model is an over-approximation of the engine: a transition that cannot be
//! ruled out is kept. So a closed set of states in which nothing goes wrong
//! proves the property for every instance, while a violation is reported only
//! after the engine itself has reproduced it step by step. Whatever falls
//! between the two is reported as unchecked, with the reason.
//!
//! - [`guard`] decides guards and predicates over a Tera boolean subset.
//! - [`model`] compiles machines and finds out which mocks move them.
//! - `property` is the monitor an invariant compiles to.
//! - `system` explores, decides and builds proofs.
//! - `replay` runs traces on a private copy of the engine with its own clock.
//! - `quint` prints the same transition system as a Quint module.

mod checks;
pub mod guard;
mod invariants;
pub mod model;
mod property;
mod quint;
mod replay;
mod system;

use ferrimock::config::MockCollectionConfig;
use ferrimock::engine::MockRegistry;

pub(crate) use invariants::broken_by;

pub use guard::{
    GuardAnalysis, GuardExpr, GuardStatus, Witness, analyze_guard_expr, parse_guard_expr,
};
pub use model::{CompiledMachine, TefsmModel};
pub use quint::export_quint_model;

use crate::evidence::Proof;
use crate::verdict::{CheckCategory, CheckConfig, CheckFinding};
use checks::Survey;
use replay::Lab;

/// Aggregated result of machine and invariant checking.
#[derive(Debug, Default)]
pub struct TefsmOutput {
    pub findings: Vec<CheckFinding>,
    pub proofs: Vec<Proof>,
    /// Properties that held as far as the budget reached.
    pub bounded_ok_count: usize,
}

/// Check every declared machine, and every invariant, of `registry`.
#[must_use]
pub fn check_machines_and_invariants(
    registry: &MockRegistry,
    configs: &[MockCollectionConfig],
    config: &CheckConfig,
) -> TefsmOutput {
    let mut output = TefsmOutput::default();
    let model = TefsmModel::from_registry(registry, configs);
    let mut lab = Lab::new(&model, registry);

    let filtered =
        config.includes(CheckCategory::Machine) || config.includes(CheckCategory::Invariant);
    let run_machines = !filtered || config.includes(CheckCategory::Machine);
    let run_invariants = !filtered || config.includes(CheckCategory::Invariant);

    for machine in &model.machines {
        let terminals =
            checks::declared_terminals(machine, &model.invariants, model.machines.len() == 1);
        if !run_machines && (!run_invariants || terminals.is_none()) {
            continue;
        }
        let survey = Survey::of(machine, &mut lab);
        if run_machines {
            checks::check_guards(machine, &mut output);
            checks::check_reachability(&survey, &mut lab, &mut output);
            checks::check_timers(&survey, &mut lab, &mut output);
            checks::check_state_handlers(&survey, &mut lab, &mut output);
        }
        checks::check_deadlocks(&survey, terminals.as_ref(), &mut lab, &mut output);
    }
    if run_invariants {
        for inv in &model.invariants {
            invariants::check_invariant(&model, inv, config, &mut lab, &mut output);
        }
    }
    output
}

/// Print the machines and invariants of `registry` as a Quint module.
#[must_use]
pub fn export_quint(registry: &MockRegistry) -> String {
    export_quint_model(&TefsmModel::from_registry(registry, &[]))
}
