//! Dependency-preserving `ddmin` sequence & structural payload shrinking.
//!
//! Reduces long failing multi-step HTTP sequences (e.g. 20-30 steps from stateful
//! differential fuzzing) down to 1-minimal reproducible counterexamples without
//! ever pruning a producer step while a surviving consumer still references one
//! of its produced variables. Also provides structural JSON payload, query, and
//! header shrinking.

use std::future::Future;

use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};

/// A single symbolic HTTP step in a stateful test or differential sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolicStep {
    /// Stable identifier of this step within the originating sequence.
    pub id: usize,
    /// HTTP method (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`, ...).
    pub method: String,
    /// Path template potentially containing `{var}` references (e.g. `/users/{user_id}`).
    pub path_template: String,
    /// Request headers as `(name, value)` pairs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// Query parameters as `(name, value)` pairs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query: Vec<(String, String)>,
    /// Optional JSON request body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<JsonValue>,
    /// Symbolic variable names produced (extracted) by executing this step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub produces: Vec<String>,
    /// Symbolic variable names consumed by this step (must be produced by an earlier step).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consumes: Vec<String>,
}

impl SymbolicStep {
    /// Construct a minimal symbolic step with method and path template.
    #[must_use]
    pub fn new(id: usize, method: impl Into<String>, path_template: impl Into<String>) -> Self {
        Self {
            id,
            method: method.into(),
            path_template: path_template.into(),
            headers: Vec::new(),
            query: Vec::new(),
            body: None,
            produces: Vec::new(),
            consumes: Vec::new(),
        }
    }
}

/// Returns `true` if every variable consumed by a step in `steps` was produced
/// by a strictly earlier step in `steps`.
#[must_use]
pub fn is_dependency_valid(steps: &[SymbolicStep]) -> bool {
    let mut available: FxHashSet<&str> = FxHashSet::default();
    for step in steps {
        for var in &step.consumes {
            if !available.contains(var.as_str()) {
                return false;
            }
        }
        for var in &step.produces {
            available.insert(var.as_str());
        }
    }
    true
}

/// Internal validity check scoped to variables actually produced somewhere in the
/// original sequence (allowing pre-bound/external variables if any existed).
fn is_dependency_valid_within(steps: &[SymbolicStep], produced_anywhere: &FxHashSet<String>) -> bool {
    let mut available: FxHashSet<&str> = FxHashSet::default();
    for step in steps {
        for var in &step.consumes {
            if produced_anywhere.contains(var.as_str()) && !available.contains(var.as_str()) {
                return false;
            }
        }
        for var in &step.produces {
            available.insert(var.as_str());
        }
    }
    true
}

/// Given a set of selected indices in `current`, transitively include the latest
/// preceding producer for every consumed variable (that belongs to
/// `produced_anywhere`) so the resulting subsequence is dependency-valid.
fn dependency_closure(
    current: &[SymbolicStep],
    initial_indices: &[usize],
    produced_anywhere: &FxHashSet<String>,
) -> Vec<usize> {
    let mut selected = vec![false; current.len()];
    for &idx in initial_indices {
        if let Some(slot) = selected.get_mut(idx) {
            *slot = true;
        }
    }

    loop {
        let mut added = false;
        let mut available: FxHashSet<&str> = FxHashSet::default();

        for (idx, step) in current.iter().enumerate() {
            if !selected.get(idx).copied().unwrap_or(false) {
                continue;
            }
            for var in &step.consumes {
                if produced_anywhere.contains(var.as_str()) && !available.contains(var.as_str()) {
                    // Find the nearest strictly earlier step that produces `var`.
                    if let Some(prod_idx) = (0..idx).rev().find(|&j| {
                        current
                            .get(j)
                            .is_some_and(|s| s.produces.iter().any(|p| p == var))
                    }) && let Some(slot) = selected.get_mut(prod_idx)
                        && !*slot
                    {
                        *slot = true;
                        added = true;
                    }
                }
            }
            for var in &step.produces {
                available.insert(var.as_str());
            }
        }

        if !added {
            break;
        }
    }

    selected
        .iter()
        .enumerate()
        .filter_map(|(i, &keep)| keep.then_some(i))
        .collect()
}

/// Default maximum number of reproduction probes performed during shrinking.
pub const DEFAULT_MAX_SHRINK_PROBES: usize = 200;

#[derive(Debug, Clone, Copy)]
struct ProbeBudget {
    remaining: usize,
}

impl ProbeBudget {
    const fn new(max_probes: usize) -> Self {
        Self {
            remaining: max_probes,
        }
    }

    const fn exhausted(self) -> bool {
        self.remaining == 0
    }

    fn try_consume(&mut self) -> bool {
        if self.remaining == 0 {
            false
        } else {
            self.remaining -= 1;
            true
        }
    }
}

/// Drop any step whose consumed variable (from `produced_anywhere`) is no longer
/// produced by an earlier surviving step, preserving original slice indices.
fn prune_orphaned_consumers_indexed(
    steps: &[(usize, SymbolicStep)],
    produced_anywhere: &FxHashSet<String>,
) -> Vec<(usize, SymbolicStep)> {
    let mut kept = Vec::with_capacity(steps.len());
    let mut available: FxHashSet<&str> = FxHashSet::default();
    for (orig_idx, step) in steps {
        let satisfied = step
            .consumes
            .iter()
            .all(|v| !produced_anywhere.contains(v.as_str()) || available.contains(v.as_str()));
        if satisfied {
            for p in &step.produces {
                available.insert(p.as_str());
            }
            kept.push((*orig_idx, step.clone()));
        }
    }
    kept
}

/// Partition `len` items into `n` contiguous `(start, end)` ranges.
fn chunk_ranges(len: usize, n: usize) -> Vec<(usize, usize)> {
    let parts = n.max(1).min(len.max(1));
    let base = len / parts;
    let rem = len % parts;
    let mut ranges = Vec::with_capacity(parts);
    let mut offset = 0usize;
    for i in 0..parts {
        let size = base + usize::from(i < rem);
        let end = offset + size;
        if size > 0 {
            ranges.push((offset, end));
        }
        offset = end;
    }
    ranges
}

/// Dependency-preserving Zeller's delta-debugging (`ddmin`) sequence shrinker
/// with default probe budget ([`DEFAULT_MAX_SHRINK_PROBES`]).
///
/// Repeatedly reduces `sequence` while preserving two invariants:
/// 1. `reproduces(candidate).await` returns `true`.
/// 2. No producer step $a_j$ is ever pruned while a surviving consumer step
///    $a_k\ (k > j)$ still references a variable in `a_j.produces`.
///
/// Returns a dependency-valid failing subsequence minimized within the probe budget.
pub async fn shrink_sequence_async<F, Fut>(
    sequence: &[SymbolicStep],
    reproduces: F,
) -> Vec<SymbolicStep>
where
    F: FnMut(Vec<SymbolicStep>) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    shrink_sequence_async_with_budget(sequence, DEFAULT_MAX_SHRINK_PROBES, reproduces).await
}

/// Dependency-preserving Zeller's delta-debugging (`ddmin`) sequence shrinker
/// capped at `max_probes` invocations of `reproduces`.
pub async fn shrink_sequence_async_with_budget<F, Fut>(
    sequence: &[SymbolicStep],
    max_probes: usize,
    mut reproduces: F,
) -> Vec<SymbolicStep>
where
    F: FnMut(Vec<SymbolicStep>) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    if sequence.len() <= 1 || max_probes == 0 {
        return sequence.to_vec();
    }

    let produced_anywhere: FxHashSet<String> = sequence
        .iter()
        .flat_map(|s| s.produces.iter().cloned())
        .collect();

    let mut current: Vec<(usize, SymbolicStep)> = sequence.iter().cloned().enumerate().collect();
    let mut tested_index_sets: FxHashSet<Vec<usize>> = FxHashSet::default();
    tested_index_sets.insert((0..sequence.len()).collect());

    let mut budget = ProbeBudget::new(max_probes);
    let mut n = 2usize;

    while current.len() > 1 && !budget.exhausted() {
        let ranges = chunk_ranges(current.len(), n);
        let mut reduced = false;
        let current_steps: Vec<SymbolicStep> = current.iter().map(|(_, s)| s.clone()).collect();

        // Phase 1: Try keeping only a single chunk (closed under producer dependencies).
        for &(start, end) in &ranges {
            if budget.exhausted() {
                break;
            }
            let chunk_indices: Vec<usize> = (start..end).collect();
            let closed = dependency_closure(&current_steps, &chunk_indices, &produced_anywhere);
            if closed.is_empty() || closed.len() >= current.len() {
                continue;
            }
            let candidate_indexed: Vec<(usize, SymbolicStep)> = closed
                .iter()
                .filter_map(|&idx| current.get(idx).cloned())
                .collect();
            let candidate: Vec<SymbolicStep> = candidate_indexed
                .iter()
                .map(|(_, s)| s.clone())
                .collect();
            if !is_dependency_valid_within(&candidate, &produced_anywhere) {
                continue;
            }
            let key: Vec<usize> = candidate_indexed.iter().map(|(orig, _)| *orig).collect();
            if !tested_index_sets.insert(key) {
                continue;
            }
            if !budget.try_consume() {
                break;
            }
            if reproduces(candidate).await {
                current = candidate_indexed;
                n = 2;
                reduced = true;
                break;
            }
        }

        if reduced || budget.exhausted() {
            continue;
        }

        // Phase 2: Try removing one chunk (its complement, pruning any consumers orphaned by it).
        for &(start, end) in &ranges {
            if budget.exhausted() {
                break;
            }
            let mut raw_complement = Vec::with_capacity(current.len().saturating_sub(end - start));
            for (idx, item) in current.iter().enumerate() {
                if idx < start || idx >= end {
                    raw_complement.push(item.clone());
                }
            }
            let candidate_indexed =
                prune_orphaned_consumers_indexed(&raw_complement, &produced_anywhere);
            if candidate_indexed.is_empty() || candidate_indexed.len() >= current.len() {
                continue;
            }
            let candidate: Vec<SymbolicStep> = candidate_indexed
                .iter()
                .map(|(_, s)| s.clone())
                .collect();
            if !is_dependency_valid_within(&candidate, &produced_anywhere) {
                continue;
            }
            let key: Vec<usize> = candidate_indexed.iter().map(|(orig, _)| *orig).collect();
            if !tested_index_sets.insert(key) {
                continue;
            }
            if !budget.try_consume() {
                break;
            }
            if reproduces(candidate).await {
                current = candidate_indexed;
                n = n.saturating_sub(1).max(2);
                reduced = true;
                break;
            }
        }

        if reduced {
            continue;
        }

        if n < current.len() {
            n = n.saturating_mul(2).min(current.len());
        } else {
            break;
        }
    }

    current.into_iter().map(|(_, s)| s).collect()
}

/// Structurally shrink a JSON value while keeping `reproduces(candidate).await == true`,
/// capped at [`DEFAULT_MAX_SHRINK_PROBES`].
///
/// Shrinks in priority order:
/// 1. Objects: greedily drops keys one-by-one, then recursively shrinks remaining values.
/// 2. Arrays: tries `[]`, then single elements, then drops elements one-by-one, then shrinks elements.
/// 3. Strings: tries `""`, `"a"`, prefix/suffix halving, and middle-chunk removal.
/// 4. Numbers: shrinks toward `0` (trying `0`, `1`, `-1`, halving; preserves `u64 > i64::MAX`).
pub async fn shrink_json_value<F, Fut>(initial: &JsonValue, reproduces: F) -> JsonValue
where
    F: FnMut(JsonValue) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    shrink_json_value_with_budget(initial, DEFAULT_MAX_SHRINK_PROBES, reproduces).await
}

/// Structurally shrink a JSON value capped at `max_probes` invocations of `reproduces`.
pub async fn shrink_json_value_with_budget<F, Fut>(
    initial: &JsonValue,
    max_probes: usize,
    mut reproduces: F,
) -> JsonValue
where
    F: FnMut(JsonValue) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    let mut root = initial.clone();
    let mut path: Vec<JsonSeg> = Vec::new();
    let mut budget = ProbeBudget::new(max_probes);
    shrink_at_path(&mut root, &mut path, &mut budget, &mut reproduces).await;
    root
}

const MAX_JSON_SHRINK_DEPTH: usize = 24;

#[derive(Debug, Clone)]
enum JsonSeg {
    Key(String),
    Index(usize),
}

fn get_at_path<'a>(root: &'a JsonValue, path: &[JsonSeg]) -> Option<&'a JsonValue> {
    let mut cur = root;
    for seg in path {
        cur = match seg {
            JsonSeg::Key(k) => cur.as_object()?.get(k)?,
            JsonSeg::Index(i) => cur.as_array()?.get(*i)?,
        };
    }
    Some(cur)
}

fn set_at_path(root: &mut JsonValue, path: &[JsonSeg], val: JsonValue) -> bool {
    let mut cur = root;
    for seg in path {
        cur = match seg {
            JsonSeg::Key(k) => match cur.as_object_mut().and_then(|m| m.get_mut(k)) {
                Some(next) => next,
                None => return false,
            },
            JsonSeg::Index(i) => match cur.as_array_mut().and_then(|a| a.get_mut(*i)) {
                Some(next) => next,
                None => return false,
            },
        };
    }
    *cur = val;
    true
}

/// Replace value at `path` with `candidate`; test `reproduces(root.clone())`;
/// if it reproduces keep `candidate`, otherwise restore the original value.
async fn try_replace_at<F, Fut>(
    root: &mut JsonValue,
    path: &[JsonSeg],
    candidate: JsonValue,
    budget: &mut ProbeBudget,
    reproduces: &mut F,
) -> bool
where
    F: FnMut(JsonValue) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    if !budget.try_consume() {
        return false;
    }
    let Some(saved) = get_at_path(root, path).cloned() else {
        return false;
    };
    if !set_at_path(root, path, candidate) {
        return false;
    }
    if reproduces(root.clone()).await {
        true
    } else {
        let _ = set_at_path(root, path, saved);
        false
    }
}

fn shrink_at_path<'a, F, Fut>(
    root: &'a mut JsonValue,
    path: &'a mut Vec<JsonSeg>,
    budget: &'a mut ProbeBudget,
    reproduces: &'a mut F,
) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'a>>
where
    F: FnMut(JsonValue) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    Box::pin(async move {
        if path.len() >= MAX_JSON_SHRINK_DEPTH || budget.exhausted() {
            return;
        }
        let Some(current) = get_at_path(root, path).cloned() else {
            return;
        };
        match current {
            JsonValue::Null | JsonValue::Bool(_) => {}
            JsonValue::Number(num) => shrink_number_at(root, path, num, budget, reproduces).await,
            JsonValue::String(s) => shrink_string_at(root, path, s, budget, reproduces).await,
            JsonValue::Array(items) => {
                shrink_array_at(root, path, items, budget, reproduces).await;
            }
            JsonValue::Object(map) => {
                shrink_object_at(root, path, map, budget, reproduces).await;
            }
        }
    })
}

async fn shrink_number_at<F, Fut>(
    root: &mut JsonValue,
    path: &[JsonSeg],
    num: JsonNumber,
    budget: &mut ProbeBudget,
    reproduces: &mut F,
) where
    F: FnMut(JsonValue) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    if let Some(mut cur) = num.as_i64() {
        if cur == 0 {
            return;
        }
        for &target in &[0i64, 1, -1] {
            if budget.exhausted() {
                return;
            }
            if target != cur && target.unsigned_abs() < cur.unsigned_abs() {
                let cand = JsonValue::Number(JsonNumber::from(target));
                if try_replace_at(root, path, cand, budget, reproduces).await {
                    cur = target;
                    if cur == 0 {
                        return;
                    }
                }
            }
        }
        if cur > 0 {
            let mut lo = 0i64;
            let mut hi = cur;
            while lo < hi && !budget.exhausted() {
                let mid = lo + (hi - lo) / 2;
                let cand = JsonValue::Number(JsonNumber::from(mid));
                if try_replace_at(root, path, cand, budget, reproduces).await {
                    hi = mid;
                } else {
                    lo = mid.saturating_add(1);
                }
            }
        } else {
            let mut lo = cur;
            let mut hi = 0i64;
            while lo < hi && !budget.exhausted() {
                let half_dist = hi.abs_diff(lo) / 2;
                let mid = hi - i64::try_from(half_dist).unwrap_or(i64::MAX);
                if mid == lo {
                    break;
                }
                let cand = JsonValue::Number(JsonNumber::from(mid));
                if try_replace_at(root, path, cand, budget, reproduces).await {
                    lo = mid;
                } else {
                    hi = mid.saturating_sub(1);
                }
            }
        }
        return;
    }

    if let Some(mut cur) = num.as_u64() {
        if cur == 0 {
            return;
        }
        for &target in &[0u64, 1] {
            if budget.exhausted() {
                return;
            }
            if target < cur {
                let cand = JsonValue::Number(JsonNumber::from(target));
                if try_replace_at(root, path, cand, budget, reproduces).await {
                    cur = target;
                    if cur == 0 {
                        return;
                    }
                }
            }
        }
        let mut lo = 0u64;
        let mut hi = cur;
        while lo < hi && !budget.exhausted() {
            let mid = lo + (hi - lo) / 2;
            let cand = JsonValue::Number(JsonNumber::from(mid));
            if try_replace_at(root, path, cand, budget, reproduces).await {
                hi = mid;
            } else {
                lo = mid.saturating_add(1);
            }
        }
        return;
    }

    if let Some(mut cur) = num.as_f64() {
        if !cur.is_finite() || cur.abs() <= f64::EPSILON {
            return;
        }
        for &(target, target_f) in &[(0i64, 0.0_f64), (1, 1.0_f64), (-1, -1.0_f64)] {
            if budget.exhausted() {
                return;
            }
            if target_f.abs() < cur.abs() {
                let cand = JsonValue::Number(JsonNumber::from(target));
                if try_replace_at(root, path, cand, budget, reproduces).await {
                    return;
                }
            }
        }
        let truncated = cur.trunc();
        if let Some(t_num) = JsonNumber::from_f64(truncated)
            && (truncated - cur).abs() > f64::EPSILON
            && try_replace_at(root, path, JsonValue::Number(t_num), budget, reproduces).await
        {
            cur = truncated;
        }
        let mut step = cur / 2.0;
        for _ in 0..16 {
            if budget.exhausted() || step.abs() <= 1e-6 {
                break;
            }
            let cand_val = cur - step;
            if let Some(c_num) = JsonNumber::from_f64(cand_val)
                && try_replace_at(root, path, JsonValue::Number(c_num), budget, reproduces).await
            {
                cur = cand_val;
            }
            step /= 2.0;
        }
    }
}

async fn shrink_string_at<F, Fut>(
    root: &mut JsonValue,
    path: &[JsonSeg],
    cur: String,
    budget: &mut ProbeBudget,
    reproduces: &mut F,
) where
    F: FnMut(JsonValue) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    if cur.is_empty() || budget.exhausted() {
        return;
    }

    if try_replace_at(
        root,
        path,
        JsonValue::String(String::new()),
        budget,
        reproduces,
    )
    .await
    {
        return;
    }

    if cur != "a"
        && try_replace_at(
            root,
            path,
            JsonValue::String("a".to_string()),
            budget,
            reproduces,
        )
        .await
    {
        return;
    }

    let mut chars: Vec<char> = cur.chars().collect();
    while chars.len() > 1 && !budget.exhausted() {
        let half = chars.len() / 2;
        let prefix: String = chars.iter().take(half).copied().collect();
        if try_replace_at(root, path, JsonValue::String(prefix), budget, reproduces).await {
            chars.truncate(half);
            continue;
        }
        if budget.exhausted() {
            break;
        }
        let suffix: String = chars.iter().skip(half).copied().collect();
        if try_replace_at(root, path, JsonValue::String(suffix), budget, reproduces).await {
            chars = chars.split_off(half);
            continue;
        }

        // Try removing middle chunks (so delimited strings like `"{aaaaaaa}"` shrink cleanly).
        let mut shrank_middle = false;
        let max_interior = chars.len().saturating_sub(2);
        let mut del_len = half.min(max_interior);
        while del_len >= 1 && !budget.exhausted() && !shrank_middle {
            let max_start = chars.len().saturating_sub(del_len + 1);
            let mut start = 1usize;
            while start <= max_start && !budget.exhausted() {
                let end = start + del_len;
                let mut cand_chars = Vec::with_capacity(chars.len() - del_len);
                cand_chars.extend(chars.iter().take(start).copied());
                cand_chars.extend(chars.iter().skip(end).copied());
                let cand_str: String = cand_chars.iter().copied().collect();
                if try_replace_at(root, path, JsonValue::String(cand_str), budget, reproduces)
                    .await
                {
                    chars = cand_chars;
                    shrank_middle = true;
                    break;
                }
                start = start.saturating_add(del_len.max(1));
            }
            if del_len == 1 {
                break;
            }
            del_len /= 2;
        }

        if !shrank_middle {
            break;
        }
    }
}

async fn shrink_array_at<F, Fut>(
    root: &mut JsonValue,
    path: &mut Vec<JsonSeg>,
    mut items: Vec<JsonValue>,
    budget: &mut ProbeBudget,
    reproduces: &mut F,
) where
    F: FnMut(JsonValue) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    if items.is_empty() || budget.exhausted() {
        return;
    }

    if try_replace_at(root, path, JsonValue::Array(Vec::new()), budget, reproduces).await {
        return;
    }

    if items.len() > 1 {
        for item in &items {
            if budget.exhausted() {
                return;
            }
            let single = vec![item.clone()];
            if try_replace_at(
                root,
                path,
                JsonValue::Array(single.clone()),
                budget,
                reproduces,
            )
            .await
            {
                items = single;
                break;
            }
        }
    }

    let mut idx = 0usize;
    while idx < items.len() && items.len() > 1 && !budget.exhausted() {
        let mut cand = items.clone();
        cand.remove(idx);
        if try_replace_at(
            root,
            path,
            JsonValue::Array(cand.clone()),
            budget,
            reproduces,
        )
        .await
        {
            items = cand;
        } else {
            idx += 1;
        }
    }

    let len = items.len();
    for elem_idx in 0..len {
        if budget.exhausted() {
            break;
        }
        path.push(JsonSeg::Index(elem_idx));
        shrink_at_path(root, path, budget, reproduces).await;
        path.pop();
    }
}

async fn shrink_object_at<F, Fut>(
    root: &mut JsonValue,
    path: &mut Vec<JsonSeg>,
    mut map: JsonMap<String, JsonValue>,
    budget: &mut ProbeBudget,
    reproduces: &mut F,
) where
    F: FnMut(JsonValue) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    if map.is_empty() || budget.exhausted() {
        return;
    }

    if try_replace_at(
        root,
        path,
        JsonValue::Object(JsonMap::new()),
        budget,
        reproduces,
    )
    .await
    {
        return;
    }

    while !budget.exhausted() {
        let keys: Vec<String> = map.keys().cloned().collect();
        let mut dropped_any = false;
        for key in keys {
            if budget.exhausted() {
                break;
            }
            let mut cand = map.clone();
            cand.remove(&key);
            if try_replace_at(
                root,
                path,
                JsonValue::Object(cand.clone()),
                budget,
                reproduces,
            )
            .await
            {
                map = cand;
                dropped_any = true;
            }
        }
        if !dropped_any {
            break;
        }
    }

    let surviving_keys: Vec<String> = map.keys().cloned().collect();
    for key in surviving_keys {
        if budget.exhausted() {
            break;
        }
        path.push(JsonSeg::Key(key));
        shrink_at_path(root, path, budget, reproduces).await;
        path.pop();
    }
}

/// Structurally shrink a single [`SymbolicStep`]'s query parameters, headers,
/// and JSON request body while keeping `reproduces(candidate).await == true`,
/// capped at [`DEFAULT_MAX_SHRINK_PROBES`].
pub async fn shrink_step_async<F, Fut>(step: &SymbolicStep, reproduces: F) -> SymbolicStep
where
    F: FnMut(SymbolicStep) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    shrink_step_async_with_budget(step, DEFAULT_MAX_SHRINK_PROBES, reproduces).await
}

/// Structurally shrink a single [`SymbolicStep`] capped at `max_probes`
/// total invocations of `reproduces`.
pub async fn shrink_step_async_with_budget<F, Fut>(
    step: &SymbolicStep,
    max_probes: usize,
    mut reproduces: F,
) -> SymbolicStep
where
    F: FnMut(SymbolicStep) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    let mut current = step.clone();
    let mut budget = ProbeBudget::new(max_probes);

    // 1. Greedily drop optional query parameters.
    let mut idx = 0usize;
    while idx < current.query.len() && !budget.exhausted() {
        let mut cand = current.clone();
        cand.query.remove(idx);
        if !budget.try_consume() {
            break;
        }
        if reproduces(cand.clone()).await {
            current = cand;
        } else {
            idx += 1;
        }
    }

    // 2. Greedily drop optional headers.
    let mut hidx = 0usize;
    while hidx < current.headers.len() && !budget.exhausted() {
        let mut cand = current.clone();
        cand.headers.remove(hidx);
        if !budget.try_consume() {
            break;
        }
        if reproduces(cand.clone()).await {
            current = cand;
        } else {
            hidx += 1;
        }
    }

    // 3. Shrink request body (first try dropping body entirely, else structurally shrink JSON).
    if let Some(orig_body) = current.body.clone()
        && !budget.exhausted()
    {
        let mut without_body = current.clone();
        without_body.body = None;
        if budget.try_consume() && reproduces(without_body.clone()).await {
            current = without_body;
        } else if !budget.exhausted() {
            let base = current.clone();
            let shrunk_body =
                shrink_json_value_with_budget(&orig_body, budget.remaining, |cand_body| {
                    let mut next_step = base.clone();
                    next_step.body = Some(cand_body);
                    reproduces(next_step)
                })
                .await;
            current.body = Some(shrunk_body);
        }
    }

    current
}
