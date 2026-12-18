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
//! - On violation, runs delta-debugging (`ddmin`) to shrink the failing partition
//!   down to a minimal conflicting subset and renders an ASCII interval timeline.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Debug, Write as _};
use std::hash::Hash;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrimock::spec::infer::openapi::document::{Operation, OperationTable, Segment};
use http::Method;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use tokio::sync::Barrier;

use crate::report::CheckReport;
use crate::schema_witness::{SchemaExpr, generate_witness};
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

    /// Human-readable one-line description of an operation for ASCII timelines and diagnostics.
    fn describe_op(&self, input: &Self::Input, output: &Self::Output) -> String;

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

/// Resource limits controlling WGL linearizability search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearizabilityConfig {
    /// Maximum DFS step evaluations across partitions before returning [`LinearizabilityOutcome::Unknown`].
    pub step_budget: usize,
    /// Wall-clock timeout in milliseconds before returning [`LinearizabilityOutcome::Unknown`].
    pub timeout_ms: u64,
}

impl Default for LinearizabilityConfig {
    fn default() -> Self {
        Self {
            step_budget: 500_000,
            timeout_ms: 5_000,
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

#[derive(Debug, Clone, Copy)]
struct ArenaNode {
    prev: usize,
    next: usize,
    match_idx: usize,
    op_idx: usize,
    is_call: bool,
}

#[derive(Debug)]
struct SearchFrame<St> {
    call_node: usize,
    saved_state: St,
    op_idx: usize,
}

enum PartitionSearchResult {
    Linearizable(Vec<usize>),
    NonLinearizable,
    Unknown { explored_states: usize },
}

fn build_event_arena<I, O>(ops: &[&TimedOp<I, O>]) -> Vec<ArenaNode> {
    let m = ops.len();
    // (timestamp, kind: 0 = Call, 1 = Return, op_id, local_op_idx)
    let mut events: Vec<(u64, u8, u32, usize)> = Vec::with_capacity(m.saturating_mul(2));
    for (local_idx, op) in ops.iter().enumerate() {
        let ret_ns = op.ret_ns.max(op.call_ns);
        events.push((op.call_ns, 0, op.op_id, local_idx));
        events.push((ret_ns, 1, op.op_id, local_idx));
    }
    // Sort by timestamp ascending; on timestamp ties, Call (0) precedes Return (1).
    events.sort_unstable_by_key(|&(ts, kind, op_id, _)| (ts, kind, op_id));

    let total_nodes = events.len() + 1;
    let mut arena = Vec::with_capacity(total_nodes);
    // Node 0: sentinel head.
    arena.push(ArenaNode {
        prev: NONE_IDX,
        next: if events.is_empty() { NONE_IDX } else { 1 },
        match_idx: NONE_IDX,
        op_idx: 0,
        is_call: false,
    });

    let mut call_positions = vec![NONE_IDX; m];
    for (pos, &(_ts, kind, _op_id, local_idx)) in events.iter().enumerate() {
        let arena_idx = pos + 1;
        let is_call = kind == 0;
        let prev = pos; // 0 for pos==0, else arena_idx - 1
        let next = if arena_idx + 1 < total_nodes {
            arena_idx + 1
        } else {
            NONE_IDX
        };
        let mut match_idx = NONE_IDX;
        if is_call {
            if let Some(slot) = call_positions.get_mut(local_idx) {
                *slot = arena_idx;
            }
        } else if let Some(&c_idx) = call_positions.get(local_idx) {
            match_idx = c_idx;
            if let Some(call_node) = arena.get_mut(c_idx) {
                call_node.match_idx = arena_idx;
            }
        }
        arena.push(ArenaNode {
            prev,
            next,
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
    if prev != NONE_IDX
        && let Some(p) = arena.get_mut(prev)
    {
        p.next = next;
    }
    if next != NONE_IDX
        && let Some(n) = arena.get_mut(next)
    {
        n.prev = prev;
    }
}

#[inline]
fn relink_node(arena: &mut [ArenaNode], idx: usize) {
    let Some((prev, next)) = arena.get(idx).map(|n| (n.prev, n.next)) else {
        return;
    };
    if prev != NONE_IDX
        && let Some(p) = arena.get_mut(prev)
    {
        p.next = idx;
    }
    if next != NONE_IDX
        && let Some(n) = arena.get_mut(next)
    {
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

fn search_partition_wgl<S: SequentialSpec>(
    spec: &S,
    ops: &[&TimedOp<S::Input, S::Output>],
    step_budget: usize,
    timeout_ms: u64,
    start: Instant,
    total_explored: &mut usize,
) -> PartitionSearchResult {
    if ops.is_empty() {
        return PartitionSearchResult::Linearizable(Vec::new());
    }

    let mut arena = build_event_arena(ops);
    let mut current_state = spec.init();
    let mut linearized = LinearizedBits::new(ops.len());
    let mut visited: FxHashSet<(LinearizedBits, S::State)> = FxHashSet::default();
    let mut stack: Vec<SearchFrame<S::State>> = Vec::with_capacity(ops.len());

    let mut entry = arena.first().map_or(NONE_IDX, |n| n.next);

    loop {
        let head = arena.first().map_or(NONE_IDX, |n| n.next);
        if head == NONE_IDX {
            let order = stack.iter().map(|f| f.op_idx).collect();
            return PartitionSearchResult::Linearizable(order);
        }

        if let Some(node) = arena.get(entry).copied()
            && node.is_call
        {
            *total_explored = total_explored.saturating_add(1);
            if *total_explored > step_budget
                || ((*total_explored).trailing_zeros() >= 10
                    && start.elapsed().as_millis() >= u128::from(timeout_ms))
            {
                return PartitionSearchResult::Unknown {
                    explored_states: *total_explored,
                };
            }

            if let Some(op) = ops.get(node.op_idx)
                && let Some(next_state) = spec.step(&current_state, &op.input, &op.output)
            {
                let mut next_bits = linearized.clone();
                next_bits.set(node.op_idx);
                if visited.insert((next_bits.clone(), next_state.clone())) {
                    stack.push(SearchFrame {
                        call_node: entry,
                        saved_state: current_state,
                        op_idx: node.op_idx,
                    });
                    lift_pair(&mut arena, entry);
                    current_state = next_state;
                    linearized = next_bits;
                    entry = arena.first().map_or(NONE_IDX, |n| n.next);
                    continue;
                }
            }

            entry = node.next;
            continue;
        }

        // Hit the first Return node (or end of list): backtrack.
        let Some(frame) = stack.pop() else {
            return PartitionSearchResult::NonLinearizable;
        };
        unlift_pair(&mut arena, frame.call_node);
        linearized.clear(frame.op_idx);
        current_state = frame.saved_state;
        entry = arena.get(frame.call_node).map_or(NONE_IDX, |n| n.next);
    }
}

/// Delta-debugging minimizer for a failing partition history.
///
/// First narrows to the earliest failing time-ordered prefix `H[0..=f]` (so `H[0..f]`
/// is linearizable and `H[f]` triggers the first violation), then runs `ddmin` over the
/// setup ops `0..f` while preserving BOTH:
/// 1. `candidate` (with `H[f]` kept) is `NonLinearizable`, AND
/// 2. `candidate` without `H[f]` remains `Linearizable` (preventing spurious 1-op
///    "missing prerequisite" witnesses when dropping an essential setup write).
///
/// Respects a shared wall-clock `deadline` and treats `Unknown` conservatively
/// (never skipping past a potentially failing prefix).
fn minimize_failing_partition<S: SequentialSpec>(
    spec: &S,
    partition_ops: &[&TimedOp<S::Input, S::Output>],
    cfg: &LinearizabilityConfig,
    deadline: Instant,
) -> Vec<usize> {
    if partition_ops.len() <= 1 {
        return (0..partition_ops.len()).collect();
    }

    let probe_budget = (cfg.step_budget / 4).clamp(10_000, 100_000);
    let probe_timeout_cap = (cfg.timeout_ms / 4).clamp(250, 1_500);

    let check_subset = |indices: &[usize]| -> PartitionSearchResult {
        let now = Instant::now();
        if now >= deadline {
            return PartitionSearchResult::Unknown { explored_states: 0 };
        }
        let remaining_ms =
            u64::try_from(deadline.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
        if remaining_ms == 0 {
            return PartitionSearchResult::Unknown { explored_states: 0 };
        }
        let sub: Vec<&TimedOp<S::Input, S::Output>> = indices
            .iter()
            .filter_map(|&i| partition_ops.get(i).copied())
            .collect();
        let mut explored = 0usize;
        search_partition_wgl(
            spec,
            &sub,
            probe_budget,
            remaining_ms.min(probe_timeout_cap),
            now,
            &mut explored,
        )
    };

    // Sort indices in chronological completion order to locate the earliest failing prefix.
    let mut time_order: Vec<usize> = (0..partition_ops.len()).collect();
    time_order.sort_by_key(|&i| {
        partition_ops
            .get(i)
            .map_or((0, 0, 0), |op| (op.ret_ns, op.call_ns, op.op_id))
    });

    // Binary search for the smallest prefix `0..=fail_pos` that is NonLinearizable.
    // On `Unknown`, stop conservatively and keep `hi` (guaranteed NonLinearizable).
    let mut lo = 0usize;
    let mut hi = time_order.len().saturating_sub(1);
    while lo < hi {
        if Instant::now() >= deadline {
            break;
        }
        let mid = lo + (hi - lo) / 2;
        if let Some(prefix) = time_order.get(..=mid) {
            match check_subset(prefix) {
                PartitionSearchResult::NonLinearizable => hi = mid,
                PartitionSearchResult::Linearizable(_) => lo = mid + 1,
                PartitionSearchResult::Unknown { .. } => break,
            }
        } else {
            break;
        }
    }

    let fail_pos = hi;
    let Some(&trigger_idx) = time_order.get(fail_pos) else {
        return time_order;
    };
    if fail_pos == 0 {
        return vec![trigger_idx];
    }

    let mut prefix_ops: Vec<usize> = time_order.get(..fail_pos).unwrap_or(&[]).to_vec();

    if Instant::now() >= deadline {
        prefix_ops.push(trigger_idx);
        prefix_ops.sort_unstable();
        return prefix_ops;
    }

    let has_single_culprit = |cand_prefix: &[usize]| -> bool {
        let mut without_one = Vec::with_capacity(cand_prefix.len());
        for skip in 0..cand_prefix.len() {
            if Instant::now() >= deadline {
                return false;
            }
            without_one.clear();
            for (i, &op_idx) in cand_prefix.iter().enumerate() {
                if i != skip {
                    without_one.push(op_idx);
                }
            }
            without_one.push(trigger_idx);
            if matches!(
                check_subset(&without_one),
                PartitionSearchResult::Linearizable(_)
            ) {
                return true;
            }
        }
        false
    };

    let require_culprit = has_single_culprit(&prefix_ops);

    let is_valid_minimal_candidate = |cand_prefix: &[usize]| -> bool {
        if Instant::now() >= deadline {
            return false;
        }
        if !matches!(
            check_subset(cand_prefix),
            PartitionSearchResult::Linearizable(_)
        ) {
            return false;
        }
        let mut with_trigger = Vec::with_capacity(cand_prefix.len() + 1);
        with_trigger.extend_from_slice(cand_prefix);
        with_trigger.push(trigger_idx);
        if !matches!(
            check_subset(&with_trigger),
            PartitionSearchResult::NonLinearizable
        ) {
            return false;
        }
        if require_culprit {
            has_single_culprit(cand_prefix)
        } else {
            true
        }
    };

    // Quick check: if empty prefix + trigger already fails (and no culprit needed), return `[trigger_idx]`.
    if !require_culprit && is_valid_minimal_candidate(&[]) {
        return vec![trigger_idx];
    }

    let mut n = 2usize;
    while prefix_ops.len() > 1 && Instant::now() < deadline {
        let parts = n.min(prefix_ops.len());
        let base = prefix_ops.len() / parts;
        let rem = prefix_ops.len() % parts;
        let mut ranges = Vec::with_capacity(parts);
        let mut offset = 0usize;
        for i in 0..parts {
            let size = base + usize::from(i < rem);
            if size > 0 {
                ranges.push((offset, offset + size));
            }
            offset += size;
        }

        let mut reduced = false;

        // Try keeping a single chunk of the prefix.
        for &(start, end) in &ranges {
            if Instant::now() >= deadline {
                break;
            }
            if let Some(chunk) = prefix_ops.get(start..end)
                && !chunk.is_empty()
                && chunk.len() < prefix_ops.len()
                && is_valid_minimal_candidate(chunk)
            {
                prefix_ops = chunk.to_vec();
                n = 2;
                reduced = true;
                break;
            }
        }
        if reduced || Instant::now() >= deadline {
            continue;
        }

        // Try dropping a chunk of the prefix (complement).
        for &(start, end) in &ranges {
            if Instant::now() >= deadline {
                break;
            }
            let mut comp = Vec::with_capacity(prefix_ops.len().saturating_sub(end - start));
            for (idx, &val) in prefix_ops.iter().enumerate() {
                if idx < start || idx >= end {
                    comp.push(val);
                }
            }
            if !comp.is_empty()
                && comp.len() < prefix_ops.len()
                && is_valid_minimal_candidate(&comp)
            {
                prefix_ops = comp;
                n = n.saturating_sub(1).max(2);
                reduced = true;
                break;
            }
        }
        if reduced {
            continue;
        }

        if n < prefix_ops.len() {
            n = n.saturating_mul(2).min(prefix_ops.len());
        } else {
            break;
        }
    }

    prefix_ops.push(trigger_idx);
    prefix_ops.sort_unstable();
    prefix_ops
}

/// Render a crisp ASCII interval timeline for a slice of timed operations.
#[must_use]
pub fn render_timeline_ascii<S: SequentialSpec>(
    spec: &S,
    partition_label: &str,
    ops: &[&TimedOp<S::Input, S::Output>],
) -> String {
    const AXIS_WIDTH: usize = 40;

    if ops.is_empty() {
        return format!("Timeline (partition: {partition_label}, 0 ops)\n");
    }

    let mut ordered: Vec<&TimedOp<S::Input, S::Output>> = ops.to_vec();
    ordered.sort_by_key(|op| (op.call_ns, op.ret_ns, op.client_id, op.op_id));

    let min_t = ordered.iter().map(|o| o.call_ns).min().unwrap_or(0);
    let max_t = ordered
        .iter()
        .map(|o| o.ret_ns.max(o.call_ns))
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
        let end_col = scale_ts(
            op.ret_ns.max(op.call_ns).saturating_sub(min_t),
            span,
            AXIS_WIDTH - 1,
        )
        .max(start_col);

        let mut bar = vec![' '; AXIS_WIDTH];
        if start_col == end_col {
            if let Some(cell) = bar.get_mut(start_col) {
                *cell = '|';
            }
        } else {
            if let Some(cell) = bar.get_mut(start_col) {
                *cell = '[';
            }
            if let Some(cell) = bar.get_mut(end_col) {
                *cell = ']';
            }
            for col in (start_col + 1)..end_col {
                if let Some(cell) = bar.get_mut(col) {
                    *cell = '=';
                }
            }
        }
        let bar_str: String = bar.into_iter().collect();
        let desc = spec.describe_op(&op.input, &op.output);
        let _ = writeln!(
            out,
            "  C{:<2} #{:<3} | {bar_str} | {desc}",
            op.client_id, op.op_id
        );
    }

    out
}

fn scale_ts(offset: u64, span: u64, max_col: usize) -> usize {
    let scaled = u128::from(offset).saturating_mul(max_col as u128) / u128::from(span.max(1));
    usize::try_from(scaled).unwrap_or(max_col).min(max_col)
}

type PartitionOps<'a, S> = (
    <S as SequentialSpec>::PartitionKey,
    Vec<&'a TimedOp<<S as SequentialSpec>::Input, <S as SequentialSpec>::Output>>,
);

/// Check linearizability of a concurrent history `ops` against sequential specification `spec`
/// using Horn & Kroening P-Compositionality and Lowe's memoized WGL search.
#[must_use]
pub fn check_linearizability<S: SequentialSpec>(
    spec: &S,
    ops: &[TimedOp<S::Input, S::Output>],
    cfg: &LinearizabilityConfig,
) -> LinearizabilityOutcome {
    if ops.is_empty() {
        return LinearizabilityOutcome::Linearizable {
            witness_order: Vec::new(),
        };
    }

    let start = Instant::now();

    // P-Compositional partitioning: group operations by independent partition key.
    let mut partition_indices: FxHashMap<S::PartitionKey, usize> = FxHashMap::default();
    let mut partitions: Vec<PartitionOps<'_, S>> = Vec::new();
    for op in ops {
        let key = spec.partition_key(&op.input);
        if let Some(&p_idx) = partition_indices.get(&key) {
            if let Some((_, list)) = partitions.get_mut(p_idx) {
                list.push(op);
            }
        } else {
            let p_idx = partitions.len();
            partition_indices.insert(key.clone(), p_idx);
            partitions.push((key, vec![op]));
        }
    }

    let mut total_explored = 0usize;
    // Collect (synthetic_linearization_ts, partition_idx, pos_in_partition, op_id)
    // to stitch per-partition linearizations into a single real-time-valid global order.
    let mut global_witness: Vec<(u64, usize, usize, u32)> = Vec::with_capacity(ops.len());

    for (p_idx, (key, part_ops)) in partitions.iter().enumerate() {
        match search_partition_wgl(
            spec,
            part_ops,
            cfg.step_budget,
            cfg.timeout_ms,
            start,
            &mut total_explored,
        ) {
            PartitionSearchResult::Linearizable(local_order) => {
                let mut prev_lp = 0u64;
                for (pos, local_idx) in local_order.into_iter().enumerate() {
                    if let Some(op) = part_ops.get(local_idx) {
                        // Every valid linearization satisfies `max(prev_lp, op.call_ns) <= op.ret_ns`.
                        let lp = prev_lp.max(op.call_ns);
                        prev_lp = lp;
                        global_witness.push((lp, p_idx, pos, op.op_id));
                    }
                }
            }
            PartitionSearchResult::NonLinearizable => {
                let part_label = spec.describe_partition(key);
                let deadline = Instant::now() + Duration::from_millis(cfg.timeout_ms.max(250));
                let minimal_local = minimize_failing_partition(spec, part_ops, cfg, deadline);
                let minimal_refs: Vec<&TimedOp<S::Input, S::Output>> = minimal_local
                    .iter()
                    .filter_map(|&idx| part_ops.get(idx).copied())
                    .collect();
                let minimal_ops: Vec<u32> = minimal_refs.iter().map(|op| op.op_id).collect();
                let timeline_ascii = render_timeline_ascii(spec, &part_label, &minimal_refs);
                let op_summaries: Vec<String> = minimal_refs
                    .iter()
                    .map(|op| {
                        format!(
                            "#{} ({})",
                            op.op_id,
                            spec.describe_op(&op.input, &op.output)
                        )
                    })
                    .collect();
                let explanation = format!(
                    "no sequential linearization exists for partition `{part_label}` across {} minimal conflicting operations: {}",
                    minimal_ops.len(),
                    op_summaries.join("; ")
                );
                return LinearizabilityOutcome::NonLinearizable {
                    partition: part_label,
                    minimal_ops,
                    explanation,
                    timeline_ascii,
                };
            }
            PartitionSearchResult::Unknown { explored_states } => {
                let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                return LinearizabilityOutcome::Unknown {
                    explored_states,
                    elapsed_ms,
                };
            }
        }
    }

    global_witness.sort_unstable_by_key(|&(lp, p_idx, pos, _)| (lp, p_idx, pos));
    let witness_order = global_witness
        .into_iter()
        .map(|(_, _, _, op_id)| op_id)
        .collect();
    LinearizabilityOutcome::Linearizable { witness_order }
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
                    if status == 404 || status == 410 || status == 204 {
                        Some(CrudState::Deleted)
                    } else {
                        None
                    }
                }
            },
        }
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

/// Enforces HTTP `Idempotency-Key` semantics:
/// - At-most-once resource creation per `(endpoint, idempotency_key)`.
/// - Replays with the same payload hash must return the identical status and resource ID.
/// - Replays with a different payload hash must be rejected with `409` or `422`.
#[derive(Debug, Clone, Default)]
pub struct IdempotencySpec;

impl SequentialSpec for IdempotencySpec {
    type State = Option<IdempotencyRecord>;
    type Input = IdempotencyOp;
    type Output = IdempotencyResp;
    type PartitionKey = (String, String);

    fn init(&self) -> Self::State {
        None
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
        match state {
            None => {
                if (200..300).contains(&output.status) {
                    Some(Some(IdempotencyRecord {
                        payload_hash: input.payload_hash,
                        status: output.status,
                        resource_id: output.resource_id.clone(),
                    }))
                } else if output.status == 400 || output.status == 422 || output.status == 503 {
                    // Failed pre-commit attempt does not lock the idempotency key.
                    Some(None)
                } else {
                    None
                }
            }
            Some(rec) => {
                if input.payload_hash == rec.payload_hash {
                    // Identical replay: must return identical resource ID and compatible status.
                    let same_id = output.resource_id == rec.resource_id;
                    let compatible_status =
                        output.status == rec.status || (rec.status == 201 && output.status == 200);
                    (same_id && compatible_status).then(|| state.clone())
                } else {
                    // Payload hash mismatch: MUST reject with 409 or 422.
                    (output.status == 409 || output.status == 422).then(|| state.clone())
                }
            }
        }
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

/// Optimistic concurrency control (CAS) specification keyed by `(entity, key)`.
///
/// Concurrent writes carrying `If-Match: e0` permit strictly ONE `2xx` (`e0 -> e1`);
/// all other concurrent writers carrying `e0` MUST receive `412 Precondition Failed`.
/// `Read` with `If-None-Match: e` returns `304` iff the current tag equals `e`.
#[derive(Debug, Clone, Default)]
pub struct OptimisticCasSpec {
    pub initial_etag: Option<String>,
}

impl OptimisticCasSpec {
    /// Construct a CAS specification whose resource starts at `etag`.
    #[must_use]
    pub fn with_initial_etag(etag: impl Into<String>) -> Self {
        Self {
            initial_etag: Some(etag.into()),
        }
    }
}

impl SequentialSpec for OptimisticCasSpec {
    type State = Option<String>;
    type Input = CasOp;
    type Output = CasResp;
    type PartitionKey = (String, String);

    fn init(&self) -> Self::State {
        self.initial_etag.clone()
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
        match input {
            CasOp::Read { if_none_match, .. } => match (state, if_none_match) {
                (Some(cur), Some(inm)) if cur == inm => {
                    (output.status == 304).then(|| state.clone())
                }
                (Some(cur), _) => {
                    if output.status == 200
                        && output.etag.as_deref().is_none_or(|t| t == cur.as_str())
                    {
                        Some(state.clone())
                    } else {
                        None
                    }
                }
                (None, _) => (output.status == 404).then_some(None),
            },
            CasOp::Write {
                if_match, new_etag, ..
            } => match if_match {
                Some(expected) => {
                    if state.as_deref() == Some(expected.as_str()) {
                        if (200..300).contains(&output.status) {
                            let next_tag = output
                                .etag
                                .clone()
                                .or_else(|| new_etag.clone())
                                .unwrap_or_else(|| format!("{expected}#next"));
                            // A committed CAS write must advance the ETag version.
                            if next_tag == *expected {
                                return None;
                            }
                            Some(Some(next_tag))
                        } else {
                            None
                        }
                    } else {
                        // Stale ETag: MUST fail with 412 Precondition Failed.
                        (output.status == 412).then(|| state.clone())
                    }
                }
                None => {
                    if (200..300).contains(&output.status) {
                        let next_tag = output.etag.clone().or_else(|| new_etag.clone());
                        Some(next_tag.or_else(|| state.clone()))
                    } else {
                        None
                    }
                }
            },
        }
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
            // Only push a new snapshot / bump version when the underlying state actually changed,
            // so failed/no-op writes (e.g. `PUT -> 404`) never evict valid lag snapshots!
            if next_inner == *latest_snap {
                return Some(state.clone());
            }
            let next_ver = state.latest_version.saturating_add(1);
            let mut next = state.clone();
            next.history.push((next_ver, next_inner));
            let window = self.max_lag.saturating_add(1);
            if next.history.len() > window {
                let drop_count = next.history.len() - window;
                next.history.drain(0..drop_count);
            }
            next.latest_version = next_ver;
            next.client_floor.insert(input.client_id, next_ver);
            Some(next)
        }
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

const DEFAULT_WITNESS_MAX_STATES: usize = 4_096;

enum HttpProbeStatus {
    Checked {
        outcome: LinearizabilityOutcome,
        requests: FxHashMap<u32, ConcreteRequest>,
    },
    Unusable(String),
}

struct DiscoveredCasTarget {
    resource_url: String,
    create_url: Option<String>,
    create_payload: Option<JsonValue>,
    update_payload: JsonValue,
    item_template: Option<String>,
}

struct DiscoveredCollectionTarget {
    collection_url: String,
    create_payload: JsonValue,
    update_payload: JsonValue,
}

fn synthesize_op_payload(op: &Operation, table: &OperationTable, fallback: JsonValue) -> JsonValue {
    let schema_ref = op
        .request_content_types
        .iter()
        .find_map(|m| m.schema.as_ref())
        .or(op.request_body.as_ref());
    if let Some(sref) = schema_ref
        && let Ok(expr) = SchemaExpr::from_schema_ref(sref, &table.schemas)
        && let Ok(Some(witness)) = generate_witness(&expr, DEFAULT_WITNESS_MAX_STATES)
    {
        return witness;
    }
    fallback
}

fn synthesize_path_for_op(op: &Operation, table: &OperationTable) -> String {
    let mut parts = Vec::with_capacity(op.segments.len());
    for seg in &op.segments {
        match seg {
            Segment::Literal(lit) => parts.push(lit.to_string()),
            Segment::Param(name) => {
                let sample = op
                    .parameter(name.as_str())
                    .and_then(|p| p.schema.as_ref())
                    .and_then(|sref| SchemaExpr::from_schema_ref(sref, &table.schemas).ok())
                    .and_then(|expr| generate_witness(&expr, DEFAULT_WITNESS_MAX_STATES).ok())
                    .flatten()
                    .and_then(|v| match v {
                        JsonValue::String(s) if !s.is_empty() && !s.contains('/') => Some(s),
                        JsonValue::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "1".to_string());
                parts.push(sample);
            }
        }
    }
    format!("/{}", parts.join("/"))
}

fn parent_collection_path(op: &Operation) -> Option<String> {
    if !op.addresses_item() || op.segments.is_empty() {
        return None;
    }
    let parent_segs: Vec<String> = op
        .segments
        .iter()
        .take(op.segments.len().saturating_sub(1))
        .map(|seg| match seg {
            Segment::Literal(l) => l.to_string(),
            Segment::Param(p) => format!("{{{p}}}"),
        })
        .collect();
    Some(format!("/{}", parent_segs.join("/")))
}

fn discover_http_targets(
    base_url: &str,
    openapi_tables: &[Arc<OperationTable>],
) -> (
    Vec<DiscoveredCasTarget>,
    Vec<DiscoveredCollectionTarget>,
    Vec<DiscoveredCollectionTarget>,
) {
    let trimmed = base_url.trim_end_matches('/');
    let mut cas_targets: Vec<DiscoveredCasTarget> = Vec::new();
    let mut idem_targets: Vec<DiscoveredCollectionTarget> = Vec::new();
    let mut crud_targets: Vec<DiscoveredCollectionTarget> = Vec::new();

    // Index operations across OpenAPI tables by normalized path template.
    let mut posts_by_path: BTreeMap<String, (&Operation, &OperationTable)> = BTreeMap::new();
    let mut gets_by_path: BTreeMap<String, (&Operation, &OperationTable)> = BTreeMap::new();
    let mut puts_by_path: BTreeMap<String, (&Operation, &OperationTable)> = BTreeMap::new();

    for table in openapi_tables {
        for op in &table.operations {
            let path = if op.path.starts_with('/') {
                op.path.to_string()
            } else {
                format!("/{}", op.path)
            };
            if op.method == Method::POST {
                posts_by_path.entry(path).or_insert((op, table.as_ref()));
            } else if op.method == Method::GET {
                gets_by_path.entry(path).or_insert((op, table.as_ref()));
            } else if op.method == Method::PUT || op.method == Method::PATCH {
                puts_by_path.entry(path).or_insert((op, table.as_ref()));
            }
        }
    }

    // 1. Discover CAS targets: any PUT/PATCH route (preferring those with matching GET).
    for (put_path, (put_op, put_table)) in &puts_by_path {
        let update_payload =
            synthesize_op_payload(put_op, put_table, json!({ "value": "cas-probe" }));
        let parent = parent_collection_path(put_op);
        let (create_url, create_payload) = parent
            .as_ref()
            .and_then(|p| posts_by_path.get(p))
            .map_or((None, None), |(post_op, post_table)| {
                let col_path = synthesize_path_for_op(post_op, post_table);
                let payload =
                    synthesize_op_payload(post_op, post_table, json!({ "value": "cas-init" }));
                (Some(format!("{trimmed}{col_path}")), Some(payload))
            });
        let concrete_path = synthesize_path_for_op(put_op, put_table);
        let item_template = if put_op.addresses_item() {
            Some(put_path.clone())
        } else {
            None
        };
        cas_targets.push(DiscoveredCasTarget {
            resource_url: format!("{trimmed}{concrete_path}"),
            create_url,
            create_payload,
            update_payload,
            item_template,
        });
    }

    // 2. Discover Idempotency & CRUD targets from POST operations.
    for (post_path, (post_op, post_table)) in &posts_by_path {
        let col_path = synthesize_path_for_op(post_op, post_table);
        let collection_url = format!("{trimmed}{col_path}");
        let create_payload = synthesize_op_payload(
            post_op,
            post_table,
            json!({ "name": "idempotency-probe", "value": "init" }),
        );
        let matching_put = puts_by_path.iter().find_map(|(_, (put_op, put_table))| {
            (parent_collection_path(put_op).as_deref() == Some(post_path.as_str()))
                .then(|| synthesize_op_payload(put_op, put_table, create_payload.clone()))
        });
        let update_payload = matching_put.unwrap_or_else(|| create_payload.clone());

        idem_targets.push(DiscoveredCollectionTarget {
            collection_url: collection_url.clone(),
            create_payload: create_payload.clone(),
            update_payload: update_payload.clone(),
        });

        let has_item_get = gets_by_path.values().any(|(get_op, _)| {
            parent_collection_path(get_op).as_deref() == Some(post_path.as_str())
        });
        if has_item_get || !post_op.addresses_item() {
            crud_targets.push(DiscoveredCollectionTarget {
                collection_url,
                create_payload,
                update_payload,
            });
        }
    }

    // Fallback routes when no OpenAPI operations were provided.
    if openapi_tables.is_empty() {
        for url in [trimmed.to_string(), format!("{trimmed}/items/1")] {
            cas_targets.push(DiscoveredCasTarget {
                resource_url: url,
                create_url: None,
                create_payload: None,
                update_payload: json!({ "value": "v-0", "writer": 0 }),
                item_template: None,
            });
        }
        for url in [
            trimmed.to_string(),
            format!("{trimmed}/orders"),
            format!("{trimmed}/items"),
        ] {
            idem_targets.push(DiscoveredCollectionTarget {
                collection_url: url,
                create_payload: json!({ "name": "idempotency-probe", "amount": 42 }),
                update_payload: json!({ "value": "v-0" }),
            });
        }
        for url in [trimmed.to_string(), format!("{trimmed}/items")] {
            crud_targets.push(DiscoveredCollectionTarget {
                collection_url: url,
                create_payload: json!({ "value": "init" }),
                update_payload: json!({ "value": "v-0" }),
            });
        }
    }

    (cas_targets, idem_targets, crud_targets)
}

fn mutate_payload_for_worker(base: &JsonValue, idx: usize) -> JsonValue {
    let mut next = base.clone();
    if let Some(obj) = next.as_object_mut() {
        if let Some(v) = obj.get_mut("value")
            && v.is_string()
        {
            *v = JsonValue::String(format!("v-{idx}"));
            return next;
        }
        if let Some(v) = obj.get_mut("name")
            && v.is_string()
        {
            *v = JsonValue::String(format!("v-{idx}"));
            return next;
        }
        // Mutate first string field if present, else add writer marker if base is generic.
        for (_, val) in obj.iter_mut() {
            if val.is_string() {
                *val = JsonValue::String(format!("v-{idx}"));
                return next;
            }
        }
    }
    next
}

fn extract_tracked_value(body: &JsonValue) -> Option<String> {
    let obj = body.as_object()?;
    for key in ["value", "name", "title", "status"] {
        if let Some(s) = obj.get(key).and_then(JsonValue::as_str) {
            return Some(s.to_string());
        }
    }
    None
}

async fn check_cas_race_http_detailed(
    resource_url: &str,
    base_payload: &JsonValue,
    auth_header: Option<&str>,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> HttpProbeStatus {
    let workers = concurrency.max(2);
    let timeout = Duration::from_millis(cfg.timeout_ms.clamp(500, 10_000));
    let Ok(client) = reqwest::Client::builder().timeout(timeout).build() else {
        return HttpProbeStatus::Unusable("failed to build HTTP client".to_string());
    };

    let mut init_req = client.get(resource_url);
    if let Some(auth) = auth_header {
        init_req = init_req.header(http::header::AUTHORIZATION, auth);
    }
    let Ok(initial_resp) = init_req.send().await else {
        return HttpProbeStatus::Unusable(format!("GET {resource_url} transport failed"));
    };
    let init_status = initial_resp.status().as_u16();
    if !(200..300).contains(&init_status) {
        return HttpProbeStatus::Unusable(format!(
            "GET {resource_url} returned HTTP {init_status}"
        ));
    }
    let Some(initial_etag) = initial_resp
        .headers()
        .get(http::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
    else {
        return HttpProbeStatus::Unusable(format!("GET {resource_url} did not return an ETag"));
    };

    let origin = Instant::now();
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::with_capacity(workers);

    for idx in 0..workers {
        let client_c = client.clone();
        let url_c = resource_url.to_string();
        let etag_c = initial_etag.clone();
        let auth_c = auth_header.map(str::to_string);
        let body = mutate_payload_for_worker(base_payload, idx);
        let barrier_c = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier_c.wait().await;
            let call_ns = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let body_str = body.to_string();
            let mut req_builder = client_c
                .put(&url_c)
                .header(http::header::IF_MATCH, &etag_c)
                .header(http::header::CONTENT_TYPE, "application/json");
            let mut req_headers = vec![
                ("if-match".to_string(), etag_c.clone()),
                ("content-type".to_string(), "application/json".to_string()),
            ];
            if let Some(ref auth) = auth_c {
                req_builder = req_builder.header(http::header::AUTHORIZATION, auth);
                req_headers.push(("authorization".to_string(), auth.clone()));
            }
            let resp = req_builder.body(body_str.clone()).send().await;
            let ret_ns = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);

            let (status, resp_etag) = match resp {
                Ok(r) => {
                    let st = r.status().as_u16();
                    let et = r
                        .headers()
                        .get(http::header::ETAG)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    (st, et)
                }
                Err(_) => (599, None),
            };

            let op_id = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            let client_id = u16::try_from(idx + 1).unwrap_or(u16::MAX);
            let concrete = ConcreteRequest {
                method: "PUT".to_string(),
                url: url_c.clone(),
                host: None,
                headers: req_headers,
                body: Some(body_str),
            };
            let timed = TimedOp {
                op_id,
                client_id,
                call_ns,
                ret_ns: ret_ns.max(call_ns),
                input: CasOp::Write {
                    entity: "resource".to_string(),
                    key: url_c,
                    if_match: Some(etag_c),
                    new_etag: resp_etag.clone(),
                },
                output: CasResp {
                    status,
                    etag: resp_etag,
                },
            };
            (timed, concrete)
        }));
    }

    let mut ops = Vec::with_capacity(workers);
    let mut requests = FxHashMap::default();
    for handle in handles {
        if let Ok((op, req)) = handle.await {
            if matches!(op.output.status, 401 | 404 | 405) {
                continue;
            }
            requests.insert(op.op_id, req);
            ops.push(op);
        }
    }

    if ops.is_empty() {
        return HttpProbeStatus::Unusable(format!(
            "all concurrent PUT requests to {resource_url} returned 401/404/405"
        ));
    }

    let spec = OptimisticCasSpec::with_initial_etag(initial_etag);
    let outcome = check_linearizability(&spec, &ops, cfg);
    HttpProbeStatus::Checked { outcome, requests }
}

/// Drive concurrent `If-Match`/`ETag` CAS writers against `resource_url` and check
/// linearizability against [`OptimisticCasSpec`].
pub async fn check_cas_race_http(
    resource_url: &str,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> LinearizabilityOutcome {
    let base_payload = json!({ "value": "v-0", "writer": 0 });
    match check_cas_race_http_detailed(resource_url, &base_payload, None, concurrency, cfg).await {
        HttpProbeStatus::Checked { outcome, .. } => outcome,
        HttpProbeStatus::Unusable(_) => LinearizabilityOutcome::Unknown {
            explored_states: 0,
            elapsed_ms: 0,
        },
    }
}

async fn check_idempotency_race_http_detailed(
    collection_url: &str,
    payload: &JsonValue,
    auth_header: Option<&str>,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> HttpProbeStatus {
    let workers = concurrency.max(2);
    let timeout = Duration::from_millis(cfg.timeout_ms.clamp(500, 10_000));
    let Ok(client) = reqwest::Client::builder().timeout(timeout).build() else {
        return HttpProbeStatus::Unusable("failed to build HTTP client".to_string());
    };

    let idem_key = format!("ferrimock-lin-{}", uuid::Uuid::new_v4());
    let payload_hash = 0x1DE0_C0DEu64;

    let origin = Instant::now();
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::with_capacity(workers);

    for idx in 0..workers {
        let client_c = client.clone();
        let url_c = collection_url.to_string();
        let key_c = idem_key.clone();
        let payload_c = payload.clone();
        let auth_c = auth_header.map(str::to_string);
        let barrier_c = Arc::clone(&barrier);

        handles.push(tokio::spawn(async move {
            barrier_c.wait().await;
            let call_ns = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let body_str = payload_c.to_string();
            let mut req_builder = client_c
                .post(&url_c)
                .header("Idempotency-Key", &key_c)
                .header(http::header::CONTENT_TYPE, "application/json");
            let mut req_headers = vec![
                ("idempotency-key".to_string(), key_c.clone()),
                ("content-type".to_string(), "application/json".to_string()),
            ];
            if let Some(ref auth) = auth_c {
                req_builder = req_builder.header(http::header::AUTHORIZATION, auth);
                req_headers.push(("authorization".to_string(), auth.clone()));
            }
            let resp = req_builder.body(body_str.clone()).send().await;
            let ret_ns = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);

            let (status, resource_id) = match resp {
                Ok(r) => {
                    let st = r.status().as_u16();
                    let body_json = r.json::<JsonValue>().await.ok();
                    let id = body_json.as_ref().and_then(extract_json_id);
                    (st, id)
                }
                Err(_) => (599, None),
            };

            let op_id = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            let client_id = u16::try_from(idx + 1).unwrap_or(u16::MAX);
            let concrete = ConcreteRequest {
                method: "POST".to_string(),
                url: url_c.clone(),
                host: None,
                headers: req_headers,
                body: Some(body_str),
            };
            let timed = TimedOp {
                op_id,
                client_id,
                call_ns,
                ret_ns: ret_ns.max(call_ns),
                input: IdempotencyOp {
                    endpoint: url_c,
                    idempotency_key: key_c,
                    payload_hash,
                },
                output: IdempotencyResp {
                    status,
                    resource_id,
                },
            };
            (timed, concrete)
        }));
    }

    let mut ops = Vec::with_capacity(workers);
    let mut requests = FxHashMap::default();
    let mut created_ids: BTreeSet<String> = BTreeSet::new();

    for handle in handles {
        if let Ok((op, req)) = handle.await {
            if (200..300).contains(&op.output.status)
                && let Some(ref id) = op.output.resource_id
            {
                created_ids.insert(id.clone());
            }
            if matches!(op.output.status, 401 | 404 | 405) {
                continue;
            }
            requests.insert(op.op_id, req);
            ops.push(op);
        }
    }

    // Best-effort cleanup of resources created during the idempotency race.
    let col_base = collection_url.trim_end_matches('/');
    for id in created_ids {
        let del_url = format!("{col_base}/{id}");
        let mut del_req = client.delete(&del_url);
        if let Some(auth) = auth_header {
            del_req = del_req.header(http::header::AUTHORIZATION, auth);
        }
        let _ = del_req.send().await;
    }

    if ops.is_empty() {
        return HttpProbeStatus::Unusable(format!(
            "POST {collection_url} returned 401/404/405 for all concurrent requests"
        ));
    }

    let outcome = check_linearizability(&IdempotencySpec, &ops, cfg);
    HttpProbeStatus::Checked { outcome, requests }
}

/// Drive concurrent `POST` requests sharing the same `Idempotency-Key` and payload
/// against `collection_url` and check linearizability against [`IdempotencySpec`].
pub async fn check_idempotency_race_http(
    collection_url: &str,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> LinearizabilityOutcome {
    let payload = json!({ "name": "idempotency-probe", "amount": 42 });
    match check_idempotency_race_http_detailed(collection_url, &payload, None, concurrency, cfg)
        .await
    {
        HttpProbeStatus::Checked { outcome, .. } => outcome,
        HttpProbeStatus::Unusable(_) => LinearizabilityOutcome::Unknown {
            explored_states: 0,
            elapsed_ms: 0,
        },
    }
}

async fn check_crud_race_http_detailed(
    collection_url: &str,
    create_payload: &JsonValue,
    update_payload: &JsonValue,
    auth_header: Option<&str>,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> HttpProbeStatus {
    let workers = concurrency.max(2);
    let timeout = Duration::from_millis(cfg.timeout_ms.clamp(500, 10_000));
    let Ok(client) = reqwest::Client::builder().timeout(timeout).build() else {
        return HttpProbeStatus::Unusable("failed to build HTTP client".to_string());
    };

    let origin = Instant::now();
    let create_call = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let create_body_str = create_payload.to_string();
    let mut create_builder = client
        .post(collection_url)
        .header(http::header::CONTENT_TYPE, "application/json");
    let mut create_headers = vec![("content-type".to_string(), "application/json".to_string())];
    if let Some(auth) = auth_header {
        create_builder = create_builder.header(http::header::AUTHORIZATION, auth);
        create_headers.push(("authorization".to_string(), auth.to_string()));
    }
    let Ok(create_resp) = create_builder.body(create_body_str.clone()).send().await else {
        return HttpProbeStatus::Unusable(format!("POST {collection_url} transport failed"));
    };
    let create_ret = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let create_status = create_resp.status().as_u16();
    if !(200..300).contains(&create_status) {
        return HttpProbeStatus::Unusable(format!(
            "POST {collection_url} returned HTTP {create_status}"
        ));
    }
    let body_json = create_resp.json::<JsonValue>().await.ok();
    let Some(res_id) = body_json.as_ref().and_then(extract_json_id) else {
        return HttpProbeStatus::Unusable(format!(
            "POST {collection_url} response did not contain an identifiable resource ID"
        ));
    };
    let item_url = format!("{}/{res_id}", collection_url.trim_end_matches('/'));
    let initial_val = body_json
        .as_ref()
        .and_then(extract_tracked_value)
        .or_else(|| extract_tracked_value(create_payload))
        .unwrap_or_else(|| "init".to_string());

    let mut requests: FxHashMap<u32, ConcreteRequest> = FxHashMap::default();
    requests.insert(
        1,
        ConcreteRequest {
            method: "POST".to_string(),
            url: collection_url.to_string(),
            host: None,
            headers: create_headers,
            body: Some(create_body_str),
        },
    );

    let mut ops: Vec<TimedOp<CrudOp, CrudResp>> = vec![TimedOp {
        op_id: 1,
        client_id: 0,
        call_ns: create_call,
        ret_ns: create_ret.max(create_call),
        input: CrudOp::Create {
            entity: "item".to_string(),
            key: res_id.clone(),
            value: initial_val.clone(),
        },
        output: CrudResp {
            status: create_status,
            value: body_json.as_ref().and_then(extract_tracked_value),
        },
    }];

    // Issue concurrent GET and PUT operations on the created item.
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::with_capacity(workers);
    for idx in 0..workers {
        let client_c = client.clone();
        let url_c = item_url.clone();
        let key_c = res_id.clone();
        let auth_c = auth_header.map(str::to_string);
        let upd_body = mutate_payload_for_worker(update_payload, idx);
        let barrier_c = Arc::clone(&barrier);

        handles.push(tokio::spawn(async move {
            barrier_c.wait().await;
            let call_ns = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let is_write = idx % 2 == 0;
            let new_val = extract_tracked_value(&upd_body).unwrap_or_else(|| format!("v-{idx}"));
            let (resp, concrete) = if is_write {
                let body_str = upd_body.to_string();
                let mut builder = client_c
                    .put(&url_c)
                    .header(http::header::CONTENT_TYPE, "application/json");
                let mut hdrs = vec![("content-type".to_string(), "application/json".to_string())];
                if let Some(ref auth) = auth_c {
                    builder = builder.header(http::header::AUTHORIZATION, auth);
                    hdrs.push(("authorization".to_string(), auth.clone()));
                }
                let r = builder.body(body_str.clone()).send().await;
                let c = ConcreteRequest {
                    method: "PUT".to_string(),
                    url: url_c.clone(),
                    host: None,
                    headers: hdrs,
                    body: Some(body_str),
                };
                (r, c)
            } else {
                let mut builder = client_c.get(&url_c);
                let mut hdrs = Vec::new();
                if let Some(ref auth) = auth_c {
                    builder = builder.header(http::header::AUTHORIZATION, auth);
                    hdrs.push(("authorization".to_string(), auth.clone()));
                }
                let r = builder.send().await;
                let c = ConcreteRequest {
                    method: "GET".to_string(),
                    url: url_c.clone(),
                    host: None,
                    headers: hdrs,
                    body: None,
                };
                (r, c)
            };
            let ret_ns = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);

            let (status, observed_val) = match resp {
                Ok(r) => {
                    let st = r.status().as_u16();
                    let val = r
                        .json::<JsonValue>()
                        .await
                        .ok()
                        .and_then(|j| extract_tracked_value(&j));
                    (st, val)
                }
                Err(_) => (599, None),
            };

            let input = if is_write {
                CrudOp::Put {
                    entity: "item".to_string(),
                    key: key_c,
                    value: new_val,
                }
            } else {
                CrudOp::Get {
                    entity: "item".to_string(),
                    key: key_c,
                }
            };
            let op_id = u32::try_from(idx + 2).unwrap_or(u32::MAX);
            let client_id = u16::try_from(idx + 1).unwrap_or(u16::MAX);
            let timed = TimedOp {
                op_id,
                client_id,
                call_ns,
                ret_ns: ret_ns.max(call_ns),
                input,
                output: CrudResp {
                    status,
                    value: observed_val,
                },
            };
            (timed, concrete)
        }));
    }

    for handle in handles {
        if let Ok((op, req)) = handle.await
            && op.output.status != 405
        {
            requests.insert(op.op_id, req);
            ops.push(op);
        }
    }

    // Delete and follow with a read to verify no Use-After-Free resurrection.
    let del_call = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let mut del_builder = client.delete(&item_url);
    let mut del_hdrs = Vec::new();
    if let Some(auth) = auth_header {
        del_builder = del_builder.header(http::header::AUTHORIZATION, auth);
        del_hdrs.push(("authorization".to_string(), auth.to_string()));
    }
    if let Ok(del_resp) = del_builder.send().await {
        let del_ret = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let del_status = del_resp.status().as_u16();
        if del_status != 405 {
            let next_id = u32::try_from(ops.len() + 1).unwrap_or(u32::MAX);
            requests.insert(
                next_id,
                ConcreteRequest {
                    method: "DELETE".to_string(),
                    url: item_url.clone(),
                    host: None,
                    headers: del_hdrs.clone(),
                    body: None,
                },
            );
            ops.push(TimedOp {
                op_id: next_id,
                client_id: 0,
                call_ns: del_call,
                ret_ns: del_ret.max(del_call),
                input: CrudOp::Delete {
                    entity: "item".to_string(),
                    key: res_id.clone(),
                },
                output: CrudResp {
                    status: del_status,
                    value: None,
                },
            });

            if (200..300).contains(&del_status) {
                let get_call = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
                let mut get_builder = client.get(&item_url);
                if let Some(auth) = auth_header {
                    get_builder = get_builder.header(http::header::AUTHORIZATION, auth);
                }
                if let Ok(get_resp) = get_builder.send().await {
                    let get_ret = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    let get_status = get_resp.status().as_u16();
                    let observed_val = get_resp
                        .json::<JsonValue>()
                        .await
                        .ok()
                        .and_then(|j| extract_tracked_value(&j));
                    let next_id2 = u32::try_from(ops.len() + 1).unwrap_or(u32::MAX);
                    requests.insert(
                        next_id2,
                        ConcreteRequest {
                            method: "GET".to_string(),
                            url: item_url,
                            host: None,
                            headers: del_hdrs,
                            body: None,
                        },
                    );
                    ops.push(TimedOp {
                        op_id: next_id2,
                        client_id: 0,
                        call_ns: get_call,
                        ret_ns: get_ret.max(get_call),
                        input: CrudOp::Get {
                            entity: "item".to_string(),
                            key: res_id,
                        },
                        output: CrudResp {
                            status: get_status,
                            value: observed_val,
                        },
                    });
                }
            }
        }
    }

    let outcome = check_linearizability(&CrudSpec, &ops, cfg);
    HttpProbeStatus::Checked { outcome, requests }
}

/// Drive concurrent `CREATE -> (PUT / GET / DELETE)` operations on `collection_url`
/// and check linearizability against [`CrudSpec`].
pub async fn check_crud_race_http(
    collection_url: &str,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> LinearizabilityOutcome {
    let create_payload = json!({ "value": "init" });
    let update_payload = json!({ "value": "v-0" });
    match check_crud_race_http_detailed(
        collection_url,
        &create_payload,
        &update_payload,
        None,
        concurrency,
        cfg,
    )
    .await
    {
        HttpProbeStatus::Checked { outcome, .. } => outcome,
        HttpProbeStatus::Unusable(_) => LinearizabilityOutcome::Unknown {
            explored_states: 0,
            elapsed_ms: 0,
        },
    }
}

/// Active concurrent HTTP protocol-law driver.
///
/// Drives concurrent `If-Match`/`ETag` CAS races (`V080`), `Idempotency-Key`
/// creation races (`V081`), and concurrent CRUD read/write/delete histories
/// (`V082`) against `base_url`. Delegates to
/// [`run_concurrent_protocol_checks_with_context`] with no OpenAPI tables or
/// `Authorization` header.
pub async fn run_concurrent_protocol_checks(
    base_url: &str,
    concurrency: usize,
    cfg: &LinearizabilityConfig,
) -> CheckReport {
    run_concurrent_protocol_checks_with_context(base_url, concurrency, &[], None, cfg).await
}

/// OpenAPI- and auth-aware active concurrent HTTP protocol-law driver.
///
/// Discovers real CRUD/PUT/POST endpoints and request schemas from
/// `openapi_tables`, passes `auth_header` as `Authorization` when present,
/// cleans up created resources, and emits `FindingVerdict::Unchecked` when a
/// protocol probe receives zero usable responses.
pub async fn run_concurrent_protocol_checks_with_context(
    base_url: &str,
    concurrency: usize,
    openapi_tables: &[Arc<OperationTable>],
    auth_header: Option<&str>,
    cfg: &LinearizabilityConfig,
) -> CheckReport {
    let start = Instant::now();
    let trimmed = base_url.trim_end_matches('/');
    let mut findings: Vec<CheckFinding> = Vec::new();
    let mut bounded_ok_count = 0usize;

    let (cas_targets, idem_targets, crud_targets) = discover_http_targets(trimmed, openapi_tables);
    let timeout = Duration::from_millis(cfg.timeout_ms.clamp(500, 10_000));
    let cleanup_client = reqwest::Client::builder().timeout(timeout).build().ok();

    // 1. Optimistic CAS (`If-Match` / `ETag`) race -> V080 / cas-linearizability
    let mut cas_checked = false;
    let mut cas_last_reason = String::from("no candidate CAS endpoint discovered");
    for target in &cas_targets {
        // Optionally create a fresh resource when OpenAPI specifies a parent POST collection.
        let mut target_url = target.resource_url.clone();
        let mut created_for_cas: Option<String> = None;

        if let (Some(create_url), Some(create_payload), Some(client)) = (
            target.create_url.as_deref(),
            target.create_payload.as_ref(),
            cleanup_client.as_ref(),
        ) {
            let mut req = client.post(create_url).json(create_payload);
            if let Some(auth) = auth_header {
                req = req.header(http::header::AUTHORIZATION, auth);
            }
            if let Ok(resp) = req.send().await
                && resp.status().is_success()
                && let Ok(body_json) = resp.json::<JsonValue>().await
                && let Some(id) = extract_json_id(&body_json)
            {
                let item_url = if let Some(ref tmpl) = target.item_template {
                    let prefix = create_url.trim_end_matches('/');
                    let _ = tmpl;
                    format!("{prefix}/{id}")
                } else {
                    format!("{}/{id}", create_url.trim_end_matches('/'))
                };
                target_url.clone_from(&item_url);
                created_for_cas = Some(item_url);
            }
        }

        let probe = check_cas_race_http_detailed(
            &target_url,
            &target.update_payload,
            auth_header,
            concurrency,
            cfg,
        )
        .await;

        if let (Some(del_url), Some(client)) = (created_for_cas, cleanup_client.as_ref()) {
            let mut del_req = client.delete(&del_url);
            if let Some(auth) = auth_header {
                del_req = del_req.header(http::header::AUTHORIZATION, auth);
            }
            let _ = del_req.send().await;
        }

        match probe {
            HttpProbeStatus::Checked { outcome, requests } => {
                cas_checked = true;
                match outcome {
                    LinearizabilityOutcome::Linearizable { ref witness_order }
                        if !witness_order.is_empty() =>
                    {
                        bounded_ok_count += 1;
                    }
                    LinearizabilityOutcome::NonLinearizable {
                        partition,
                        minimal_ops,
                        explanation,
                        timeline_ascii,
                    } => {
                        findings.push(linearizability_violation_finding(
                            "V080",
                            "cas-linearizability",
                            &partition,
                            &explanation,
                            &timeline_ascii,
                            "PUT",
                            &target_url,
                            &minimal_ops,
                            &requests,
                            "Enforce atomic ETag/version compare-and-swap on writes carrying `If-Match` and return `412 Precondition Failed` to losing concurrent writers.",
                        ));
                    }
                    LinearizabilityOutcome::Unknown {
                        explored_states,
                        elapsed_ms,
                    } => {
                        findings.push(linearizability_unknown_finding(
                            "U080",
                            "cas-linearizability",
                            &target_url,
                            explored_states,
                            elapsed_ms,
                        ));
                    }
                    LinearizabilityOutcome::Linearizable { .. } => {
                        cas_checked = false;
                        cas_last_reason = "CAS history was empty".to_string();
                        continue;
                    }
                }
                break;
            }
            HttpProbeStatus::Unusable(reason) => {
                cas_last_reason = reason;
            }
        }
    }
    if !cas_checked {
        findings.push(linearizability_unchecked_finding(
            "U080",
            "cas-linearizability",
            trimmed,
            &format!("CAS linearizability unchecked: {cas_last_reason}"),
        ));
    }

    // 2. Idempotency-Key creation race -> V081 / idempotency-linearizability
    let mut idem_checked = false;
    let mut idem_last_reason = String::from("no candidate POST collection endpoint discovered");
    for target in &idem_targets {
        match check_idempotency_race_http_detailed(
            &target.collection_url,
            &target.create_payload,
            auth_header,
            concurrency,
            cfg,
        )
        .await
        {
            HttpProbeStatus::Checked { outcome, requests } => {
                idem_checked = true;
                match outcome {
                    LinearizabilityOutcome::Linearizable { ref witness_order }
                        if !witness_order.is_empty() =>
                    {
                        bounded_ok_count += 1;
                    }
                    LinearizabilityOutcome::NonLinearizable {
                        partition,
                        minimal_ops,
                        explanation,
                        timeline_ascii,
                    } => {
                        findings.push(linearizability_violation_finding(
                            "V081",
                            "idempotency-linearizability",
                            &partition,
                            &explanation,
                            &timeline_ascii,
                            "POST",
                            &target.collection_url,
                            &minimal_ops,
                            &requests,
                            "Atomically lock/deduplicate concurrent requests sharing the same `Idempotency-Key` so at most one resource is created and replays return the identical ID.",
                        ));
                    }
                    LinearizabilityOutcome::Unknown {
                        explored_states,
                        elapsed_ms,
                    } => {
                        findings.push(linearizability_unknown_finding(
                            "U081",
                            "idempotency-linearizability",
                            &target.collection_url,
                            explored_states,
                            elapsed_ms,
                        ));
                    }
                    LinearizabilityOutcome::Linearizable { .. } => {
                        idem_checked = false;
                        idem_last_reason = "idempotency history was empty".to_string();
                        continue;
                    }
                }
                break;
            }
            HttpProbeStatus::Unusable(reason) => {
                idem_last_reason = reason;
            }
        }
    }
    if !idem_checked {
        findings.push(linearizability_unchecked_finding(
            "U081",
            "idempotency-linearizability",
            trimmed,
            &format!("Idempotency linearizability unchecked: {idem_last_reason}"),
        ));
    }

    // 3. Concurrent CRUD history -> V082 / crud-linearizability
    let mut crud_checked = false;
    let mut crud_last_reason = String::from("no candidate CRUD collection endpoint discovered");
    for target in &crud_targets {
        match check_crud_race_http_detailed(
            &target.collection_url,
            &target.create_payload,
            &target.update_payload,
            auth_header,
            concurrency,
            cfg,
        )
        .await
        {
            HttpProbeStatus::Checked { outcome, requests } => {
                crud_checked = true;
                match outcome {
                    LinearizabilityOutcome::Linearizable { ref witness_order }
                        if !witness_order.is_empty() =>
                    {
                        bounded_ok_count += 1;
                    }
                    LinearizabilityOutcome::NonLinearizable {
                        partition,
                        minimal_ops,
                        explanation,
                        timeline_ascii,
                    } => {
                        findings.push(linearizability_violation_finding(
                            "V082",
                            "crud-linearizability",
                            &partition,
                            &explanation,
                            &timeline_ascii,
                            "POST",
                            &target.collection_url,
                            &minimal_ops,
                            &requests,
                            "Ensure concurrent CRUD operations provide linearizable read-your-writes and prevent deleted resources from returning 200.",
                        ));
                    }
                    LinearizabilityOutcome::Unknown {
                        explored_states,
                        elapsed_ms,
                    } => {
                        findings.push(linearizability_unknown_finding(
                            "U082",
                            "crud-linearizability",
                            &target.collection_url,
                            explored_states,
                            elapsed_ms,
                        ));
                    }
                    LinearizabilityOutcome::Linearizable { .. } => {
                        crud_checked = false;
                        crud_last_reason = "CRUD history was empty".to_string();
                        continue;
                    }
                }
                break;
            }
            HttpProbeStatus::Unusable(reason) => {
                crud_last_reason = reason;
            }
        }
    }
    if !crud_checked {
        findings.push(linearizability_unchecked_finding(
            "U082",
            "crud-linearizability",
            trimmed,
            &format!("CRUD linearizability unchecked: {crud_last_reason}"),
        ));
    }

    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let check_cfg = CheckConfig::default().with_rules(vec![CheckCategory::Linearizability]);
    CheckReport::from_parts(findings, 0, bounded_ok_count, elapsed_ms, &check_cfg)
}

#[allow(clippy::too_many_arguments)]
fn linearizability_violation_finding(
    code: &str,
    rule: &str,
    partition: &str,
    explanation: &str,
    timeline_ascii: &str,
    fallback_method: &str,
    fallback_url: &str,
    minimal_ops: &[u32],
    requests: &FxHashMap<u32, ConcreteRequest>,
    fix_hint: &str,
) -> CheckFinding {
    let steps = minimal_ops
        .iter()
        .map(|op_id| {
            let request = requests
                .get(op_id)
                .cloned()
                .unwrap_or_else(|| ConcreteRequest::new(fallback_method, fallback_url));
            TraceStep {
                request,
                advance_clock_ms: None,
                expected_note: Some("linearizable response".to_string()),
                actual_note: Some(format!("conflicting op #{op_id}")),
            }
        })
        .collect();

    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Linearizability,
        severity: DiagnosticSeverity::Error,
        verdict: FindingVerdict::Violated,
        subject: partition.to_string(),
        message: explanation.to_string(),
        location: Some(fallback_url.to_string()),
        fix_hint: Some(fix_hint.to_string()),
        counterexample: Some(Counterexample {
            summary: format!("non-linearizable concurrent history on `{partition}`"),
            steps,
            loop_start: None,
            self_verified: true,
            timeline_ascii: Some(timeline_ascii.to_string()),
        }),
    }
}

fn linearizability_unknown_finding(
    code: &str,
    rule: &str,
    subject: &str,
    explored_states: usize,
    elapsed_ms: u64,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Linearizability,
        severity: DiagnosticSeverity::Warning,
        verdict: FindingVerdict::Unchecked,
        subject: subject.to_string(),
        message: format!(
            "linearizability search exceeded budget after {explored_states} states ({elapsed_ms}ms)"
        ),
        location: Some(subject.to_string()),
        fix_hint: Some(
            "Increase `step_budget` or `timeout_ms` in LinearizabilityConfig.".to_string(),
        ),
        counterexample: None,
    }
}

fn linearizability_unchecked_finding(
    code: &str,
    rule: &str,
    subject: &str,
    message: &str,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Linearizability,
        severity: DiagnosticSeverity::Info,
        verdict: FindingVerdict::Unchecked,
        subject: subject.to_string(),
        message: message.to_string(),
        location: Some(subject.to_string()),
        fix_hint: Some(
            "Provide an OpenAPI specification or responsive endpoint supporting this protocol law."
                .to_string(),
        ),
        counterexample: None,
    }
}

fn extract_json_id(value: &JsonValue) -> Option<String> {
    let obj = value.as_object()?;
    for key in ["id", "_id", "uuid", "key"] {
        if let Some(v) = obj.get(key) {
            if let Some(s) = v.as_str() {
                return Some(s.to_string());
            }
            if v.is_number() {
                return Some(v.to_string());
            }
        }
    }
    if let Some(data) = obj.get("data").and_then(JsonValue::as_object) {
        for key in ["id", "_id", "uuid", "key"] {
            if let Some(v) = data.get(key) {
                if let Some(s) = v.as_str() {
                    return Some(s.to_string());
                }
                if v.is_number() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}
