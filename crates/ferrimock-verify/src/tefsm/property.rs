//! What an invariant says, as a monitor that runs beside one machine instance.
//!
//! One step of an instance is seen in two phases: the event and its request
//! first, then the state it arrives in. "Before" and "after" are decided in
//! that order, so an event precedes the state it leads to.

use ferrimock::types::RequestContext;

use super::guard::{GuardExpr, REQUEST_ROOTS, holds_on, parse_guard_expr};
use super::model::CompiledMachine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Event,
    Arrival,
}

const PHASES: [Phase; 2] = [Phase::Event, Phase::Arrival];

#[derive(Debug, Clone)]
pub(super) enum Predicate {
    State(usize),
    Event(String),
    Expr { expr: GuardExpr, phase: Phase },
}

/// Why a predicate cannot be used.
pub(super) enum Rejected {
    /// It names something that does not exist, or is not an expression.
    Invalid(String),
    /// It is well formed and means two things.
    Ambiguous(String),
}

impl Rejected {
    pub(super) fn reason(&self) -> &str {
        match self {
            Self::Invalid(reason) | Self::Ambiguous(reason) => reason,
        }
    }
}

impl Predicate {
    /// A state name, an event name, or a boolean expression over `state` and
    /// the request that moved the machine.
    pub(super) fn parse(machine: &CompiledMachine, raw: &str) -> Result<Self, Rejected> {
        let raw = raw.trim();
        match (machine.state_index.get(raw), machine.has_event(raw)) {
            (Some(_), true) => {
                return Err(Rejected::Ambiguous(format!(
                    "`{raw}` is both a state and an event of machine `{}`; write `state == '{raw}'` for the state",
                    machine.name
                )));
            }
            (Some(&idx), false) => return Ok(Self::State(idx)),
            (None, true) => return Ok(Self::Event(raw.to_string())),
            (None, false) => {}
        }
        let expr = parse_guard_expr(raw)
            .map_err(|reason| Rejected::Invalid(format!("cannot read `{raw}`: {reason}")))?;
        for field in expr.fields() {
            let root = field.0.first().map_or("", String::as_str);
            if field.is_state() || REQUEST_ROOTS.contains(&root) {
                continue;
            }
            return Err(Rejected::Invalid(format!(
                "`{}` is not a state or an event of machine `{}`, nor a request field ({})",
                field.display_dotted(),
                machine.name,
                REQUEST_ROOTS.join(", ")
            )));
        }
        for name in expr.state_literals() {
            if !machine.state_index.contains_key(&name) {
                return Err(Rejected::Invalid(format!(
                    "machine `{}` has no state `{name}`",
                    machine.name
                )));
            }
        }
        let reads_state = expr.fields().iter().any(super::guard::FieldPath::is_state);
        let phase = if expr.reads_request() && !reads_state {
            Phase::Event
        } else {
            Phase::Arrival
        };
        Ok(Self::Expr { expr, phase })
    }

    pub(super) const fn phase(&self) -> Phase {
        match self {
            Self::State(_) => Phase::Arrival,
            Self::Event(_) => Phase::Event,
            Self::Expr { phase, .. } => *phase,
        }
    }

    /// The expression, when its value depends on the request.
    pub(super) fn over_request(&self) -> Option<&GuardExpr> {
        match self {
            Self::Expr { expr, .. } if expr.reads_request() => Some(expr),
            _ => None,
        }
    }

    /// Its value on one observed step. A predicate over the request has none
    /// where no request was involved.
    pub(super) fn observe(
        &self,
        event: Option<&str>,
        state: usize,
        state_name: &str,
        key: &str,
        ctx: Option<&RequestContext>,
    ) -> Truth {
        match self {
            Self::State(idx) => Truth::of(*idx == state),
            Self::Event(name) => Truth::of(event == Some(name.as_str())),
            Self::Expr { expr, .. } if expr.reads_request() && ctx.is_none() => Truth::Unseen,
            Self::Expr { expr, .. } => Truth::of(holds_on(expr, state_name, key, ctx)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Truth {
    Holds,
    Fails,
    #[default]
    Unseen,
}

impl Truth {
    pub(super) const fn of(value: bool) -> Self {
        if value { Self::Holds } else { Self::Fails }
    }
}

/// Values of a property's predicates on one step, in the order it lists them.
pub(super) type Truths = [Truth; 2];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// Nothing is claimed; used to enumerate states.
    Explore,
    /// The predicate never holds.
    Never,
    /// The first never holds once the second has.
    NeverAfter,
    /// The predicate never fails.
    Always,
    /// The first holds before the second does, at most `within` ms before.
    Precedes { within: Option<u64> },
    /// After the first, the second stays away for `elapsed` ms.
    ForbidUntil { elapsed: u64 },
    /// After the first, the second follows, at most `within` ms later.
    Eventually { within: Option<u64> },
}

#[derive(Debug, Clone)]
pub(super) struct Property {
    pub(super) rule: Rule,
    pub(super) predicates: Vec<Predicate>,
}

/// Which of the waits a client may choose decides the property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Waits {
    Irrelevant,
    Shortest,
    Longest,
}

/// Monitor state: whether the anchor was seen (or an obligation is open), and
/// for how long, capped just past the bound that matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(super) struct Monitor {
    pub(super) open: bool,
    pub(super) elapsed: u64,
}

pub(super) struct Advance {
    pub(super) monitor: Monitor,
    pub(super) bad: bool,
    /// The property had something to say about this step.
    pub(super) relevant: bool,
}

impl Property {
    pub(super) const fn explore() -> Self {
        Self {
            rule: Rule::Explore,
            predicates: Vec::new(),
        }
    }

    pub(super) fn never_in(state: usize) -> Self {
        Self {
            rule: Rule::Never,
            predicates: vec![Predicate::State(state)],
        }
    }

    pub(super) const fn waits(&self) -> Waits {
        match self.rule {
            Rule::Precedes { within: Some(_) } | Rule::Eventually { within: Some(_) } => {
                Waits::Longest
            }
            Rule::ForbidUntil { .. } => Waits::Shortest,
            _ => Waits::Irrelevant,
        }
    }

    /// The bound elapsed time is compared with, and the cap it is tracked to.
    pub(super) const fn bound(&self) -> Option<(u64, u64)> {
        match self.rule {
            Rule::Precedes {
                within: Some(limit),
            }
            | Rule::Eventually {
                within: Some(limit),
            } => Some((limit, limit.saturating_add(1))),
            Rule::ForbidUntil { elapsed } => Some((elapsed, elapsed)),
            _ => None,
        }
    }

    pub(super) fn advance(&self, from: Monitor, waited: u64, truths: Truths) -> Advance {
        let mut monitor = from;
        if let (true, Some((_, cap))) = (monitor.open, self.bound()) {
            monitor.elapsed = monitor.elapsed.saturating_add(waited).min(cap);
        }
        let holds = |slot: usize, phase: Phase| {
            truths.get(slot) == Some(&Truth::Holds)
                && self.predicates.get(slot).map(Predicate::phase) == Some(phase)
        };
        let mut bad = false;
        let mut relevant = false;
        match self.rule {
            Rule::Explore => relevant = true,
            Rule::Never => {
                relevant = truths.first() != Some(&Truth::Unseen);
                bad = truths.first() == Some(&Truth::Holds);
            }
            Rule::Always => {
                relevant = truths.first() != Some(&Truth::Unseen);
                bad = truths.first() == Some(&Truth::Fails);
            }
            Rule::NeverAfter => {
                for phase in PHASES {
                    bad |= monitor.open && holds(0, phase);
                    monitor.open |= holds(1, phase);
                }
                relevant = monitor.open;
            }
            Rule::Precedes { within } => {
                for phase in PHASES {
                    if holds(1, phase) {
                        relevant = true;
                        bad |= !monitor.open || within.is_some_and(|limit| monitor.elapsed > limit);
                    }
                    if holds(0, phase) {
                        monitor = Monitor {
                            open: true,
                            elapsed: 0,
                        };
                    }
                }
            }
            Rule::ForbidUntil { elapsed } => {
                for phase in PHASES {
                    if monitor.open && holds(1, phase) {
                        relevant = true;
                        bad |= monitor.elapsed < elapsed;
                    }
                    if holds(0, phase) {
                        monitor = Monitor {
                            open: true,
                            elapsed: 0,
                        };
                    }
                }
            }
            Rule::Eventually { within } => {
                bad = monitor.open && within.is_some_and(|limit| monitor.elapsed > limit);
                for phase in PHASES {
                    if holds(1, phase) {
                        monitor = Monitor::default();
                    } else if holds(0, phase) && !monitor.open {
                        monitor = Monitor {
                            open: true,
                            elapsed: 0,
                        };
                    }
                }
                relevant = monitor.open;
            }
        }
        Advance {
            monitor,
            bad,
            relevant,
        }
    }
}
