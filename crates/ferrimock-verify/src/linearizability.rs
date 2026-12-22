//! Pure-Rust WGL + P-compositionality linearizability & concurrent protocol-law checker.
//!
//! Implements **Horn & Kroening (2015) P-Compositionality** combined with
//! **Lowe (2017) Memoized Wing-Gong (WGL) / Porcupine** search in 100% safe Rust:
//! - Partitioning by `SequentialSpec::partition_key` decomposes histories across
//!   independent keys/entities/sessions so each partition runs independently.
//! - Arena doubly-linked list gives O(1) lift/unlift during iterative DFS
//!   backtracking with zero per-step heap allocations.
//! - Compact `u128` bitset fast path (`m <= 128`) with `Vec<u64>` fallback
//!   memoizes `(linearized_mask, state_hash)` states.
//! - Operations whose outcome the client never learned are *pending*: they may
//!   take effect at any moment after they were issued, or never.
//! - On violation, runs delta-debugging (`ddmin`) to shrink the failing partition
//!   down to a minimal conflicting subset and renders an ASCII interval timeline.
//!
//! The live driver samples schedules. Finding no violation says the schedules it
//! happened to produce were linearizable, not that the server has no race.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Debug, Write as _};
use std::hash::Hash;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrimock::spec::infer::openapi::document::OperationTable;
use http::Method;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use tokio::sync::Barrier;

use crate::differential::{
    BodyPlan, CrudResourceGroup, DiffMode, DiscoveredOp, HttpObservation, LiveSession, Reply,
    create_resource, fresh_parents, group_crud_resources, operations_from_tables,
};
use crate::report::{CheckOutcome, CheckReport};
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict, TraceStep,
};

/// Sentinel arena index representing a null doubly-linked-list pointer.
const NONE_IDX: usize = usize::MAX;

/// A sequential specification for an abstract concurrent object or HTTP protocol law.
pub trait SequentialSpec: Send + Sync {
    /// Abstract sequential state of one partition.
    type State: Clone + Eq + Hash;
    /// Operation input (request parameters).
    type Input: Clone + Debug;
    /// Operation output (observed response).
    type Output: Clone + Debug;
    /// P-compositionality partition key (e.g. `(entity, id)`, `(endpoint, idempotency_key)`).
    type PartitionKey: Eq + Hash + Clone;

    /// Initial state for a fresh partition.
    fn init(&self) -> Self::State;

    /// Extract the independent partition key for P-compositional decomposition.
    fn partition_key(&self, input: &Self::Input) -> Self::PartitionKey;

    /// Deterministic sequential transition: return `Some(next_state)` if `(input, output)`
    /// is valid from `state`, or `None` if it violates the sequential specification.
    fn step(
        &self,
        state: &Self::State,
        input: &Self::Input,
        output: &Self::Output,
    ) -> Option<Self::State>;

    /// States that may hold after `input` took effect without its response being
    /// seen. The unchanged state need not be listed: a pending operation may
    /// always have had no effect. `None` (the default) means the specification
    /// cannot tell, which makes histories with pending operations undecidable.
    fn apply_unobserved(
        &self,
        _state: &Self::State,
        _input: &Self::Input,
    ) -> Option<Vec<Self::State>> {
        None
    }

    /// Human-readable one-line description of an operation for ASCII timelines and diagnostics.
    fn describe_op(&self, input: &Self::Input, output: &Self::Output) -> String;

    /// Whether an operation with this response changes nothing, whatever state it
    /// is linearized in. The search places such operations as early as real time
    /// allows and never reconsiders. Leaving this `false` only costs time; a
    /// write that happens to repeat the current value is *not* one, because at a
    /// later point it could have undone another write.
    fn only_observes(&self, _input: &Self::Input, _output: &Self::Output) -> bool {
        false
    }

    /// Description of an operation that never got a response.
    fn describe_pending(&self, input: &Self::Input) -> String {
        format!("{input:?} -> no response")
    }

    /// Optional human-readable label for a partition key.
    fn describe_partition(&self, _key: &Self::PartitionKey) -> String {
        "partition".to_string()
    }
}

/// A single timed operation invocation observed in a concurrent history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedOp<I, O> {
    /// Unique identifier for this operation within the history.
    pub op_id: u32,
    /// Client / worker thread identifier that issued this operation.
    pub client_id: u16,
    /// Monotonic invocation timestamp in nanoseconds.
    pub call_ns: u64,
    /// Monotonic completion timestamp in nanoseconds (`ret_ns >= call_ns`).
    pub ret_ns: u64,
    /// Operation input.
    pub input: I,
    /// Observed operation output.
    pub output: O,
}

/// An operation that was issued but whose outcome is unknown: the connection
/// broke, the client timed out, or the server failed part-way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingOp<I> {
    /// Unique identifier for this operation within the history.
    pub op_id: u32,
    /// Client / worker thread identifier that issued this operation.
    pub client_id: u16,
    /// Monotonic invocation timestamp in nanoseconds.
    pub call_ns: u64,
    /// Operation input.
    pub input: I,
}

/// Limits for the WGL search and for the live driver that feeds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinearizabilityConfig {
    /// Maximum DFS step evaluations per partition before returning [`LinearizabilityOutcome::Unknown`].
    pub step_budget: usize,
    /// Wall-clock timeout in milliseconds before returning [`LinearizabilityOutcome::Unknown`].
    pub timeout_ms: u64,
    /// Concurrent rounds the live driver runs per endpoint and protocol law.
    pub rounds: usize,
    /// Endpoints the live driver exercises per protocol law; the ones beyond it
    /// are named in an `Unchecked` finding.
    pub max_endpoints: usize,
}

impl Default for LinearizabilityConfig {
    fn default() -> Self {
        Self {
            step_budget: 500_000,
            timeout_ms: 5_000,
            rounds: 4,
            max_endpoints: 64,
        }
    }
}

/// Result of checking linearizability of a concurrent history against a [`SequentialSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinearizabilityOutcome {
    /// History is linearizable; `witness_order` lists `op_id`s in a valid linearization order.
    Linearizable { witness_order: Vec<u32> },
    /// History is NOT linearizable; includes the failing partition, minimal conflicting `op_id`s,
    /// explanation, and an ASCII interval timeline.
    NonLinearizable {
        partition: String,
        minimal_ops: Vec<u32>,
        explanation: String,
        timeline_ascii: String,
    },
    /// Search exceeded `step_budget` or `timeout_ms` before deciding.
    Unknown {
        explored_states: usize,
        elapsed_ms: u64,
    },
}

// ============================================================================
// Compact Linearized BitSet (u128 fast path + Vec<u64> fallback)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum LinearizedBits {
    Small(u128),
    Large(Vec<u64>),
}

impl LinearizedBits {
    fn new(op_count: usize) -> Self {
        if op_count <= 128 {
            Self::Small(0)
        } else {
            Self::Large(vec![0u64; op_count.div_ceil(64)])
        }
    }

    fn set(&mut self, bit: usize) {
        match self {
            Self::Small(mask) => {
                if bit < 128 {
                    *mask |= 1u128 << bit;
                }
            }
            Self::Large(words) => {
                if let Some(word) = words.get_mut(bit / 64) {
                    *word |= 1u64 << (bit % 64);
                }
            }
        }
    }

    fn clear(&mut self, bit: usize) {
        match self {
            Self::Small(mask) => {
                if bit < 128 {
                    *mask &= !(1u128 << bit);
                }
            }
            Self::Large(words) => {
                if let Some(word) = words.get_mut(bit / 64) {
                    *word &= !(1u64 << (bit % 64));
                }
            }
        }
    }
}

// ============================================================================
// Arena Doubly-Linked List + Iterative Memoized WGL Search
// ============================================================================

/// One operation as the search sees it: `ret_ns` and `output` are absent when
/// the client never learned what happened.
struct HistoryOp<'a, S: SequentialSpec> {
    op_id: u32,
    client_id: u16,
    call_ns: u64,
    ret_ns: Option<u64>,
    input: &'a S::Input,
    output: Option<&'a S::Output>,
}

impl<S: SequentialSpec> Clone for HistoryOp<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: SequentialSpec> Copy for HistoryOp<'_, S> {}

impl<'a, S: SequentialSpec> HistoryOp<'a, S> {
    fn completed(op: &'a TimedOp<S::Input, S::Output>) -> Self {
        Self {
            op_id: op.op_id,
            client_id: op.client_id,
            call_ns: op.call_ns,
            ret_ns: Some(op.ret_ns.max(op.call_ns)),
            input: &op.input,
            output: Some(&op.output),
        }
    }

    fn pending(op: &'a PendingOp<S::Input>) -> Self {
        Self {
            op_id: op.op_id,
            client_id: op.client_id,
            call_ns: op.call_ns,
            ret_ns: None,
            input: &op.input,
            output: None,
        }
    }

    fn in_flight(self) -> Self {
        Self {
            ret_ns: None,
            output: None,
            ..self
        }
    }

    fn without_real_time(self) -> Self {
        Self {
            call_ns: 0,
            ret_ns: self.ret_ns.map(|_| 1),
            ..self
        }
    }

    fn describe(&self, spec: &S) -> String {
        self.output.map_or_else(
            || spec.describe_pending(self.input),
            |output| spec.describe_op(self.input, output),
        )
    }

    /// States reachable by taking this operation's effect now, or `None` when
    /// the specification cannot model an unobserved outcome.
    fn successors(&self, spec: &S, state: &S::State) -> Option<Vec<S::State>> {
        if let Some(output) = self.output {
            return Some(spec.step(state, self.input, output).into_iter().collect());
        }
        let mut next = spec.apply_unobserved(state, self.input)?;
        next.retain(|s| s != state);
        Some(next)
    }
}

#[derive(Debug, Clone, Copy)]
struct ArenaNode {
    prev: usize,
    next: usize,
    match_idx: usize,
    op_idx: usize,
    is_call: bool,
}

struct SearchFrame<St> {
    call_node: usize,
    saved_state: St,
    op_idx: usize,
    option: usize,
    /// An operation that only observes can always be linearized as early as
    /// real time allows, so it never needs a second try.
    forced: bool,
}

enum PartitionSearchResult {
    Linearizable(Vec<usize>),
    NonLinearizable,
    Unknown { explored_states: usize },
}

impl PartitionSearchResult {
    const fn is_linearizable(&self) -> bool {
        matches!(self, Self::Linearizable(_))
    }

    const fn is_violation(&self) -> bool {
        matches!(self, Self::NonLinearizable)
    }
}

fn build_event_arena<S: SequentialSpec>(ops: &[HistoryOp<'_, S>]) -> Vec<ArenaNode> {
    // (timestamp, kind: 0 = Call, 1 = Return, op_id, local_op_idx)
    let mut events: Vec<(u64, u8, u32, usize)> = Vec::with_capacity(ops.len().saturating_mul(2));
    for (local_idx, op) in ops.iter().enumerate() {
        events.push((op.call_ns, 0, op.op_id, local_idx));
        if let Some(ret_ns) = op.ret_ns {
            events.push((ret_ns, 1, op.op_id, local_idx));
        }
    }
    // On timestamp ties a Call precedes a Return, so touching intervals overlap.
    events.sort_unstable();

    let total_nodes = events.len() + 1;
    let mut arena = Vec::with_capacity(total_nodes);
    arena.push(ArenaNode {
        prev: NONE_IDX,
        next: if events.is_empty() { NONE_IDX } else { 1 },
        match_idx: NONE_IDX,
        op_idx: 0,
        is_call: false,
    });

    let mut call_positions = vec![NONE_IDX; ops.len()];
    for (pos, &(_ts, kind, _op_id, local_idx)) in events.iter().enumerate() {
        let arena_idx = pos + 1;
        let is_call = kind == 0;
        let mut match_idx = NONE_IDX;
        if is_call {
            if let Some(slot) = call_positions.get_mut(local_idx) {
                *slot = arena_idx;
            }
        } else if let Some(&c_idx) = call_positions.get(local_idx) {
            match_idx = c_idx;
            if let Some(call_node) = arena.get_mut(c_idx) {
                let call_node: &mut ArenaNode = call_node;
                call_node.match_idx = arena_idx;
            }
        }
        arena.push(ArenaNode {
            prev: pos,
            next: if arena_idx + 1 < total_nodes {
                arena_idx + 1
            } else {
                NONE_IDX
            },
            match_idx,
            op_idx: local_idx,
            is_call,
        });
    }

    arena
}

#[inline]
fn unlink_node(arena: &mut [ArenaNode], idx: usize) {
    let Some((prev, next)) = arena.get(idx).map(|n| (n.prev, n.next)) else {
        return;
    };
    if let Some(p) = arena.get_mut(prev) {
        p.next = next;
    }
    if let Some(n) = arena.get_mut(next) {
        n.prev = prev;
    }
}

#[inline]
fn relink_node(arena: &mut [ArenaNode], idx: usize) {
    let Some((prev, next)) = arena.get(idx).map(|n| (n.prev, n.next)) else {
        return;
    };
    if let Some(p) = arena.get_mut(prev) {
        p.next = idx;
    }
    if let Some(n) = arena.get_mut(next) {
        n.prev = idx;
    }
}

#[inline]
fn lift_pair(arena: &mut [ArenaNode], call_idx: usize) {
    let ret_idx = arena.get(call_idx).map_or(NONE_IDX, |n| n.match_idx);
    unlink_node(arena, call_idx);
    if ret_idx != NONE_IDX {
        unlink_node(arena, ret_idx);
    }
}

#[inline]
fn unlift_pair(arena: &mut [ArenaNode], call_idx: usize) {
    let ret_idx = arena.get(call_idx).map_or(NONE_IDX, |n| n.match_idx);
    if ret_idx != NONE_IDX {
        relink_node(arena, ret_idx);
    }
    relink_node(arena, call_idx);
}

struct Search<'s, 'a, S: SequentialSpec> {
    spec: &'s S,
    ops: &'s [HistoryOp<'a, S>],
    arena: Vec<ArenaNode>,
    state: S::State,
    linearized: LinearizedBits,
    visited: FxHashSet<(LinearizedBits, S::State)>,
    stack: Vec<SearchFrame<S::State>>,
    /// Completed operations not linearized yet; pending ones are optional.
    remaining: usize,
    explored: usize,
}

impl<'s, 'a, S: SequentialSpec> Search<'s, 'a, S> {
    fn new(spec: &'s S, ops: &'s [HistoryOp<'a, S>]) -> Self {
        Self {
            spec,
            ops,
            arena: build_event_arena(ops),
            state: spec.init(),
            linearized: LinearizedBits::new(ops.len()),
            visited: FxHashSet::default(),
            stack: Vec::with_capacity(ops.len()),
            remaining: ops.iter().filter(|op| op.output.is_some()).count(),
            explored: 0,
        }
    }

    fn head(&self) -> usize {
        self.arena.first().map_or(NONE_IDX, |n| n.next)
    }

    /// Linearize the operation at `call_node`; `false` when that configuration
    /// was already explored without success.
    fn advance(&mut self, call_node: usize, option: usize, next: S::State, forced: bool) -> bool {
        let Some(op_idx) = self.arena.get(call_node).map(|n| n.op_idx) else {
            return false;
        };
        let mut bits = self.linearized.clone();
        bits.set(op_idx);
        if !self.visited.insert((bits.clone(), next.clone())) {
            return false;
        }
        self.stack.push(SearchFrame {
            call_node,
            saved_state: std::mem::replace(&mut self.state, next),
            op_idx,
            option,
            forced,
        });
        self.linearized = bits;
        lift_pair(&mut self.arena, call_node);
        if self.is_completed(op_idx) {
            self.remaining = self.remaining.saturating_sub(1);
        }
        true
    }

    /// Undo choices up to and including the last one with an alternative, and
    /// return where to resume.
    fn backtrack(&mut self) -> Option<(usize, usize)> {
        while let Some(frame) = self.stack.pop() {
            unlift_pair(&mut self.arena, frame.call_node);
            self.linearized.clear(frame.op_idx);
            self.state = frame.saved_state;
            if self.is_completed(frame.op_idx) {
                self.remaining += 1;
            }
            if !frame.forced {
                return Some((frame.call_node, frame.option + 1));
            }
        }
        None
    }

    fn is_completed(&self, op_idx: usize) -> bool {
        self.ops.get(op_idx).is_some_and(|op| op.output.is_some())
    }

    fn find_forced(&mut self) -> Option<usize> {
        let mut entry = self.head();
        while let Some(node) = self.arena.get(entry).copied()
            && node.is_call
        {
            if let Some(op) = self.ops.get(node.op_idx)
                && let Some(output) = op.output
                && self.spec.only_observes(op.input, output)
            {
                self.explored += 1;
                if self.spec.step(&self.state, op.input, output).as_ref() == Some(&self.state) {
                    return Some(entry);
                }
            }
            entry = node.next;
        }
        None
    }

    fn run(mut self, step_budget: usize, deadline: Instant) -> PartitionSearchResult {
        let mut resume: Option<(usize, usize)> = None;
        let mut next_clock_check = 1_024usize;
        loop {
            if self.remaining == 0 {
                return PartitionSearchResult::Linearizable(
                    self.stack.iter().map(|f| f.op_idx).collect(),
                );
            }
            if self.explored > step_budget {
                return self.undecided();
            }
            if self.explored >= next_clock_check {
                next_clock_check = self.explored + 1_024;
                if Instant::now() >= deadline {
                    return self.undecided();
                }
            }

            let (mut entry, mut option) = if let Some(at) = resume.take() {
                at
            } else {
                if let Some(node) = self.find_forced() {
                    let state = self.state.clone();
                    if !self.advance(node, 0, state, true) {
                        let Some(at) = self.backtrack() else {
                            return PartitionSearchResult::NonLinearizable;
                        };
                        resume = Some(at);
                    }
                    continue;
                }
                (self.head(), 0)
            };

            let mut advanced = false;
            while let Some(node) = self.arena.get(entry).copied()
                && node.is_call
            {
                let Some(op) = self.ops.get(node.op_idx).copied() else {
                    break;
                };
                self.explored += 1;
                let Some(successors) = op.successors(self.spec, &self.state) else {
                    return self.undecided();
                };
                for (idx, next) in successors.into_iter().enumerate().skip(option) {
                    if self.advance(entry, idx, next, false) {
                        advanced = true;
                        break;
                    }
                }
                if advanced {
                    break;
                }
                option = 0;
                entry = node.next;
            }
            if !advanced {
                let Some(at) = self.backtrack() else {
                    return PartitionSearchResult::NonLinearizable;
                };
                resume = Some(at);
            }
        }
    }

    const fn undecided(&self) -> PartitionSearchResult {
        PartitionSearchResult::Unknown {
            explored_states: self.explored,
        }
    }
}

/// Shrinks a failing partition while keeping what makes it fail.
///
/// The history is first cut at the earliest moment it stops being
/// linearizable; operations still running at that moment count as pending, so
/// a value read from a write that had not returned yet is not mistaken for a
/// value nobody wrote. The cut is then reduced under one of two conditions:
/// when the operations do have a valid order once real time is ignored, every
/// candidate must keep one (which keeps the writer of a stale value next to
/// the read that returned it); otherwise removing some single other operation
/// must still repair the history if it did so before.
struct Minimizer<'s, 'a, S: SequentialSpec> {
    spec: &'s S,
    step_budget: usize,
    deadline: Instant,
    pending: Vec<HistoryOp<'a, S>>,
}

impl<'a, S: SequentialSpec> Minimizer<'_, 'a, S> {
    fn check(&self, ops: &[HistoryOp<'a, S>]) -> PartitionSearchResult {
        if Instant::now() >= self.deadline {
            return PartitionSearchResult::Unknown { explored_states: 0 };
        }
        let mut all = ops.to_vec();
        all.extend_from_slice(&self.pending);
        Search::new(self.spec, &all).run(self.step_budget, self.deadline)
    }

    fn check_without_real_time(&self, ops: &[HistoryOp<'a, S>]) -> PartitionSearchResult {
        let relaxed: Vec<_> = ops
            .iter()
            .chain(&self.pending)
            .map(|op| op.without_real_time())
            .collect();
        if Instant::now() >= self.deadline {
            return PartitionSearchResult::Unknown { explored_states: 0 };
        }
        Search::new(self.spec, &relaxed).run(self.step_budget, self.deadline)
    }

    /// Whether dropping one operation other than the last repairs the history.
    fn has_repair(&self, ops: &[HistoryOp<'a, S>]) -> bool {
        (0..ops.len().saturating_sub(1)).any(|skip| {
            let mut rest = ops.to_vec();
            rest.remove(skip);
            self.check(&rest).is_linearizable()
        })
    }

    fn minimize(&mut self, history: &[HistoryOp<'a, S>]) -> Vec<HistoryOp<'a, S>> {
        let mut completed: Vec<_> = history
            .iter()
            .copied()
            .filter(|op| op.ret_ns.is_some())
            .collect();
        completed.sort_by_key(|op| (op.ret_ns, op.call_ns, op.op_id));
        self.pending = history
            .iter()
            .copied()
            .filter(|op| op.ret_ns.is_none())
            .collect();
        let models_pending = completed.first().is_some_and(|op| {
            self.spec
                .apply_unobserved(&self.spec.init(), op.input)
                .is_some()
        });

        if models_pending {
            let lost = self.pending.clone();
            let cut = |count: usize| {
                let end = completed
                    .get(count.saturating_sub(1))
                    .and_then(|op| op.ret_ns);
                let mut running = lost.clone();
                running.extend(
                    completed
                        .iter()
                        .skip(count)
                        .filter(|op| Some(op.call_ns) <= end)
                        .map(|op| op.in_flight()),
                );
                running
            };
            let (mut lo, mut hi) = (1usize, completed.len());
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                self.pending = cut(mid);
                match self.check(completed.get(..mid).unwrap_or(&completed)) {
                    PartitionSearchResult::NonLinearizable => hi = mid,
                    PartitionSearchResult::Linearizable(_) => lo = mid + 1,
                    PartitionSearchResult::Unknown { .. } => break,
                }
            }
            self.pending = cut(hi);
            completed.truncate(hi);
        }

        let Some((trigger, prefix)) = completed.split_last() else {
            return completed;
        };
        let with_trigger = |ops: &[HistoryOp<'a, S>]| {
            let mut all = ops.to_vec();
            all.push(*trigger);
            all
        };
        let has_order_without_time = match self.check_without_real_time(&completed) {
            PartitionSearchResult::Linearizable(_) => true,
            PartitionSearchResult::NonLinearizable => false,
            PartitionSearchResult::Unknown { .. } => return completed,
        };
        let needs_repair = !has_order_without_time && self.has_repair(&completed);
        let keeps_cause = |ops: &[HistoryOp<'a, S>]| {
            let all = with_trigger(ops);
            self.check(&all).is_violation()
                && if has_order_without_time {
                    self.check_without_real_time(&all).is_linearizable()
                } else {
                    !needs_repair || self.has_repair(&all)
                }
        };

        let mut kept = with_trigger(&ddmin(prefix, keeps_cause));

        // An operation that was still running is only worth showing when the
        // surviving ones need it to have any order at all.
        if has_order_without_time {
            let mut idx = 0usize;
            while idx < self.pending.len() {
                let dropped = self.pending.remove(idx);
                if !self.check_without_real_time(&kept).is_linearizable() {
                    self.pending.insert(idx, dropped);
                    idx += 1;
                }
            }
            for op in &self.pending {
                kept.extend(history.iter().copied().find(|h| h.op_id == op.op_id));
            }
        }
        kept
    }
}

/// Zeller's `ddmin` followed by a one-by-one pass, so the result is 1-minimal
/// with respect to `keep`.
fn ddmin<T: Copy>(items: &[T], keep: impl Fn(&[T]) -> bool) -> Vec<T> {
    if items.is_empty() || keep(&[]) {
        return Vec::new();
    }
    let mut current = items.to_vec();
    let mut parts = 2usize;
    while current.len() > 1 {
        let size = current.len().div_ceil(parts);
        let mut reduced = None;
        for start in (0..current.len()).step_by(size) {
            let end = (start + size).min(current.len());
            let chunk: Vec<T> = current.iter().copied().take(end).skip(start).collect();
            let mut rest = current.clone();
            rest.drain(start..end);
            if chunk.len() < current.len() && keep(&chunk) {
                reduced = Some((chunk, 2));
                break;
            }
            if keep(&rest) {
                reduced = Some((rest, parts.saturating_sub(1).max(2)));
                break;
            }
        }
        if let Some((next, next_parts)) = reduced {
            current = next;
            parts = next_parts;
        } else if parts < current.len() {
            parts = parts.saturating_mul(2).min(current.len());
        } else {
            break;
        }
    }
    current
}

/// Render a crisp ASCII interval timeline for a slice of timed operations.
#[must_use]
pub fn render_timeline_ascii<S: SequentialSpec>(
    spec: &S,
    partition_label: &str,
    ops: &[&TimedOp<S::Input, S::Output>],
) -> String {
    let history: Vec<HistoryOp<'_, S>> = ops.iter().map(|op| HistoryOp::completed(op)).collect();
    render_history(spec, partition_label, &history)
}

fn render_history<S: SequentialSpec>(
    spec: &S,
    partition_label: &str,
    ops: &[HistoryOp<'_, S>],
) -> String {
    const AXIS_WIDTH: usize = 40;

    if ops.is_empty() {
        return format!("Timeline (partition: {partition_label}, 0 ops)\n");
    }

    let mut ordered = ops.to_vec();
    ordered.sort_by_key(|op| (op.call_ns, op.ret_ns, op.client_id, op.op_id));

    let min_t = ordered.iter().map(|o| o.call_ns).min().unwrap_or(0);
    let max_t = ordered
        .iter()
        .map(|o| o.ret_ns.unwrap_or(o.call_ns))
        .max()
        .unwrap_or(min_t);
    let span = max_t.saturating_sub(min_t).max(1);

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Timeline (partition: {partition_label}, {} minimal conflicting ops):",
        ordered.len()
    );

    for op in &ordered {
        let start_col = scale_ts(op.call_ns.saturating_sub(min_t), span, AXIS_WIDTH - 1);
        let end_col = op.ret_ns.map_or(AXIS_WIDTH, |ret| {
            scale_ts(ret.saturating_sub(min_t), span, AXIS_WIDTH - 1).max(start_col)
        });
        let bar: String = (0..AXIS_WIDTH)
            .map(|col| match col {
                c if c == start_col && c == end_col => '|',
                c if c == start_col => '[',
                c if c == end_col => ']',
                c if c > start_col && c < end_col => '=',
                _ => ' ',
            })
            .collect();
        let _ = writeln!(
            out,
            "  C{:<2} #{:<3} | {bar} | {}",
            op.client_id,
            op.op_id,
            op.describe(spec)
        );
    }

    out
}

fn scale_ts(offset: u64, span: u64, max_col: usize) -> usize {
    let scaled = u128::from(offset).saturating_mul(max_col as u128) / u128::from(span.max(1));
    usize::try_from(scaled).unwrap_or(max_col).min(max_col)
}

/// Check linearizability of a concurrent history `ops` against sequential specification `spec`
/// using Horn & Kroening P-Compositionality and Lowe's memoized WGL search.
#[must_use]
pub fn check_linearizability<S: SequentialSpec>(
    spec: &S,
    ops: &[TimedOp<S::Input, S::Output>],
    cfg: &LinearizabilityConfig,
) -> LinearizabilityOutcome {
    check_linearizability_with_pending(spec, ops, &[], cfg)
}

/// [`check_linearizability`] over a history in which some operations never
/// reported back. Each `pending` operation may have taken effect at any moment
/// after it was issued, or never.
///
/// Every partition gets its own `step_budget` and an equal share of the time
/// left, so one that cannot be decided does not hide a violation in another.
#[must_use]
pub fn check_linearizability_with_pending<S: SequentialSpec>(
    spec: &S,
    ops: &[TimedOp<S::Input, S::Output>],
    pending: &[PendingOp<S::Input>],
    cfg: &LinearizabilityConfig,
) -> LinearizabilityOutcome {
    let start = Instant::now();
    let deadline = start + Duration::from_millis(cfg.timeout_ms);

    let mut index: FxHashMap<S::PartitionKey, usize> = FxHashMap::default();
    let mut partitions: Vec<(S::PartitionKey, Vec<HistoryOp<'_, S>>)> = Vec::new();
    let history = ops
        .iter()
        .map(HistoryOp::completed)
        .chain(pending.iter().map(HistoryOp::pending));
    for op in history {
        let key = spec.partition_key(op.input);
        let slot = *index.entry(key.clone()).or_insert_with(|| {
            partitions.push((key, Vec::new()));
            partitions.len() - 1
        });
        if let Some((_, list)) = partitions.get_mut(slot) {
            list.push(op);
        }
    }

    let mut undecided: Option<usize> = None;
    // (linearization point, partition, position, op_id): merging by point keeps
    // both the per-partition orders and real time.
    let mut global_witness: Vec<(u64, usize, usize, u32)> = Vec::with_capacity(ops.len());

    for (p_idx, (key, part_ops)) in partitions.iter().enumerate() {
        let now = Instant::now();
        let left = u32::try_from(partitions.len() - p_idx).unwrap_or(u32::MAX);
        let share = deadline.saturating_duration_since(now) / left.max(1);
        match Search::new(spec, part_ops).run(cfg.step_budget, now + share) {
            PartitionSearchResult::Linearizable(local_order) => {
                let mut point = 0u64;
                for (pos, local_idx) in local_order.into_iter().enumerate() {
                    if let Some(op) = part_ops.get(local_idx) {
                        point = point.max(op.call_ns);
                        global_witness.push((point, p_idx, pos, op.op_id));
                    }
                }
            }
            PartitionSearchResult::NonLinearizable => {
                let mut minimizer = Minimizer {
                    spec,
                    step_budget: (cfg.step_budget / 4).clamp(10_000, 100_000),
                    deadline: Instant::now() + Duration::from_millis(cfg.timeout_ms.max(250)),
                    pending: Vec::new(),
                };
                let mut minimal = minimizer.minimize(part_ops);
                minimal.sort_by_key(|op| (op.call_ns, op.op_id));
                return non_linearizable(spec, key, part_ops, &minimal);
            }
            PartitionSearchResult::Unknown { explored_states } => {
                undecided = Some(undecided.unwrap_or(0).saturating_add(explored_states));
            }
        }
    }

    if let Some(explored_states) = undecided {
        return LinearizabilityOutcome::Unknown {
            explored_states,
            elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
    }
    global_witness.sort_unstable();
    LinearizabilityOutcome::Linearizable {
        witness_order: global_witness.into_iter().map(|(_, _, _, id)| id).collect(),
    }
}

fn non_linearizable<S: SequentialSpec>(
    spec: &S,
    key: &S::PartitionKey,
    part_ops: &[HistoryOp<'_, S>],
    minimal: &[HistoryOp<'_, S>],
) -> LinearizabilityOutcome {
    let partition = spec.describe_partition(key);
    let summaries: Vec<String> = minimal
        .iter()
        .map(|op| format!("#{} ({})", op.op_id, op.describe(spec)))
        .collect();
    let lost = part_ops.iter().filter(|op| op.output.is_none()).count();
    let considered = if lost == 0 {
        String::new()
    } else {
        format!(" (whether or not {lost} operations without a response took effect)")
    };
    LinearizabilityOutcome::NonLinearizable {
        explanation: format!(
            "no sequential linearization exists for partition `{partition}`{considered} across {} minimal conflicting operations: {}",
            minimal.len(),
            summaries.join("; ")
        ),
        minimal_ops: minimal.iter().map(|op| op.op_id).collect(),
        timeline_ascii: render_history(spec, &partition, minimal),
        partition,
    }
}

// ============================================================================
// Built-In SequentialSpec 1: CrudSpec
// ============================================================================

/// CRUD operation input keyed by `(entity, key)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CrudOp {
    Create {
        entity: String,
        key: String,
        value: String,
    },
    Get {
        entity: String,
        key: String,
    },
    Put {
        entity: String,
        key: String,
        value: String,
    },
    Patch {
        entity: String,
        key: String,
        value: String,
    },
    Delete {
        entity: String,
        key: String,
    },
}

impl CrudOp {
    fn entity_and_key(&self) -> (&str, &str) {
        match self {
            Self::Create { entity, key, .. }
            | Self::Get { entity, key }
            | Self::Put { entity, key, .. }
            | Self::Patch { entity, key, .. }
            | Self::Delete { entity, key } => (entity.as_str(), key.as_str()),
        }
    }
}

/// Observed HTTP response for a [`CrudOp`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CrudResp {
    pub status: u16,
    pub value: Option<String>,
}

/// Sequential state of one `(entity, key)` record under [`CrudSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CrudState {
    Absent,
    Present(String),
    Deleted,
}

/// Strong-consistency CRUD specification keyed by `(entity, key)`.
///
/// Enforces read-your-writes and forbids `CREATE -> DELETE -> GET(200)`
/// Use-After-Free / resurrection.
#[derive(Debug, Clone, Default)]
pub struct CrudSpec;

impl SequentialSpec for CrudSpec {
    type State = CrudState;
    type Input = CrudOp;
    type Output = CrudResp;
    type PartitionKey = (String, String);

    fn init(&self) -> Self::State {
        CrudState::Absent
    }

    fn partition_key(&self, input: &Self::Input) -> Self::PartitionKey {
        let (e, k) = input.entity_and_key();
        (e.to_string(), k.to_string())
    }

    fn step(
        &self,
        state: &Self::State,
        input: &Self::Input,
        output: &Self::Output,
    ) -> Option<Self::State> {
        let status = output.status;
        match input {
            CrudOp::Create { value, .. } => match state {
                CrudState::Absent | CrudState::Deleted => {
                    if status == 200 || status == 201 {
                        let stored = output.value.clone().unwrap_or_else(|| value.clone());
                        if stored == *value || output.value.is_none() {
                            Some(CrudState::Present(stored))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                CrudState::Present(_) => (status == 409).then(|| state.clone()),
            },
            CrudOp::Get { .. } => match state {
                CrudState::Absent | CrudState::Deleted => {
                    (status == 404 || status == 410).then(|| state.clone())
                }
                CrudState::Present(cur) => {
                    if status == 200
                        && output
                            .value
                            .as_deref()
                            .is_none_or(|observed| observed == cur.as_str())
                    {
                        Some(state.clone())
                    } else {
                        None
                    }
                }
            },
            CrudOp::Put { value, .. } => match state {
                CrudState::Absent | CrudState::Deleted => {
                    if status == 200 || status == 201 {
                        Some(CrudState::Present(value.clone()))
                    } else if status == 404 || status == 410 {
                        Some(state.clone())
                    } else {
                        None
                    }
                }
                CrudState::Present(_) => {
                    if status == 200 || status == 204 {
                        Some(CrudState::Present(value.clone()))
                    } else {
                        None
                    }
                }
            },
            CrudOp::Patch { value, .. } => match state {
                CrudState::Present(_) => {
                    if status == 200 || status == 204 {
                        Some(CrudState::Present(value.clone()))
                    } else {
                        None
                    }
                }
                CrudState::Absent | CrudState::Deleted => {
                    (status == 404 || status == 410).then(|| state.clone())
                }
            },
            CrudOp::Delete { .. } => match state {
                CrudState::Present(_) => {
                    if status == 200 || status == 204 {
                        Some(CrudState::Deleted)
                    } else {
                        None
                    }
                }
                CrudState::Absent | CrudState::Deleted => {
                    if matches!(status, 200 | 204 | 404 | 410) {
                        Some(CrudState::Deleted)
                    } else {
                        None
                    }
                }
            },
        }
    }

    fn only_observes(&self, input: &Self::Input, _output: &Self::Output) -> bool {
        matches!(input, CrudOp::Get { .. })
    }

    fn apply_unobserved(
        &self,
        state: &Self::State,
        input: &Self::Input,
    ) -> Option<Vec<Self::State>> {
        let present = matches!(state, CrudState::Present(_));
        Some(match input {
            CrudOp::Create { value, .. } if !present => vec![CrudState::Present(value.clone())],
            CrudOp::Put { value, .. } => vec![CrudState::Present(value.clone())],
            CrudOp::Patch { value, .. } if present => vec![CrudState::Present(value.clone())],
            CrudOp::Delete { .. } => vec![CrudState::Deleted],
            CrudOp::Create { .. } | CrudOp::Get { .. } | CrudOp::Patch { .. } => Vec::new(),
        })
    }

    fn describe_op(&self, input: &Self::Input, output: &Self::Output) -> String {
        let val_suffix = output
            .value
            .as_deref()
            .map_or_else(String::new, |v| format!(" ({v:?})"));
        match input {
            CrudOp::Create { entity, key, value } => {
                format!(
                    "CREATE {entity}/{key} = {value:?} -> {}{val_suffix}",
                    output.status
                )
            }
            CrudOp::Get { entity, key } => {
                format!("GET {entity}/{key} -> {}{val_suffix}", output.status)
            }
            CrudOp::Put { entity, key, value } => {
                format!(
                    "PUT {entity}/{key} = {value:?} -> {}{val_suffix}",
                    output.status
                )
            }
            CrudOp::Patch { entity, key, value } => {
                format!(
                    "PATCH {entity}/{key} = {value:?} -> {}{val_suffix}",
                    output.status
                )
            }
            CrudOp::Delete { entity, key } => {
                format!("DELETE {entity}/{key} -> {}", output.status)
            }
        }
    }

    fn describe_partition(&self, key: &Self::PartitionKey) -> String {
        format!("{}/{}", key.0, key.1)
    }
}

// ============================================================================
// Built-In SequentialSpec 2: IdempotencySpec
// ============================================================================

/// Operation carrying an `Idempotency-Key` and canonical request payload hash.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IdempotencyOp {
    pub endpoint: String,
    pub idempotency_key: String,
    pub payload_hash: u64,
}

/// Observed HTTP status and created/replayed resource identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IdempotencyResp {
    pub status: u16,
    pub resource_id: Option<String>,
}

/// Committed idempotency record for `(endpoint, idempotency_key)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdempotencyRecord {
    pub payload_hash: u64,
    pub status: u16,
    pub resource_id: Option<String>,
}

/// What the server holds for one idempotency key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IdempotencyState {
    /// No request with this key has been committed.
    Fresh,
    /// A request committed and its response was seen.
    Committed(IdempotencyRecord),
    /// A request committed but no client saw the response.
    CommittedUnseen { payload_hash: u64 },
}

/// Enforces HTTP `Idempotency-Key` semantics:
/// - At-most-once resource creation per `(endpoint, idempotency_key)`.
/// - Replays with the same payload hash must return the identical status and resource ID,
///   or `409` while the first request is still being processed.
/// - Replays with a different payload hash must be rejected with `409` or `422`.
/// - `408`, `425`, `429` and `503` refuse a request without applying it.
#[derive(Debug, Clone, Default)]
pub struct IdempotencySpec;

impl SequentialSpec for IdempotencySpec {
    type State = IdempotencyState;
    type Input = IdempotencyOp;
    type Output = IdempotencyResp;
    type PartitionKey = (String, String);

    fn init(&self) -> Self::State {
        IdempotencyState::Fresh
    }

    fn partition_key(&self, input: &Self::Input) -> Self::PartitionKey {
        (input.endpoint.clone(), input.idempotency_key.clone())
    }

    fn step(
        &self,
        state: &Self::State,
        input: &Self::Input,
        output: &Self::Output,
    ) -> Option<Self::State> {
        let success = (200..300).contains(&output.status);
        if matches!(output.status, 408 | 409 | 425 | 429 | 503) {
            return Some(state.clone());
        }
        let committed = || {
            IdempotencyState::Committed(IdempotencyRecord {
                payload_hash: input.payload_hash,
                status: output.status,
                resource_id: output.resource_id.clone(),
            })
        };
        match state {
            IdempotencyState::Fresh => {
                if success {
                    Some(committed())
                } else {
                    // A rejected attempt does not lock the key.
                    matches!(output.status, 400 | 422).then(|| state.clone())
                }
            }
            IdempotencyState::Committed(rec) if input.payload_hash == rec.payload_hash => {
                let same_id = output.resource_id == rec.resource_id;
                let compatible_status =
                    output.status == rec.status || (rec.status == 201 && output.status == 200);
                (same_id && compatible_status).then(|| state.clone())
            }
            IdempotencyState::CommittedUnseen { payload_hash }
                if input.payload_hash == *payload_hash =>
            {
                // The unseen first answer may have been the `201` this one replays.
                success.then(|| {
                    IdempotencyState::Committed(IdempotencyRecord {
                        payload_hash: input.payload_hash,
                        status: if output.status == 200 {
                            201
                        } else {
                            output.status
                        },
                        resource_id: output.resource_id.clone(),
                    })
                })
            }
            IdempotencyState::Committed(_) | IdempotencyState::CommittedUnseen { .. } => {
                (output.status == 422).then(|| state.clone())
            }
        }
    }

    /// Once a key is committed its state is final, so whatever leaves it alone
    /// then would have done so at any later point.
    fn only_observes(&self, _input: &Self::Input, _output: &Self::Output) -> bool {
        true
    }

    fn apply_unobserved(
        &self,
        state: &Self::State,
        input: &Self::Input,
    ) -> Option<Vec<Self::State>> {
        Some(match state {
            IdempotencyState::Fresh => vec![IdempotencyState::CommittedUnseen {
                payload_hash: input.payload_hash,
            }],
            _ => Vec::new(),
        })
    }

    fn describe_op(&self, input: &Self::Input, output: &Self::Output) -> String {
        let id_str = output.resource_id.as_deref().unwrap_or("-");
        format!(
            "POST {} [idem={}, hash={:x}] -> {} (id={id_str})",
            input.endpoint, input.idempotency_key, input.payload_hash, output.status
        )
    }

    fn describe_partition(&self, key: &Self::PartitionKey) -> String {
        format!("{} [idem={}]", key.0, key.1)
    }
}

// ============================================================================
// Built-In SequentialSpec 3: OptimisticCasSpec
// ============================================================================

/// Conditional HTTP operation using `If-Match` / `If-None-Match` ETags.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CasOp {
    Read {
        entity: String,
        key: String,
        if_none_match: Option<String>,
    },
    Write {
        entity: String,
        key: String,
        if_match: Option<String>,
        new_etag: Option<String>,
    },
}

impl CasOp {
    fn entity_and_key(&self) -> (&str, &str) {
        match self {
            Self::Read { entity, key, .. } | Self::Write { entity, key, .. } => {
                (entity.as_str(), key.as_str())
            }
        }
    }
}

/// Observed status and `ETag` header for a [`CasOp`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CasResp {
    pub status: u16,
    pub etag: Option<String>,
}

/// What is known about the current `ETag` of one resource.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CasState {
    Missing,
    Tag(String),
    /// A write took effect without its new tag being seen. `not` is a tag the
    /// resource can no longer have.
    Unseen {
        not: Option<String>,
    },
}

impl CasState {
    /// Whether the current tag can be `tag`.
    fn may_be(&self, tag: &str) -> bool {
        match self {
            Self::Missing => false,
            Self::Tag(current) => current == tag,
            Self::Unseen { not } => not.as_deref() != Some(tag),
        }
    }

    fn is_certainly(&self, tag: &str) -> bool {
        matches!(self, Self::Tag(current) if current == tag)
    }
}

/// Optimistic concurrency control (CAS) specification keyed by `(entity, key)`.
///
/// Concurrent writes carrying `If-Match: e0` permit strictly ONE `2xx` (`e0 -> e1`);
/// all other concurrent writers carrying `e0` MUST receive `412 Precondition Failed`.
/// `Read` with `If-None-Match: e` returns `304` iff the current tag equals `e`.
#[derive(Debug, Clone, Default)]
pub struct OptimisticCasSpec {
    pub initial_etag: Option<String>,
    /// Accept a successful write that keeps its tag. A server that derives the
    /// tag from the content does that when the content did not change, so this
    /// has to be set unless every write carries content of its own.
    pub allow_unchanged_tag: bool,
}

impl OptimisticCasSpec {
    /// Construct a CAS specification whose resource starts at `etag`.
    #[must_use]
    pub fn with_initial_etag(etag: impl Into<String>) -> Self {
        Self {
            initial_etag: Some(etag.into()),
            allow_unchanged_tag: false,
        }
    }

    fn unseen_after(&self, previous: Option<&str>) -> CasState {
        CasState::Unseen {
            not: previous
                .filter(|_| !self.allow_unchanged_tag)
                .map(str::to_string),
        }
    }
}

impl SequentialSpec for OptimisticCasSpec {
    type State = CasState;
    type Input = CasOp;
    type Output = CasResp;
    type PartitionKey = (String, String);

    fn init(&self) -> Self::State {
        self.initial_etag
            .clone()
            .map_or(CasState::Missing, CasState::Tag)
    }

    fn partition_key(&self, input: &Self::Input) -> Self::PartitionKey {
        let (e, k) = input.entity_and_key();
        (e.to_string(), k.to_string())
    }

    fn step(
        &self,
        state: &Self::State,
        input: &Self::Input,
        output: &Self::Output,
    ) -> Option<Self::State> {
        let success = (200..300).contains(&output.status);
        match input {
            CasOp::Read { if_none_match, .. } => {
                if *state == CasState::Missing {
                    return (output.status == 404).then(|| state.clone());
                }
                if output.status == 304 {
                    return if_none_match
                        .as_ref()
                        .filter(|tag| state.may_be(tag))
                        .map(|tag| CasState::Tag(tag.clone()));
                }
                let condition_holds = if_none_match
                    .as_deref()
                    .is_some_and(|tag| state.is_certainly(tag));
                if output.status != 200 || condition_holds {
                    return None;
                }
                match output.etag {
                    Some(ref tag) => state.may_be(tag).then(|| CasState::Tag(tag.clone())),
                    None => Some(state.clone()),
                }
            }
            CasOp::Write {
                if_match, new_etag, ..
            } => {
                if let Some(expected) = if_match {
                    if output.status == 412 {
                        return (!state.is_certainly(expected)).then(|| state.clone());
                    }
                    if !state.may_be(expected) {
                        return None;
                    }
                }
                if !success {
                    return None;
                }
                match output.etag.as_ref().or(new_etag.as_ref()) {
                    Some(tag) if if_match.as_ref() == Some(tag) && !self.allow_unchanged_tag => {
                        None
                    }
                    Some(tag) => Some(CasState::Tag(tag.clone())),
                    None => Some(self.unseen_after(if_match.as_deref())),
                }
            }
        }
    }

    fn only_observes(&self, input: &Self::Input, output: &Self::Output) -> bool {
        matches!(input, CasOp::Read { .. }) || output.status == 412
    }

    fn apply_unobserved(
        &self,
        state: &Self::State,
        input: &Self::Input,
    ) -> Option<Vec<Self::State>> {
        Some(match input {
            CasOp::Write { if_match, .. }
                if if_match.as_ref().is_none_or(|tag| state.may_be(tag)) =>
            {
                vec![self.unseen_after(if_match.as_deref())]
            }
            CasOp::Read { .. } | CasOp::Write { .. } => Vec::new(),
        })
    }

    fn describe_op(&self, input: &Self::Input, output: &Self::Output) -> String {
        let out_tag = output.etag.as_deref().unwrap_or("-");
        match input {
            CasOp::Read {
                entity,
                key,
                if_none_match,
            } => match if_none_match {
                Some(inm) => format!(
                    "GET {entity}/{key} [If-None-Match: {inm}] -> {} (etag={out_tag})",
                    output.status
                ),
                None => format!("GET {entity}/{key} -> {} (etag={out_tag})", output.status),
            },
            CasOp::Write {
                entity,
                key,
                if_match,
                ..
            } => match if_match {
                Some(im) => format!(
                    "PUT {entity}/{key} [If-Match: {im}] -> {} (etag={out_tag})",
                    output.status
                ),
                None => format!("PUT {entity}/{key} -> {} (etag={out_tag})", output.status),
            },
        }
    }

    fn describe_partition(&self, key: &Self::PartitionKey) -> String {
        format!("{}/{}", key.0, key.1)
    }
}

// ============================================================================
// Built-In SequentialSpec 4: BoundedStalenessSpec<S>
// ============================================================================

/// Wrapper attaching `client_id` and read/write classification to any inner operation
/// for [`BoundedStalenessSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BoundedOp<I> {
    pub client_id: u16,
    pub is_read: bool,
    pub inner: I,
}

/// Committed version window + per-client monotonic read floor for [`BoundedStalenessSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BoundedStalenessState<St> {
    /// Sliding window of up to `max_lag + 1` recent `(version, state)` snapshots.
    pub history: Vec<(u64, St)>,
    /// Monotonic version of the latest committed state.
    pub latest_version: u64,
    /// Per-client minimum observable version (enforces Monotonic Reads & Read-Your-Writes).
    pub client_floor: BTreeMap<u16, u64>,
}

/// Bounded-staleness wrapper over any [`SequentialSpec`].
///
/// Reads may observe any of the last `max_lag + 1` committed states while strictly
/// enforcing per-client **Monotonic Reads** (once a client observes version `v`, it
/// may never subsequently observe a version `< v`).
#[derive(Debug, Clone)]
pub struct BoundedStalenessSpec<S> {
    pub inner: S,
    pub max_lag: usize,
}

impl<S> BoundedStalenessSpec<S> {
    /// Wrap `inner` allowing reads up to `max_lag` writes behind the latest state.
    #[must_use]
    pub const fn new(inner: S, max_lag: usize) -> Self {
        Self { inner, max_lag }
    }
}

impl<S: SequentialSpec> BoundedStalenessSpec<S> {
    /// Append a snapshot. Writes that change nothing leave the window alone, so
    /// a refused write never evicts a state a lagging reader may still see.
    fn commit_unacknowledged(
        &self,
        state: &BoundedStalenessState<S::State>,
        next_inner: S::State,
    ) -> BoundedStalenessState<S::State> {
        let mut next = state.clone();
        if next.history.last().is_some_and(|(_, s)| *s == next_inner) {
            return next;
        }
        next.latest_version = next.latest_version.saturating_add(1);
        next.history.push((next.latest_version, next_inner));
        let window = self.max_lag.saturating_add(1);
        let excess = next.history.len().saturating_sub(window);
        next.history.drain(0..excess);
        next
    }

    fn commit(
        &self,
        state: &BoundedStalenessState<S::State>,
        client_id: u16,
        next_inner: S::State,
    ) -> BoundedStalenessState<S::State> {
        let mut next = self.commit_unacknowledged(state, next_inner);
        if next.latest_version != state.latest_version {
            next.client_floor.insert(client_id, next.latest_version);
        }
        next
    }
}

impl<S: SequentialSpec> SequentialSpec for BoundedStalenessSpec<S> {
    type State = BoundedStalenessState<S::State>;
    type Input = BoundedOp<S::Input>;
    type Output = S::Output;
    type PartitionKey = S::PartitionKey;

    fn init(&self) -> Self::State {
        BoundedStalenessState {
            history: vec![(0, self.inner.init())],
            latest_version: 0,
            client_floor: BTreeMap::new(),
        }
    }

    fn partition_key(&self, input: &Self::Input) -> Self::PartitionKey {
        self.inner.partition_key(&input.inner)
    }

    fn step(
        &self,
        state: &Self::State,
        input: &Self::Input,
        output: &Self::Output,
    ) -> Option<Self::State> {
        if input.is_read {
            let floor = state
                .client_floor
                .get(&input.client_id)
                .copied()
                .unwrap_or(0);
            // Pick the earliest committed state in the window with version >= client floor
            // that validates the read (maximizing monotonicity headroom for future reads).
            for (ver, snap) in &state.history {
                if *ver < floor {
                    continue;
                }
                if self.inner.step(snap, &input.inner, output).is_some() {
                    let mut next = state.clone();
                    next.client_floor.insert(input.client_id, *ver);
                    return Some(next);
                }
            }
            None
        } else {
            let (_, latest_snap) = state.history.last()?;
            let next_inner = self.inner.step(latest_snap, &input.inner, output)?;
            Some(self.commit(state, input.client_id, next_inner))
        }
    }

    fn only_observes(&self, input: &Self::Input, _output: &Self::Output) -> bool {
        input.is_read
    }

    fn apply_unobserved(
        &self,
        state: &Self::State,
        input: &Self::Input,
    ) -> Option<Vec<Self::State>> {
        if input.is_read {
            return Some(Vec::new());
        }
        let (_, latest_snap) = state.history.last()?;
        Some(
            self.inner
                .apply_unobserved(latest_snap, &input.inner)?
                .into_iter()
                .map(|next| self.commit_unacknowledged(state, next))
                .collect(),
        )
    }

    fn describe_op(&self, input: &Self::Input, output: &Self::Output) -> String {
        let kind = if input.is_read { "R" } else { "W" };
        format!(
            "[C{} {kind}] {}",
            input.client_id,
            self.inner.describe_op(&input.inner, output)
        )
    }

    fn describe_partition(&self, key: &Self::PartitionKey) -> String {
        self.inner.describe_partition(key)
    }
}

// ============================================================================
// Built-In SequentialSpec 5: PaginationSpec
// ============================================================================

/// Page fetch operation on a collection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PaginationOp {
    pub collection: String,
    pub cursor: Option<String>,
    pub limit: usize,
}

/// Page response containing item IDs, optional next cursor, and optional total count.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PaginationResp {
    pub status: u16,
    pub items: Vec<String>,
    pub next_cursor: Option<String>,
    pub total: Option<usize>,
}

/// Sequential state tracking seen items, visited cursors, and agreed total count.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PaginationState {
    pub seen_items: BTreeSet<String>,
    pub seen_cursors: BTreeSet<String>,
    pub expected_total: Option<usize>,
    pub terminated: bool,
}

/// Enforces pagination laws:
/// - `items.len() <= limit`
/// - Disjoint pages (no duplicate item IDs across pages)
/// - Exact total agreement across pages and on terminal page (`next_cursor == None`)
/// - Non-looping cursor termination (no repeated cursor tokens)
#[derive(Debug, Clone, Default)]
pub struct PaginationSpec;

impl SequentialSpec for PaginationSpec {
    type State = PaginationState;
    type Input = PaginationOp;
    type Output = PaginationResp;
    type PartitionKey = String;

    fn init(&self) -> Self::State {
        PaginationState {
            seen_items: BTreeSet::new(),
            seen_cursors: BTreeSet::new(),
            expected_total: None,
            terminated: false,
        }
    }

    fn partition_key(&self, input: &Self::Input) -> Self::PartitionKey {
        input.collection.clone()
    }

    fn step(
        &self,
        state: &Self::State,
        input: &Self::Input,
        output: &Self::Output,
    ) -> Option<Self::State> {
        if output.status != 200 || state.terminated {
            return None;
        }
        if output.items.len() > input.limit {
            return None;
        }

        let mut next = state.clone();

        // Check non-looping cursors.
        if let Some(ref cur) = input.cursor
            && !next.seen_cursors.insert(cur.clone())
        {
            return None;
        }
        if let Some(ref next_cur) = output.next_cursor
            && (Some(next_cur) == input.cursor.as_ref() || next.seen_cursors.contains(next_cur))
        {
            return None;
        }

        // Check disjoint items (both within page and across previously seen pages).
        for item in &output.items {
            if !next.seen_items.insert(item.clone()) {
                return None;
            }
        }

        // Check total count agreement.
        if let Some(total) = output.total {
            if let Some(prev_total) = next.expected_total {
                if prev_total != total {
                    return None;
                }
            } else {
                next.expected_total = Some(total);
            }
            if next.seen_items.len() > total {
                return None;
            }
        }

        // Terminal page check.
        if output.next_cursor.is_none() {
            if let Some(total) = next.expected_total
                && next.seen_items.len() != total
            {
                return None;
            }
            next.terminated = true;
        }

        Some(next)
    }

    fn describe_op(&self, input: &Self::Input, output: &Self::Output) -> String {
        format!(
            "PAGE {} [cursor={:?}, limit={}] -> {} ({} items, next={:?}, total={:?})",
            input.collection,
            input.cursor,
            input.limit,
            output.status,
            output.items.len(),
            output.next_cursor,
            output.total
        )
    }

    fn describe_partition(&self, key: &Self::PartitionKey) -> String {
        key.clone()
    }
}

// ============================================================================
// Built-In SequentialSpec 6: McpSessionSpec
// ============================================================================

/// MCP task lifecycle status (terminal states are absorbing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum McpTaskStatus {
    Working,
    InputRequired,
    Completed,
    Failed,
    Cancelled,
}

impl McpTaskStatus {
    /// Returns `true` for absorbing terminal MCP task states.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// MCP Streamable HTTP session operation keyed by `session_id`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum McpSessionOp {
    Initialize {
        session_id: String,
    },
    Initialized {
        session_id: String,
    },
    Call {
        session_id: String,
        method: String,
    },
    TaskTransition {
        session_id: String,
        task_id: String,
        target_status: McpTaskStatus,
    },
    Delete {
        session_id: String,
    },
}

impl McpSessionOp {
    fn session_id(&self) -> &str {
        match self {
            Self::Initialize { session_id }
            | Self::Initialized { session_id }
            | Self::Call { session_id, .. }
            | Self::TaskTransition { session_id, .. }
            | Self::Delete { session_id } => session_id.as_str(),
        }
    }
}

/// Observed MCP HTTP status and optional reported task status.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct McpSessionResp {
    pub status: u16,
    pub task_status: Option<McpTaskStatus>,
}

/// Session lifecycle phase for [`McpSessionSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpSessionPhase {
    Uninit,
    Initializing,
    Ready,
    Deleted,
}

/// State of a single MCP session partition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct McpSessionState {
    pub phase: McpSessionPhase,
    pub tasks: BTreeMap<String, McpTaskStatus>,
}

/// Enforces MCP session lifecycle (`Initialize -> Initialized -> Call/Task -> Delete -> 404`)
/// and monotonic absorbing terminal task states (`Completed | Failed | Cancelled`).
#[derive(Debug, Clone, Default)]
pub struct McpSessionSpec;

impl SequentialSpec for McpSessionSpec {
    type State = McpSessionState;
    type Input = McpSessionOp;
    type Output = McpSessionResp;
    type PartitionKey = String;

    fn init(&self) -> Self::State {
        McpSessionState {
            phase: McpSessionPhase::Uninit,
            tasks: BTreeMap::new(),
        }
    }

    fn partition_key(&self, input: &Self::Input) -> Self::PartitionKey {
        input.session_id().to_string()
    }

    fn step(
        &self,
        state: &Self::State,
        input: &Self::Input,
        output: &Self::Output,
    ) -> Option<Self::State> {
        let status = output.status;
        match input {
            McpSessionOp::Initialize { .. } => match state.phase {
                McpSessionPhase::Uninit => (status == 200).then(|| McpSessionState {
                    phase: McpSessionPhase::Initializing,
                    tasks: state.tasks.clone(),
                }),
                McpSessionPhase::Deleted => (status == 404).then(|| state.clone()),
                McpSessionPhase::Initializing | McpSessionPhase::Ready => {
                    (status == 400 || status == 409).then(|| state.clone())
                }
            },
            McpSessionOp::Initialized { .. } => match state.phase {
                McpSessionPhase::Initializing => (status == 200 || status == 202 || status == 204)
                    .then(|| McpSessionState {
                        phase: McpSessionPhase::Ready,
                        tasks: state.tasks.clone(),
                    }),
                McpSessionPhase::Deleted => (status == 404).then(|| state.clone()),
                McpSessionPhase::Uninit | McpSessionPhase::Ready => {
                    (status == 400 || status == 404).then(|| state.clone())
                }
            },
            McpSessionOp::Call { .. } => match state.phase {
                McpSessionPhase::Ready => (status == 200 || status == 202).then(|| state.clone()),
                McpSessionPhase::Deleted => (status == 404).then(|| state.clone()),
                McpSessionPhase::Uninit | McpSessionPhase::Initializing => {
                    (status == 400 || status == 404).then(|| state.clone())
                }
            },
            McpSessionOp::TaskTransition {
                task_id,
                target_status,
                ..
            } => match state.phase {
                McpSessionPhase::Ready => {
                    let existing = state.tasks.get(task_id).copied();
                    let reported = output.task_status.unwrap_or(*target_status);
                    if let Some(prev) = existing
                        && prev.is_terminal()
                    {
                        if (200..300).contains(&status) {
                            return (reported == prev).then(|| state.clone());
                        }
                        return (status == 400 || status == 409).then(|| state.clone());
                    }
                    if (200..300).contains(&status) {
                        let mut next = state.clone();
                        next.tasks.insert(task_id.clone(), reported);
                        Some(next)
                    } else {
                        None
                    }
                }
                McpSessionPhase::Deleted => (status == 404).then(|| state.clone()),
                McpSessionPhase::Uninit | McpSessionPhase::Initializing => {
                    (status == 400 || status == 404).then(|| state.clone())
                }
            },
            McpSessionOp::Delete { .. } => match state.phase {
                McpSessionPhase::Initializing | McpSessionPhase::Ready => {
                    (status == 200 || status == 204).then(|| McpSessionState {
                        phase: McpSessionPhase::Deleted,
                        tasks: state.tasks.clone(),
                    })
                }
                McpSessionPhase::Uninit | McpSessionPhase::Deleted => {
                    (status == 404 || status == 204).then(|| McpSessionState {
                        phase: McpSessionPhase::Deleted,
                        tasks: state.tasks.clone(),
                    })
                }
            },
        }
    }

    fn only_observes(&self, input: &Self::Input, _output: &Self::Output) -> bool {
        matches!(input, McpSessionOp::Call { .. })
    }

    fn apply_unobserved(
        &self,
        state: &Self::State,
        input: &Self::Input,
    ) -> Option<Vec<Self::State>> {
        let phase = |phase| {
            vec![McpSessionState {
                phase,
                tasks: state.tasks.clone(),
            }]
        };
        Some(match (input, state.phase) {
            (McpSessionOp::Initialize { .. }, McpSessionPhase::Uninit) => {
                phase(McpSessionPhase::Initializing)
            }
            (McpSessionOp::Initialized { .. }, McpSessionPhase::Initializing) => {
                phase(McpSessionPhase::Ready)
            }
            (McpSessionOp::Delete { .. }, _) => phase(McpSessionPhase::Deleted),
            (
                McpSessionOp::TaskTransition {
                    task_id,
                    target_status,
                    ..
                },
                McpSessionPhase::Ready,
            ) if state.tasks.get(task_id).is_none_or(|s| !s.is_terminal()) => {
                let mut next = state.clone();
                next.tasks.insert(task_id.clone(), *target_status);
                vec![next]
            }
            _ => Vec::new(),
        })
    }

    fn describe_op(&self, input: &Self::Input, output: &Self::Output) -> String {
        match input {
            McpSessionOp::Initialize { session_id } => {
                format!("MCP initialize ({session_id}) -> {}", output.status)
            }
            McpSessionOp::Initialized { session_id } => {
                format!("MCP initialized ({session_id}) -> {}", output.status)
            }
            McpSessionOp::Call { session_id, method } => {
                format!("MCP call {method} ({session_id}) -> {}", output.status)
            }
            McpSessionOp::TaskTransition {
                task_id,
                target_status,
                ..
            } => format!(
                "MCP task {task_id} -> {target_status:?} (status={}, observed={:?})",
                output.status, output.task_status
            ),
            McpSessionOp::Delete { session_id } => {
                format!("MCP DELETE ({session_id}) -> {}", output.status)
            }
        }
    }

    fn describe_partition(&self, key: &Self::PartitionKey) -> String {
        format!("mcp-session:{key}")
    }
}

// ============================================================================
// Active Concurrent HTTP Workload Driver
// ============================================================================

const WITNESS_MAX_STATES: usize = 4_096;

/// Overlapping writers with distinct values make the search exponential, so a
/// round never holds more of them than the step budget can decide.
const MAX_OVERLAPPING_WRITERS: usize = 8;

enum Probe {
    Checked {
        outcome: LinearizabilityOutcome,
        requests: FxHashMap<u32, ConcreteRequest>,
    },
    Unusable(String),
}

/// A request one worker is going to send, and what it means to the specification.
struct Planned<I> {
    delay: Duration,
    request: ConcreteRequest,
    input: I,
}

struct Observed<I> {
    client_id: u16,
    call_ns: u64,
    ret_ns: u64,
    request: ConcreteRequest,
    input: I,
    response: HttpObservation,
}

/// How a response enters the history.
enum Heard<O> {
    Answer(O),
    /// The operation may or may not have taken effect.
    Lost,
    /// The operation certainly had no effect, or observed nothing.
    Ignored,
}

fn elapsed_ns(origin: Instant) -> u64 {
    u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Run one script per worker, all released together.
async fn race<I: Send + 'static>(
    session: &LiveSession,
    creating: Option<(&CrudResourceGroup, &[(String, JsonValue)])>,
    origin: Instant,
    scripts: Vec<Vec<Planned<I>>>,
) -> Vec<Observed<I>> {
    let barrier = Arc::new(Barrier::new(scripts.len()));
    let mut workers = Vec::with_capacity(scripts.len());
    for (idx, script) in scripts.into_iter().enumerate() {
        let session = session.clone();
        let creating = creating.map(|(group, unique)| (group.clone(), unique.to_vec()));
        let barrier = Arc::clone(&barrier);
        let client_id = u16::try_from(idx + 1).unwrap_or(u16::MAX);
        workers.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut seen = Vec::with_capacity(script.len());
            for planned in script {
                if !planned.delay.is_zero() {
                    tokio::time::sleep(planned.delay).await;
                }
                let call_ns = elapsed_ns(origin);
                let response = match creating {
                    Some((ref group, ref unique)) => {
                        session
                            .create(group, planned.request.clone(), unique, false)
                            .await
                            .observation
                    }
                    None => session.send_once(&planned.request).await,
                };
                seen.push(Observed {
                    client_id,
                    call_ns,
                    ret_ns: elapsed_ns(origin),
                    request: planned.request,
                    input: planned.input,
                    response,
                });
            }
            seen
        }));
    }
    let mut all = Vec::new();
    for worker in workers {
        all.extend(worker.await.unwrap_or_default());
    }
    all
}

struct History<S: SequentialSpec> {
    spec: S,
    origin: Instant,
    ops: Vec<TimedOp<S::Input, S::Output>>,
    pending: Vec<PendingOp<S::Input>>,
    requests: FxHashMap<u32, ConcreteRequest>,
    /// Two requests of different workers were in flight at the same time.
    overlapped: bool,
}

impl<S: SequentialSpec> History<S> {
    fn new(spec: S) -> Self {
        Self {
            spec,
            origin: Instant::now(),
            ops: Vec::new(),
            pending: Vec::new(),
            requests: FxHashMap::default(),
            overlapped: false,
        }
    }

    fn record(
        &mut self,
        mut observed: Vec<Observed<S::Input>>,
        interpret: impl Fn(&S::Input, &HttpObservation) -> Heard<S::Output>,
    ) {
        observed.sort_by_key(|o| (o.call_ns, o.client_id));
        let mut busy_until: Option<(u64, u16)> = None;
        for o in observed {
            let op_id = u32::try_from(self.ops.len() + self.pending.len() + 1).unwrap_or(u32::MAX);
            match interpret(&o.input, &o.response) {
                Heard::Answer(output) => {
                    self.overlapped |= busy_until
                        .is_some_and(|(until, client)| client != o.client_id && o.call_ns < until);
                    if busy_until.is_none_or(|(until, _)| until < o.ret_ns) {
                        busy_until = Some((o.ret_ns, o.client_id));
                    }
                    self.ops.push(TimedOp {
                        op_id,
                        client_id: o.client_id,
                        call_ns: o.call_ns,
                        ret_ns: o.ret_ns,
                        input: o.input,
                        output,
                    });
                }
                Heard::Lost => self.pending.push(PendingOp {
                    op_id,
                    client_id: o.client_id,
                    call_ns: o.call_ns,
                    input: o.input,
                }),
                Heard::Ignored => continue,
            }
            self.requests.insert(op_id, o.request);
        }
    }

    /// Send one request while nothing else is running.
    async fn alone(
        &mut self,
        session: &LiveSession,
        request: ConcreteRequest,
        input: S::Input,
        interpret: impl Fn(&S::Input, &HttpObservation) -> Heard<S::Output>,
    ) -> HttpObservation {
        let call_ns = elapsed_ns(self.origin);
        let response = session.send(&request).await;
        self.record(
            vec![Observed {
                client_id: 0,
                call_ns,
                ret_ns: elapsed_ns(self.origin),
                request,
                input,
                response: response.clone(),
            }],
            interpret,
        );
        response
    }

    fn check(self, cfg: &LinearizabilityConfig) -> Probe {
        let outcome = check_linearizability_with_pending(&self.spec, &self.ops, &self.pending, cfg);
        if !self.overlapped && matches!(outcome, LinearizabilityOutcome::Linearizable { .. }) {
            return Probe::Unusable(
                "no two concurrent requests were answered, so no race was exercised".to_string(),
            );
        }
        Probe::Checked {
            outcome,
            requests: self.requests,
        }
    }
}

/// Start offsets that vary the overlap from round to round: a simultaneous
/// burst, a staircase, and writers ahead of readers.
fn stagger(round: usize, worker: usize, is_writer: bool) -> Duration {
    let millis = match round % 3 {
        0 => 0,
        1 => worker % 4,
        _ => 2 * usize::from(!is_writer),
    };
    Duration::from_millis(u64::try_from(millis).unwrap_or(0))
}

/// One collection whose items this run may race on.
struct RaceTarget<'a> {
    session: &'a LiveSession,
    group: &'a CrudResourceGroup,
    env: FxHashMap<String, String>,
    workers: usize,
    cfg: &'a LinearizabilityConfig,
}

/// An item, how to read it, and how to write it.
struct RaceItem<'a> {
    path: String,
    get_op: &'a DiscoveredOp,
    update: Option<(&'a DiscoveredOp, BodyPlan)>,
    env: FxHashMap<String, String>,
}

fn strong_etag(obs: &HttpObservation) -> Option<String> {
    obs.etag()
        .filter(|tag| !tag.starts_with("W/"))
        .map(str::to_string)
}

impl<'a> RaceTarget<'a> {
    async fn item(&self) -> Result<RaceItem<'a>, String> {
        let get_op = self
            .group
            .get_op
            .as_ref()
            .ok_or("the API declares no GET for a single item")?;
        let update = match self.group.update_op.as_ref() {
            Some(op) => BodyPlan::for_op(op, WITNESS_MAX_STATES)?.map(|plan| (op, plan)),
            None => None,
        };
        let mut create_plan = self.create_plan()?;
        let made = create_resource(
            self.session,
            self.group,
            &self.env,
            create_plan.as_mut(),
            None,
        )
        .await;
        let Some((ref id, ref path)) = made.owned else {
            return Err(made.problem());
        };
        let mut env = self.env.clone();
        env.insert(self.group.id_param_name.clone(), id.clone());
        Ok(RaceItem {
            path: path.clone(),
            get_op,
            update,
            env,
        })
    }

    fn create_plan(&self) -> Result<Option<BodyPlan>, String> {
        let create_op = self
            .group
            .create_op
            .as_ref()
            .ok_or("the API declares no POST, and existing data is never written to")?;
        BodyPlan::for_op(create_op, WITNESS_MAX_STATES)
    }

    // ------------------------------------------------------------------
    // CAS
    // ------------------------------------------------------------------

    async fn probe_cas(&self) -> Result<Probe, String> {
        if self.group.update_op.is_none() {
            return Err("the API declares no PUT or PATCH for a single item".to_string());
        }
        let item = self.item().await?;
        self.race_cas(&item).await
    }

    async fn race_cas(&self, item: &RaceItem<'_>) -> Result<Probe, String> {
        let session = self.session;
        let Some((update_op, ref plan)) = item.update else {
            return Err("an update takes no body".to_string());
        };
        if !plan.varies() {
            return Err("no writable field can be given different values".to_string());
        }
        let read = session.request(item.get_op, &item.env, None);
        let initial = session.send(&read).await;
        if initial.reply() != Reply::Applied {
            return Err(format!("GET {} returned {}", item.path, initial.summary()));
        }
        let Some(etag) = initial.etag() else {
            return Err(format!("GET {} did not return an ETag", item.path));
        };
        if etag.starts_with("W/") {
            return Err(format!(
                "GET {} returns a weak ETag, which `If-Match` never matches",
                item.path
            ));
        }

        let mut spec = OptimisticCasSpec::with_initial_etag(etag);
        spec.allow_unchanged_tag = !plan.is_unique();
        let mut history = History::new(spec);
        let entity = "resource".to_string();
        let key = item.path.clone();
        let read_input = || CasOp::Read {
            entity: entity.clone(),
            key: key.clone(),
            if_none_match: None,
        };
        let write = |tag: &str| {
            let (body, _) = plan.body(session.nonce());
            let mut request = session.request(update_op, &item.env, Some(&body));
            request
                .headers
                .push(("if-match".to_string(), tag.to_string()));
            let input = CasOp::Write {
                entity: entity.clone(),
                key: key.clone(),
                if_match: Some(tag.to_string()),
                new_etag: None,
            };
            (request, input)
        };

        let mut tag = etag.to_string();
        let (request, input) = write(&tag);
        let trial = history.alone(session, request, input, hear_cas).await;
        if trial.reply() != Reply::Applied {
            return Err(format!(
                "an update of {} carrying its current ETag returned {}",
                item.path,
                trial.summary()
            ));
        }
        let after = history
            .alone(session, read.clone(), read_input(), hear_cas)
            .await;
        if strong_etag(&after).as_deref() == Some(tag.as_str())
            && after.record() == initial.record()
        {
            return Err(format!(
                "an accepted update of {} changed nothing that GET shows",
                item.path
            ));
        }

        for round in 0..self.cfg.rounds.max(1) {
            let current = history
                .alone(session, read.clone(), read_input(), hear_cas)
                .await;
            let Some(current) = strong_etag(&current) else {
                break;
            };
            tag = current;
            let scripts = (0..self.workers)
                .map(|worker| {
                    let (request, input) = write(&tag);
                    vec![Planned {
                        delay: stagger(round, worker, true),
                        request,
                        input,
                    }]
                })
                .collect();
            let observed = race(session, None, history.origin, scripts).await;
            history.record(observed, hear_cas);
            history
                .alone(session, read.clone(), read_input(), hear_cas)
                .await;
            let (request, input) = write(&tag);
            history.alone(session, request, input, hear_cas).await;
        }
        Ok(history.check(self.cfg))
    }

    // ------------------------------------------------------------------
    // Idempotency
    // ------------------------------------------------------------------

    async fn probe_idempotency(&self, header: Option<&str>) -> Result<Probe, String> {
        let Some(header) = header else {
            return Err("the specification declares no idempotency header for it".to_string());
        };
        let session = self.session;
        let mut plan = self.create_plan()?;
        let trial = create_resource(session, self.group, &self.env, plan.as_mut(), None).await;
        if trial.owned.is_none() {
            return Err(trial.problem());
        }
        let Some(ref create_op) = self.group.create_op else {
            return Err("the API declares no POST".to_string());
        };

        let mut history = History::new(IdempotencySpec);
        let collection = trial.request.path_and_query().0.to_string();
        let hear = |_: &IdempotencyOp, obs: &HttpObservation| {
            let answer = |resource_id| {
                Heard::Answer(IdempotencyResp {
                    status: obs.status,
                    resource_id,
                })
            };
            match obs.reply() {
                Reply::Applied => self
                    .group
                    .created_id(obs, &collection)
                    .map_or(Heard::Ignored, |id| answer(Some(id))),
                Reply::Refused => answer(None),
                Reply::Accepted | Reply::Unknown => Heard::Lost,
                _ => Heard::Ignored,
            }
        };
        let mut committed = false;
        for round in 0..self.cfg.rounds.max(1) {
            let idempotency_key = format!("ferrimock-lin-{}", uuid::Uuid::new_v4());
            let (body, unique) = plan
                .as_ref()
                .map(|plan| {
                    let (body, varied) = plan.body(session.nonce());
                    (body, plan.unique_values(&varied))
                })
                .unzip();
            let unique = unique.unwrap_or_default();
            let mut request = session.request(create_op, &self.env, body.as_ref());
            request
                .headers
                .push((header.to_string(), idempotency_key.clone()));
            let planned = |worker| {
                vec![Planned {
                    delay: stagger(round, worker, true),
                    request: request.clone(),
                    input: IdempotencyOp {
                        endpoint: collection.clone(),
                        idempotency_key: idempotency_key.clone(),
                        payload_hash: 1,
                    },
                }]
            };
            let burst = (0..self.workers).map(planned).collect();
            for scripts in [burst, vec![planned(0)]] {
                let observed = race(
                    session,
                    Some((self.group, &unique)),
                    history.origin,
                    scripts,
                )
                .await;
                committed |= observed
                    .iter()
                    .any(|o| o.response.reply() == Reply::Applied);
                history.record(observed, hear);
            }
        }
        if !committed {
            return Err("every keyed request was refused".to_string());
        }
        Ok(history.check(self.cfg))
    }

    // ------------------------------------------------------------------
    // CRUD
    // ------------------------------------------------------------------

    async fn probe_crud(&self) -> Result<Probe, String> {
        let session = self.session;
        let item = self.item().await?;
        let read = session.request(item.get_op, &item.env, None);
        let initial = session.send(&read).await;
        let Some(before) = initial
            .record()
            .filter(|_| initial.reply() == Reply::Applied)
        else {
            return Err(format!("GET {} returned {}", item.path, initial.summary()));
        };

        // Learn which written fields can be read back. A field the server
        // rewrites or keeps to itself cannot tell a stale value from a new one.
        let mut update = item.update.as_ref().filter(|(_, plan)| plan.varies());
        let mut tracked: Vec<String> = Vec::new();
        let mut trial = None;
        if let Some((op, plan)) = update {
            let (body, varied) = plan.body(session.nonce());
            let request = session.request(op, &item.env, Some(&body));
            let answer = session.send(&request).await;
            if answer.reply() != Reply::Applied {
                return Err(format!(
                    "an update of {} returned {}",
                    item.path,
                    answer.summary()
                ));
            }
            let after = session.send(&read).await;
            let shows =
                |record: &serde_json::Map<String, JsonValue>, name: &str| record.get(name).cloned();
            let after_record = after.record().ok_or("an updated item cannot be read")?;
            tracked = varied
                .iter()
                .filter(|(name, sent)| shows(after_record, name).as_ref() == Some(sent))
                .map(|(name, _)| name.clone())
                .collect();
            if tracked.is_empty() {
                let untouched: Vec<String> = varied
                    .iter()
                    .filter(|(name, sent)| {
                        shows(before, name).is_some_and(|old| old != *sent)
                            && shows(after_record, name) == shows(before, name)
                    })
                    .map(|(name, _)| name.clone())
                    .collect();
                if untouched.is_empty() {
                    update = None;
                }
                tracked = untouched;
            }
            trial = Some((request, body, after));
        }
        if update.is_none() && self.group.delete_op.is_none() {
            return Err(format!(
                "nothing written to {} can be read back, and it cannot be deleted",
                item.path
            ));
        }

        let entity = "item".to_string();
        let key = item.path.clone();
        let project = |record: &serde_json::Map<String, JsonValue>| {
            tracked
                .iter()
                .map(|name| format!("{name}={}", record.get(name).unwrap_or(&JsonValue::Null)))
                .collect::<Vec<_>>()
                .join(",")
        };
        let hear = |input: &CrudOp, obs: &HttpObservation| {
            let answer = |status, value| Heard::Answer(CrudResp { status, value });
            let is_read = matches!(input, CrudOp::Get { .. });
            match (obs.reply(), input) {
                (Reply::Applied, CrudOp::Get { .. }) => obs
                    .record()
                    .map_or(Heard::Ignored, |record| answer(200, Some(project(record)))),
                (Reply::Applied, CrudOp::Delete { .. }) => answer(204, None),
                (Reply::Applied, _) => answer(200, None),
                (Reply::Missing, _) => answer(404, None),
                (Reply::Accepted | Reply::Unknown, _) if !is_read => Heard::Lost,
                _ => Heard::Ignored,
            }
        };
        let get = || CrudOp::Get {
            entity: entity.clone(),
            key: key.clone(),
        };
        let put = |body: &JsonValue| CrudOp::Put {
            entity: entity.clone(),
            key: key.clone(),
            value: body.as_object().map_or_default(&project),
        };

        let mut history = History::new(CrudSpec);
        let now = elapsed_ns(history.origin);
        let past = |request: &ConcreteRequest, input, response: HttpObservation| Observed {
            client_id: 0,
            call_ns: now,
            ret_ns: now,
            request: request.clone(),
            input,
            response,
        };
        // The creation and the trial happened one after the other; replaying
        // them in the history needs an order, not their real distance in time.
        let mut prologue = vec![past(
            &read,
            CrudOp::Create {
                entity: entity.clone(),
                key: key.clone(),
                value: project(before),
            },
            initial.clone(),
        )];
        if let Some((request, body, after)) = trial.filter(|_| update.is_some()) {
            prologue.push(past(&request, put(&body), after.clone()));
            prologue.push(past(&read, get(), after));
        }
        for (idx, mut step) in prologue.into_iter().enumerate() {
            let at = u64::try_from(idx).unwrap_or(0) * 2;
            step.call_ns = at;
            step.ret_ns = at + 1;
            history.record(vec![step], hear);
        }
        while elapsed_ns(history.origin) < 16 {
            tokio::task::yield_now().await;
        }

        let reading = |delay| Planned {
            delay,
            request: read.clone(),
            input: get(),
        };
        if let Some((op, plan)) = update {
            let writers = self.workers.div_ceil(2).min(MAX_OVERLAPPING_WRITERS);
            for round in 0..self.cfg.rounds.max(1) {
                let scripts = (0..self.workers)
                    .map(|worker| {
                        let is_writer = worker < writers;
                        let delay = stagger(round, worker, is_writer);
                        let first = if is_writer {
                            let (body, _) = plan.body(session.nonce());
                            Planned {
                                delay,
                                request: session.request(op, &item.env, Some(&body)),
                                input: put(&body),
                            }
                        } else {
                            reading(delay)
                        };
                        vec![first, reading(Duration::ZERO)]
                    })
                    .collect();
                let observed = race(session, None, history.origin, scripts).await;
                history.record(observed, hear);
                history.alone(session, read.clone(), get(), hear).await;
            }
        }
        if let Some(ref op) = self.group.delete_op {
            let mut scripts = vec![vec![
                Planned {
                    delay: Duration::ZERO,
                    request: session.request(op, &item.env, None),
                    input: CrudOp::Delete {
                        entity: entity.clone(),
                        key: key.clone(),
                    },
                },
                reading(Duration::ZERO),
            ]];
            scripts.extend(
                (1..self.workers).map(|_| vec![reading(Duration::ZERO), reading(Duration::ZERO)]),
            );
            let observed = race(session, None, history.origin, scripts).await;
            history.record(observed, hear);
            let last = history.alone(session, read.clone(), get(), hear).await;
            if last.reply() == Reply::Missing {
                session.release(&item.path);
            }
        }
        Ok(history.check(self.cfg))
    }
}

fn hear_cas(input: &CasOp, obs: &HttpObservation) -> Heard<CasResp> {
    let answer = |status| {
        Heard::Answer(CasResp {
            status,
            etag: strong_etag(obs),
        })
    };
    match (obs.reply(), input) {
        (Reply::Applied, CasOp::Read { .. }) => answer(200),
        (Reply::Applied, CasOp::Write { .. }) => answer(obs.status),
        (Reply::PreconditionFailed, CasOp::Write { .. }) => answer(412),
        (Reply::Accepted | Reply::Unknown, CasOp::Write { .. }) => Heard::Lost,
        _ => Heard::Ignored,
    }
}

/// Split an absolute URL into the origin to talk to and the path to probe.
fn split_url(url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(url).ok()?;
    Some((
        parsed.origin().ascii_serialization(),
        parsed.path().to_string(),
    ))
}

fn into_outcome(probe: Result<Probe, String>) -> LinearizabilityOutcome {
    match probe {
        Ok(Probe::Checked { outcome, .. }) => outcome,
        Ok(Probe::Unusable(reason)) | Err(reason) => {
            tracing::debug!(%reason, "protocol race could not be checked");
            LinearizabilityOutcome::Unknown {
                explored_states: 0,
                elapsed_ms: 0,
            }
        }
    }
}

async fn clean_up_quietly(session: &LiveSession) {
    for finding in session.finish(CheckCategory::Linearizability).await {
        tracing::warn!("{}", finding.message);
    }
}

/// Drive concurrent `If-Match`/`ETag` CAS writers against `resource_url` and check
/// linearizability against [`OptimisticCasSpec`].
///
/// Naming the resource is the caller's consent to have it overwritten.
pub async fn check_cas_race_http(
    resource_url: &str,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> LinearizabilityOutcome {
    let probe = async {
        let (origin, path) = split_url(resource_url).ok_or("not an absolute URL")?;
        let session = LiveSession::new(&origin, cfg.timeout_ms, DiffMode::Sandbox, None, 0)
            .ok_or("no HTTP client could be set up")?;
        session.allow_writes_to(&path);
        let get_op = DiscoveredOp::guessed(Method::GET, &path);
        let update_op = DiscoveredOp::guessed(Method::PUT, &path);
        let update = BodyPlan::for_op(&update_op, WITNESS_MAX_STATES)?;
        let group = CrudResourceGroup::guessed(&path);
        let target = RaceTarget {
            session: &session,
            group: &group,
            env: FxHashMap::default(),
            workers: concurrency.max(2),
            cfg,
        };
        let item = RaceItem {
            path: path.clone(),
            get_op: &get_op,
            update: update.map(|plan| (&update_op, plan)),
            env: FxHashMap::default(),
        };
        target.race_cas(&item).await
    }
    .await;
    into_outcome(probe)
}

/// Drive concurrent `POST` requests sharing the same `Idempotency-Key` and payload
/// against `collection_url` and check linearizability against [`IdempotencySpec`].
pub async fn check_idempotency_race_http(
    collection_url: &str,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> LinearizabilityOutcome {
    race_collection(collection_url, concurrency, cfg, Law::Idempotency).await
}

/// Drive concurrent `CREATE -> (PUT / GET / DELETE)` operations on `collection_url`
/// and check linearizability against [`CrudSpec`].
pub async fn check_crud_race_http(
    collection_url: &str,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> LinearizabilityOutcome {
    race_collection(collection_url, concurrency, cfg, Law::Crud).await
}

async fn race_collection(
    collection_url: &str,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
    law: Law,
) -> LinearizabilityOutcome {
    let probe = async {
        let (origin, path) = split_url(collection_url).ok_or("not an absolute URL")?;
        let session = LiveSession::new(&origin, cfg.timeout_ms, DiffMode::Sandbox, None, 0)
            .ok_or("no HTTP client could be set up")?;
        let group = CrudResourceGroup::guessed(&path);
        let target = RaceTarget {
            session: &session,
            group: &group,
            env: FxHashMap::default(),
            workers: concurrency.max(2),
            cfg,
        };
        let probe = law.probe(&target, Some("Idempotency-Key")).await;
        clean_up_quietly(&session).await;
        probe
    }
    .await;
    into_outcome(probe)
}

/// A protocol law with its diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Law {
    Cas,
    Idempotency,
    Crud,
}

impl Law {
    const ALL: [Self; 3] = [Self::Cas, Self::Idempotency, Self::Crud];

    const fn violated_code(self) -> &'static str {
        match self {
            Self::Cas => "V080",
            Self::Idempotency => "V081",
            Self::Crud => "V082",
        }
    }

    const fn unchecked_code(self) -> &'static str {
        match self {
            Self::Cas => "U080",
            Self::Idempotency => "U081",
            Self::Crud => "U082",
        }
    }

    const fn rule(self) -> &'static str {
        match self {
            Self::Cas => "cas-linearizability",
            Self::Idempotency => "idempotency-linearizability",
            Self::Crud => "crud-linearizability",
        }
    }

    const fn hint(self) -> &'static str {
        match self {
            Self::Cas => {
                "Enforce atomic ETag/version compare-and-swap on writes carrying `If-Match` and return `412 Precondition Failed` to losing concurrent writers."
            }
            Self::Idempotency => {
                "Atomically lock/deduplicate concurrent requests sharing the same `Idempotency-Key` so at most one resource is created and replays return the identical ID."
            }
            Self::Crud => {
                "Ensure concurrent CRUD operations provide linearizable read-your-writes and prevent deleted resources from returning 200."
            }
        }
    }

    async fn probe(self, target: &RaceTarget<'_>, header: Option<&str>) -> Result<Probe, String> {
        match self {
            Self::Cas => target.probe_cas().await,
            Self::Idempotency => target.probe_idempotency(header).await,
            Self::Crud => target.probe_crud().await,
        }
    }
}

/// Active concurrent HTTP protocol-law driver for a target without a
/// specification. Tries the base URL itself, `/orders` and `/items` as
/// collections. Delegates to [`run_concurrent_protocol_checks_with_context`].
pub async fn run_concurrent_protocol_checks(
    base_url: &str,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> CheckReport {
    run_concurrent_protocol_checks_with_context(base_url, concurrency, &[], None, cfg).await
}

/// OpenAPI- and auth-aware active concurrent HTTP protocol-law driver.
///
/// Drives concurrent `If-Match`/`ETag` CAS races (`V080`), `Idempotency-Key`
/// creation races (`V081`), and concurrent CRUD read/write/delete histories
/// (`V082`) against every collection the specification lets it create items in.
/// Only items created by this run are written to, and they are deleted again.
/// Endpoints a law could not be tested on are named in `U080`..`U082`.
///
/// A clean result covers the schedules that happened to occur. It is not
/// evidence that the server is free of races.
pub async fn run_concurrent_protocol_checks_with_context(
    base_url: &str,
    concurrency: usize,
    openapi_tables: &[Arc<OperationTable>],
    auth_header: Option<&str>,
    cfg: &LinearizabilityConfig,
) -> CheckReport {
    let start = Instant::now();
    let mut findings: Vec<CheckFinding> = Vec::new();
    let mut sampled_ok_count = 0usize;

    let groups = if openapi_tables.is_empty() {
        ["/", "/orders", "/items"]
            .map(CrudResourceGroup::guessed)
            .to_vec()
    } else {
        group_crud_resources(&operations_from_tables(openapi_tables))
    };
    let session = LiveSession::new(
        base_url,
        cfg.timeout_ms.clamp(500, 10_000),
        DiffMode::Sandbox,
        auth_header,
        0,
    );
    let mut unchecked: [Vec<String>; 3] = Default::default();
    let candidates: Vec<&CrudResourceGroup> = groups
        .iter()
        .filter(|g| g.create_op.is_some() || g.update_op.is_some())
        .collect();

    if let Some(ref session) = session {
        for (position, group) in candidates.iter().enumerate() {
            let place = &group.collection_path;
            let prepared = if position >= cfg.max_endpoints {
                Err(format!(
                    "the limit of {} endpoints was reached",
                    cfg.max_endpoints
                ))
            } else {
                fresh_parents(session, &groups, group, WITNESS_MAX_STATES).await
            };
            let env = match prepared {
                Ok(env) => env,
                Err(reason) => {
                    for list in &mut unchecked {
                        list.push(format!("{place} ({reason})"));
                    }
                    continue;
                }
            };
            let target = RaceTarget {
                session,
                group,
                env,
                workers: concurrency.max(2),
                cfg,
            };
            let header = group
                .create_op
                .as_ref()
                .and_then(DiscoveredOp::idempotency_header);
            for (law, unchecked) in Law::ALL.into_iter().zip(&mut unchecked) {
                match law.probe(&target, header).await {
                    Ok(Probe::Checked {
                        outcome: LinearizabilityOutcome::Linearizable { .. },
                        ..
                    }) => sampled_ok_count += 1,
                    Ok(Probe::Checked {
                        outcome:
                            LinearizabilityOutcome::NonLinearizable {
                                partition,
                                minimal_ops,
                                explanation,
                                timeline_ascii,
                            },
                        requests,
                    }) => {
                        let reproduced = race_again(law, &target, header).await;
                        findings.push(violation_finding(
                            law,
                            &format!("{}{place}", session.base_url),
                            &partition,
                            &explanation,
                            &timeline_ascii,
                            &minimal_ops,
                            &requests,
                            reproduced,
                        ));
                    }
                    Ok(Probe::Checked {
                        outcome:
                            LinearizabilityOutcome::Unknown {
                                explored_states, ..
                            },
                        ..
                    }) => unchecked.push(format!(
                        "{place} (the search gave up after {explored_states} states)"
                    )),
                    Ok(Probe::Unusable(reason)) | Err(reason) => {
                        unchecked.push(format!("{place} ({reason})"));
                    }
                }
            }
            session.clean_up(0).await;
        }
        findings.extend(session.finish(CheckCategory::Linearizability).await);
    }

    for (law, mut endpoints) in Law::ALL.into_iter().zip(unchecked) {
        if session.is_none() {
            endpoints.push("no HTTP client could be set up".to_string());
        } else if candidates.is_empty() {
            endpoints.push("the specification declares no collection to write to".to_string());
        }
        if !endpoints.is_empty() {
            findings.push(CheckFinding {
                code: law.unchecked_code().to_string(),
                rule: law.rule().to_string(),
                category: CheckCategory::Linearizability,
                severity: DiagnosticSeverity::Info,
                verdict: FindingVerdict::Unchecked,
                subject: base_url.trim_end_matches('/').to_string(),
                message: format!("not tested on: {}", endpoints.join("; ")),
                location: Some(base_url.to_string()),
                fix_hint: None,
                counterexample: None,
            });
        }
    }

    CheckReport::from_outcome(
        CheckOutcome {
            findings,
            sampled_ok_count,
            elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            ..CheckOutcome::default()
        },
        &CheckConfig::default().with_rules(vec![CheckCategory::Linearizability]),
    )
}

/// Whether the same law is violated again on a fresh resource.
async fn race_again(law: Law, target: &RaceTarget<'_>, header: Option<&str>) -> bool {
    for _ in 0..2 {
        if let Ok(Probe::Checked {
            outcome: LinearizabilityOutcome::NonLinearizable { .. },
            ..
        }) = law.probe(target, header).await
        {
            return true;
        }
    }
    false
}

fn violation_finding(
    law: Law,
    location: &str,
    partition: &str,
    explanation: &str,
    timeline_ascii: &str,
    minimal_ops: &[u32],
    requests: &FxHashMap<u32, ConcreteRequest>,
    reproduced: bool,
) -> CheckFinding {
    let steps = minimal_ops
        .iter()
        .filter_map(|op_id| {
            Some(TraceStep {
                request: requests.get(op_id)?.clone(),
                advance_clock_ms: None,
                expected_note: Some("linearizable response".to_string()),
                actual_note: Some(format!("conflicting op #{op_id}")),
            })
        })
        .collect();

    CheckFinding {
        code: law.violated_code().to_string(),
        rule: law.rule().to_string(),
        category: CheckCategory::Linearizability,
        severity: DiagnosticSeverity::Error,
        verdict: FindingVerdict::Violated,
        subject: partition.to_string(),
        message: explanation.to_string(),
        location: Some(location.to_string()),
        fix_hint: Some(law.hint().to_string()),
        counterexample: Some(Counterexample {
            summary: format!("non-linearizable concurrent history on `{partition}`"),
            steps,
            loop_start: None,
            self_verified: reproduced,
            timeline_ascii: Some(timeline_ascii.to_string()),
            script: None,
        }),
    }
}
