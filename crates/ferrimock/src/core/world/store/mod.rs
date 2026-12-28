//! The seeded world the bindings serve.
//!
//! Three layers, exactly one of them mutable:
//!
//! - **Census** — eager and tiny. Per entity: how many instances exist and what
//!   their keys are. Pagination totals come from here without building a single
//!   record.
//! - **Base** — lazy and pure. A field's value is derived from the seed, the
//!   entity, the instance ordinal and the field path, so it is the same value
//!   however and whenever it is asked for. Relations are derived the same way,
//!   into the target's census range, which is why a foreign key cannot dangle.
//! - **Delta** — the only mutable state. Creations, patches and tombstones.
//!
//! So the determinism claim is precise: the world is deterministic given the
//! seed, and the state is deterministic given the seed plus the sequence of
//! writes.

pub mod bus;
pub mod clock;
/// Where a value's spread used to live.
///
/// It never belonged to the store: `fake_data` draws values too, and reaching
/// up into the entity world to find out how is backwards.
pub use crate::fake_data::distribution;
pub mod pattern;
pub mod persist;
pub mod values;

use dashmap::DashMap;
use lean_string::LeanString;
use parking_lot::{Mutex, MutexGuard, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::algebra::{Cursor, Mutation, Page, Predicate, PredicateOp, Selection, SortKey};
use super::model::{
    Cardinality, Carrier, EntityGraph, EntityKey, EntityType, FieldDef, Relation, Scalar,
    ScalarKind, ValueSpec,
};
use crate::core::machine::Move;
use crate::fake_data::distribution::Preference;
use crate::fake_data::{self, rng};
use values::{Arrival, ValueSeed};

/// How many instances an entity at the top of the graph gets when neither it
/// nor the caller says.
///
/// Larger than a default page on purpose. At twelve, one unpaginated request
/// returned the entire population of every entity — the loudest signature the
/// engine had — and nothing statistical about the world could be measured at
/// all: a five-member enum needs about forty draws before a chi-square can
/// tell it from uniform, so the tests for every distribution fix would have
/// had nothing to run against.
pub const DEFAULT_SEED_COUNT: usize = 40;

/// How much more numerous each step down the graph is.
///
/// A file store has more files than folders and more folders than users. One
/// constant for every entity says the opposite — that a schema's shape carries
/// no information about how many of each thing there are — and it is wrong in
/// the direction a client notices, because the collection it pages through
/// most is the one furthest down.
const FANOUT: usize = 3;

/// Where the fanout stops.
///
/// A five-deep document would otherwise ask for ten thousand instances of its
/// leaf entity, and the census is eager: every key is derived at load.
pub const MAX_SEED_COUNT: usize = 600;

/// One materialised instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub entity: LeanString,
    pub key: EntityKey,
    pub fields: JsonMap<String, JsonValue>,
}

impl Record {
    #[must_use]
    pub fn get(&self, field: &str) -> Option<&JsonValue> {
        self.fields.get(field)
    }
}

/// A slice of a list result, with the total the slice came from.
#[derive(Debug, Clone)]
pub struct PageResult {
    pub records: Vec<Record>,
    pub total: usize,
    pub has_previous: bool,
    pub has_next: bool,
    pub start_cursor: Option<Cursor>,
    pub end_cursor: Option<Cursor>,
}

/// Records by entity, as [`StoreConfig::records`] takes them.
pub type Records = std::collections::BTreeMap<String, Vec<JsonMap<String, JsonValue>>>;

#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub seed: u64,
    /// Instances per entity when the entity does not specify. `None` reads it
    /// off the entity's place in the graph instead.
    pub default_count: Option<usize>,
    /// Multiplies whatever the default resolves to, so a mount can ask for a
    /// bigger world without naming every entity in it. Counts stated per
    /// entity are what the caller said and are left alone.
    pub scale: f64,
    /// Per-entity overrides, by entity name.
    pub counts: FxHashMap<LeanString, usize>,
    /// Records the world starts with, as they were written down. They are part
    /// of the count of their entity, which is their number where nothing says
    /// another, and a reset brings them back.
    pub records: Arc<Records>,
    /// Whether removing a record also removes what points at it. Without it a
    /// delete that would orphan children is refused.
    pub cascade_delete: bool,
    /// Whether records stay whose link to it may be missing. They lose the link.
    pub keep_loose: bool,
    /// Where writes are kept so they outlive the process. `None` is a world
    /// that is exactly its seed again on the next start.
    pub persist: Option<Arc<persist::Persistence>>,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            seed: 0,
            persist: None,
            default_count: None,
            scale: 1.0,
            counts: FxHashMap::default(),
            records: Arc::default(),
            cascade_delete: true,
            keep_loose: false,
        }
    }
}

impl StoreConfig {
    #[must_use]
    pub fn seeded(seed: u64) -> Self {
        Self {
            seed,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_count(mut self, entity: impl Into<LeanString>, count: usize) -> Self {
        self.counts.insert(entity.into(), count);
        self
    }
}

/// What a write did, so a binding can answer with the right status.
#[derive(Debug, Clone)]
pub enum Written {
    Created(Record),
    Updated(Record),
    Removed(EntityKey),
}

/// Outcome of an atomic conditional mutation guarded by the per-key write lock.
#[derive(Debug, Clone)]
pub enum ConditionalWrite {
    Applied(Written),
    PreconditionFailed,
}

const KEY_LOCK_STRIPES: usize = 64;

struct KeyLockTable {
    stripes: [Mutex<()>; KEY_LOCK_STRIPES],
    fallback: Mutex<()>,
}

impl Default for KeyLockTable {
    fn default() -> Self {
        Self {
            stripes: std::array::from_fn(|_| Mutex::new(())),
            fallback: Mutex::new(()),
        }
    }
}

impl KeyLockTable {
    fn lock(&self, entity: &str, key: &EntityKey) -> MutexGuard<'_, ()> {
        use std::hash::{Hash, Hasher};
        let mut hasher = rustc_hash::FxHasher::default();
        entity.hash(&mut hasher);
        key.hash(&mut hasher);
        let idx = usize::try_from(hasher.finish() % (KEY_LOCK_STRIPES as u64)).unwrap_or(0);
        self.stripes.get(idx).unwrap_or(&self.fallback).lock()
    }
}

/// Live mutation event emitted by [`EntityStore`] to subscribers via
/// [`EntityStore::subscribe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityChange {
    Created {
        entity: LeanString,
        key: EntityKey,
        record: Record,
    },
    Updated {
        entity: LeanString,
        key: EntityKey,
        record: Record,
    },
    Deleted {
        entity: LeanString,
        key: EntityKey,
    },
}

/// Capacity of the per-store [`EntityChange`] broadcast channel.
const CHANGE_CHANNEL_CAPACITY: usize = 256;

/// Every write applied to a store, lifted out so a rebuilt store can take them
/// back on. The base layer is pure, so this is the entire mutable state.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DeltaSnapshot {
    entries: Vec<(LeanString, EntityKey, Delta)>,
    created: FxHashMap<LeanString, Vec<EntityKey>>,
    next_created: u64,
}

impl DeltaSnapshot {
    /// The keys created records hold, which a rebuilt census must not hand out
    /// again. Without this a grown count re-derives a key a live record already
    /// owns, and the entity ends up with two records under one key.
    #[must_use]
    pub fn reserved_keys(&self) -> &FxHashMap<LeanString, Vec<EntityKey>> {
        &self.created
    }

    /// How many writes it carries. Zero means the world is exactly its seed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A write that could not be carried onto a rebuilt store.
///
/// Only ever a patch: a creation carries its own fields and a tombstone on a
/// key that no longer exists has already got what it wanted.
#[derive(Debug, Clone)]
pub struct DeltaConflict {
    pub entity: LeanString,
    pub key: EntityKey,
    pub reason: &'static str,
}

impl std::fmt::Display for DeltaConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "`{}` `{}`: {}", self.entity, self.key, self.reason)
    }
}

/// Keys created at runtime.
///
/// Creation order is what gives a created record its ordinal, so the order is
/// kept — but every question asked of it (does this key exist, what ordinal is
/// it) is asked per read and per write, so the position is indexed rather than
/// scanned for. Walking the list instead made creating the *n*th record cost
/// `O(n)`.
#[derive(Debug, Clone, Default)]
struct CreatedKeys {
    order: FxHashMap<LeanString, Vec<EntityKey>>,
    position: FxHashMap<LeanString, FxHashMap<EntityKey, u64>>,
}

impl CreatedKeys {
    fn keys_of(&self, entity: &str) -> Option<&Vec<EntityKey>> {
        self.order.get(entity)
    }

    fn count(&self, entity: &str) -> usize {
        self.order.get(entity).map_or(0, Vec::len)
    }

    fn position_of(&self, entity: &str, key: &EntityKey) -> Option<u64> {
        self.position.get(entity)?.get(key).copied()
    }

    fn contains(&self, entity: &str, key: &EntityKey) -> bool {
        self.position
            .get(entity)
            .is_some_and(|map| map.contains_key(key))
    }

    /// Append a key, returning the ordinal it takes.
    fn push(&mut self, entity: &LeanString, key: EntityKey) -> u64 {
        let slot = self.order.entry(entity.clone()).or_default();
        let position = slot.len() as u64;
        slot.push(key.clone());
        self.position
            .entry(entity.clone())
            .or_default()
            .insert(key, position);
        position
    }

    fn clear(&mut self) {
        self.order.clear();
        self.position.clear();
    }
}

/// The keys of one entity, without any of their fields.
#[derive(Debug, Clone, Default)]
struct Census {
    /// Derived keys, in position order.
    derived: Vec<EntityKey>,
    slots: FxHashMap<EntityKey, Slot>,
}

/// Where one derived instance sits.
///
/// The two are usually the same number and are not the same thing: `ordinal` is
/// what its values derive from, `index` is where it sits among its siblings.
/// They diverge when the census had to step over a key a created record owns,
/// and everything that pairs two instances works in `index` — the partition
/// that decides who owns whom is over positions, not over draws.
#[derive(Debug, Clone, Copy)]
struct Slot {
    ordinal: u64,
    index: u32,
}

/// Which parent owns which children, as boundaries over the child positions.
///
/// Hashing each child to a parent independently spreads them evenly, and real
/// data is never even: one folder holds four hundred files and forty hold none.
/// Drawing a weight per parent and cutting the child range in proportion gives
/// that shape — and because the answer is a *range*, reading one parent's
/// children stops being a scan of every child, and counting them stops being a
/// scan at all.
#[derive(Debug)]
struct Partition {
    /// `parents + 1` rising offsets into the child positions.
    boundaries: Vec<u32>,
}

/// How lopsided a relation is. Weights are `u^EXPONENT` over a uniform draw, so
/// most parents get few children and a few get many.
const SKEW_EXPONENT: f64 = 2.5;

/// Where a running share of the weight falls in the child range.
///
/// The clamps are the whole reason this is a function: the value is a
/// proportion of a count, so it is neither negative nor past the end, and
/// saying that once is better than convincing the lint of it at every call.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn scaled_edge(carried: f64, total: f64, children: u32) -> u32 {
    if total <= 0.0 {
        return 0;
    }
    let scaled = (carried / total * f64::from(children)).round();
    if scaled <= 0.0 {
        return 0;
    }
    if scaled >= f64::from(children) {
        return children;
    }
    scaled as u32
}

impl Partition {
    fn of(seed: u64, child: &str, parent: &str, role: &str, children: u32, parents: u32) -> Self {
        if parents == 0 {
            return Self {
                boundaries: vec![0],
            };
        }

        let stream = format!("{child}->{parent}#{role}");
        let mut weights = Vec::with_capacity(parents as usize);
        let mut total = 0.0_f64;
        for parent_index in 0..parents {
            let drawn = rng::derive_seed(seed, &stream, u64::from(parent_index));
            // Uniform in [0, 1), then bent toward zero so the weights are
            // lopsided rather than flat.
            #[allow(clippy::cast_precision_loss)]
            let uniform = (drawn >> 11) as f64 / (1_u64 << 53) as f64;
            // Never exactly zero: a parent with no weight at all would be
            // unreachable, and "some parents have none" should come out of the
            // rounding rather than being baked in.
            let weight = uniform.powf(SKEW_EXPONENT) + f64::EPSILON;
            total += weight;
            weights.push(weight);
        }

        let mut boundaries = Vec::with_capacity(parents as usize + 1);
        boundaries.push(0);
        let mut carried = 0.0_f64;
        for weight in &weights {
            carried += weight;
            // Monotone and never past the end, whatever the arithmetic did.
            let previous = boundaries.last().copied().unwrap_or(0);
            boundaries.push(scaled_edge(carried, total, children).clamp(previous, children));
        }
        // The last edge is the end of the range by definition, not by rounding.
        if let Some(last) = boundaries.last_mut() {
            *last = children;
        }

        Self { boundaries }
    }

    /// Which parent a child position belongs to.
    fn owner_of(&self, child_index: u32) -> Option<u32> {
        let at = self.boundaries.partition_point(|edge| *edge <= child_index);
        // `partition_point` counts edges at or before the child, and the first
        // edge is the start of the first parent's range.
        let parent = u32::try_from(at.checked_sub(1)?).ok()?;
        (usize::try_from(parent).ok()? + 1 < self.boundaries.len()).then_some(parent)
    }

    /// The child positions one parent owns.
    fn range_of(&self, parent_index: u32) -> std::ops::Range<u32> {
        let at = parent_index as usize;
        let start = self.boundaries.get(at).copied().unwrap_or(0);
        let end = self.boundaries.get(at + 1).copied().unwrap_or(start);
        start..end
    }
}

/// How many instances sit at the top of a hierarchy.
///
/// Root-ish of the total: one root is a chain, a root per record is a flat
/// list, and a real tree is neither. Halving the square root leaves room for
/// three or four levels below at any size worth generating.
fn root_count(total: u32) -> u32 {
    (total.isqrt() / 2).clamp(1, total.max(1))
}

/// A relation from an entity to itself, laid out in levels.
///
/// Partitioning a census against itself has a fixed point for every seed and
/// every count. `owner_of` is monotone non-decreasing over a rising boundary
/// vector, so `owner_of(i) - i` starts at or above zero, ends at or below it
/// and moves by at most one per step: a discrete intermediate value theorem
/// guarantees it crosses. A third of a twelve-record hierarchy is its own
/// parent, and no client can walk a breadcrumb chain through that.
///
/// Levels remove it structurally rather than by rejection. Positions are cut
/// into contiguous levels, each level is partitioned across the level above
/// it, and level zero has nothing above it — which is where the world's roots
/// come from. A parent is always at a lower level than its child, so a cycle
/// of any length is impossible. The range property survives: one parent still
/// owns one contiguous run, so reading its children is a range read and
/// counting them is still arithmetic.
#[derive(Debug)]
struct Hierarchy {
    /// Rising offsets: `levels[i]` is where level `i` starts.
    levels: Vec<u32>,
    /// `cuts[i]` divides level `i + 1` across the parents of level `i`.
    cuts: Vec<Partition>,
}

impl Hierarchy {
    fn of(seed: u64, entity: &str, role: &str, total: u32) -> Self {
        let mut levels = vec![0_u32];
        if total == 0 {
            levels.push(0);
            return Self {
                levels,
                cuts: Vec::new(),
            };
        }

        let stream = format!("{entity}^{entity}#{role}#levels");
        let mut placed = root_count(total).min(total);
        let mut width = placed;
        levels.push(placed);
        while placed < total {
            let drawn = rng::derive_seed(seed, &stream, u64::try_from(levels.len()).unwrap_or(0));
            let factor = u32::try_from(drawn % 3).unwrap_or(0).saturating_add(2);
            let next = width
                .saturating_mul(factor)
                .clamp(1, total.saturating_sub(placed));
            placed = placed.saturating_add(next);
            width = next;
            levels.push(placed);
        }

        let mut cuts = Vec::with_capacity(levels.len().saturating_sub(2));
        for depth in 0..levels.len().saturating_sub(2) {
            let parents = span(&levels, depth);
            let children = span(&levels, depth + 1);
            cuts.push(Partition::of(
                seed,
                entity,
                entity,
                &format!("{role}#level{depth}"),
                children,
                parents,
            ));
        }
        Self { levels, cuts }
    }

    /// Which level a position sits in.
    fn depth_of(&self, index: u32) -> Option<usize> {
        let at = self.levels.partition_point(|edge| *edge <= index);
        let depth = at.checked_sub(1)?;
        (depth + 1 < self.levels.len()).then_some(depth)
    }

    fn owner_of(&self, child_index: u32) -> Option<u32> {
        let depth = self.depth_of(child_index)?;
        // Level zero is a root, which is the whole point of having levels.
        let above = depth.checked_sub(1)?;
        let start = *self.levels.get(depth)?;
        let parent_start = *self.levels.get(above)?;
        let local = self
            .cuts
            .get(above)?
            .owner_of(child_index.checked_sub(start)?)?;
        parent_start.checked_add(local)
    }

    fn range_of(&self, parent_index: u32) -> std::ops::Range<u32> {
        let Some(depth) = self.depth_of(parent_index) else {
            return 0..0;
        };
        let (Some(cut), Some(parent_start), Some(child_start)) = (
            self.cuts.get(depth),
            self.levels.get(depth).copied(),
            self.levels.get(depth + 1).copied(),
        ) else {
            return 0..0;
        };
        let range = cut.range_of(parent_index.saturating_sub(parent_start));
        child_start.saturating_add(range.start)..child_start.saturating_add(range.end)
    }
}

/// The width of one level.
fn span(levels: &[u32], depth: usize) -> u32 {
    let start = levels.get(depth).copied().unwrap_or(0);
    let end = levels.get(depth + 1).copied().unwrap_or(start);
    end.saturating_sub(start)
}

/// A shuffle of the child census, with its inverse.
///
/// The partition is what makes counting arithmetic, and it is also why every
/// parent's children came out as exactly one run of the default list order:
/// the number of runs of the parent key down an unsorted page equalled the
/// number of distinct parents on it, exactly, with no variance at any size —
/// a deterministic identity rather than a statistic, and visible in a single
/// response. Levels made it worse, since every root would have come first.
///
/// So the two spaces are separated. Ownership stays contiguous in *partition
/// position*, which keeps the range read and the arithmetic count; where an
/// instance sits in the *census* is a shuffle of that. A Fisher-Yates table
/// and its inverse are two `Vec<u32>` beside a census that already holds a
/// `Vec<EntityKey>` and a slot map, so they are cheaper than what is already
/// allocated and cost one array index rather than the four hashes a cipher
/// would.
#[derive(Debug)]
struct Scatter {
    /// Partition position -> census index.
    outward: Vec<u32>,
    /// Census index -> partition position.
    homeward: Vec<u32>,
}

impl Scatter {
    fn of(seed: u64, child: &str, parent: &str, role: &str, children: u32) -> Self {
        let count = children as usize;
        let mut outward: Vec<u32> = (0..children).collect();
        let stream = format!("{child}~{parent}#{role}#scatter");
        // Fisher-Yates, drawn from the same derivation everything else uses so
        // the table is a function of the seed and the census size alone.
        for at in (1..count).rev() {
            let drawn = rng::derive_seed(seed, &stream, at as u64);
            let swap = usize::try_from(drawn % (at as u64 + 1)).unwrap_or(0);
            outward.swap(at, swap);
        }
        let mut homeward = vec![0_u32; count];
        for (position, index) in outward.iter().enumerate() {
            if let Some(slot) = usize::try_from(*index)
                .ok()
                .and_then(|at| homeward.get_mut(at))
            {
                *slot = u32::try_from(position).unwrap_or(0);
            }
        }
        Self { outward, homeward }
    }

    fn index_at(&self, position: u32) -> Option<u32> {
        usize::try_from(position)
            .ok()
            .and_then(|at| self.outward.get(at))
            .copied()
    }

    fn position_of(&self, index: u32) -> Option<u32> {
        usize::try_from(index)
            .ok()
            .and_then(|at| self.homeward.get(at))
            .copied()
    }
}

/// Who owns whom for one relation.
///
/// Two entities are cut flat: each parent takes one contiguous run of the
/// child *positions*. An entity against itself cannot be, so it is levelled.
/// Either way the positions are scattered across the census before anyone
/// outside sees them, which is why nothing here hands out a range: the two
/// spaces meeting in a caller is exactly the bug — `*_count` drifting from
/// the list endpoint by one per write — that keeping them apart prevents.
#[derive(Debug)]
struct Ownership {
    cut: Cut,
    scatter: Scatter,
}

#[derive(Debug)]
enum Cut {
    Flat(Partition),
    Levelled(Hierarchy),
}

impl Ownership {
    /// Which parent the instance at one census index belongs to.
    fn owner_of(&self, child_index: u32) -> Option<u32> {
        let position = self.scatter.position_of(child_index)?;
        let owner = match &self.cut {
            Cut::Flat(partition) => partition.owner_of(position),
            Cut::Levelled(hierarchy) => hierarchy.owner_of(position),
        }?;
        self.parent_index(owner)
    }

    /// Where a parent sits in the cut.
    ///
    /// The two sides of a flat cut are different censuses and only the child
    /// one is scattered. A hierarchy's two sides are the same census, so a
    /// parent is scattered exactly as its children are — and reading one side
    /// in the other's space is what turns a levelled tree back into a chain
    /// with a fixed point in it.
    fn parent_position(&self, parent_index: u32) -> Option<u32> {
        match &self.cut {
            Cut::Flat(_) => Some(parent_index),
            Cut::Levelled(_) => self.scatter.position_of(parent_index),
        }
    }

    fn parent_index(&self, position: u32) -> Option<u32> {
        match &self.cut {
            Cut::Flat(_) => Some(position),
            Cut::Levelled(_) => self.scatter.index_at(position),
        }
    }

    /// Where one parent's children sit in the census, in census order.
    fn children_of(&self, parent_index: u32) -> Vec<u32> {
        let mut found: Vec<u32> = self
            .positions_of(parent_index)
            .filter_map(|position| self.scatter.index_at(position))
            .collect();
        // Census order, so a collection reads the way the entity's own list
        // does rather than the way the partition happened to cut it.
        found.sort_unstable();
        found
    }

    /// How many children one parent has, without naming any of them.
    fn child_span(&self, parent_index: u32) -> u32 {
        let range = self.positions_of(parent_index);
        range.end.saturating_sub(range.start)
    }

    /// Whether one census index is among a parent's children.
    fn holds(&self, parent_index: u32, child_index: u32) -> bool {
        self.scatter
            .position_of(child_index)
            .is_some_and(|position| self.positions_of(parent_index).contains(&position))
    }

    fn positions_of(&self, parent_index: u32) -> std::ops::Range<u32> {
        let Some(position) = self.parent_position(parent_index) else {
            return 0..0;
        };
        match &self.cut {
            Cut::Flat(partition) => partition.range_of(position),
            Cut::Levelled(hierarchy) => hierarchy.range_of(position),
        }
    }
}

/// Which instances of two collections hold each other, as positions.
///
/// A relation whose both ends are collections has no owner to derive from, so
/// membership is drawn per member and inverted once. Anchoring on the
/// lexicographically smaller entity name is what makes the two directions read
/// one table rather than two functions that have to be kept agreeing — and the
/// inversion is what keeps the anchor's side off a scan of every member.
#[derive(Debug)]
struct Membership {
    /// Anchor position -> the member positions holding it.
    by_anchor: Vec<Vec<u32>>,
    /// Member position -> the anchor positions it holds.
    by_member: Vec<Vec<u32>>,
    /// Which anchors are popular. Kept, because a member created at runtime is
    /// not in the table and has to draw from the same preference the table was
    /// built from.
    preference: Preference,
}

impl Membership {
    fn of(seed: u64, anchor: &str, anchors: usize, member: &str, ordinals: &[u64]) -> Self {
        // Built once for the whole table rather than per member: an enum has a
        // handful of members and a census has hundreds, so walking a
        // cumulative sum per draw would be quadratic here.
        let preference = Preference::of(
            anchors,
            rng::derive_seed(seed, &format!("{anchor}<->{member}#preference"), 0),
        );
        let mut by_anchor = vec![Vec::new(); anchors];
        let mut by_member = Vec::with_capacity(ordinals.len());
        for (slot, ordinal) in ordinals.iter().enumerate() {
            let Ok(position) = u32::try_from(slot) else {
                break;
            };
            let mut held: Vec<u32> = membership_of(seed, anchor, &preference, member, *ordinal)
                .into_iter()
                .filter_map(|index| u32::try_from(index).ok())
                .collect();
            // The draw can land twice on the same anchor, and a member belongs
            // to a collection once however many times it was drawn into it.
            held.sort_unstable();
            held.dedup();
            for index in &held {
                if let Some(bucket) = usize::try_from(*index)
                    .ok()
                    .and_then(|at| by_anchor.get_mut(at))
                {
                    bucket.push(position);
                }
            }
            by_member.push(held);
        }
        Self {
            by_anchor,
            by_member,
            preference,
        }
    }
}

/// Which of two collections anchors their shared membership.
fn membership_sides<'a>(left: &'a str, right: &'a str) -> (&'a str, &'a str) {
    if left <= right {
        (left, right)
    } else {
        (right, left)
    }
}

/// What a new record has besides what was stated of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Completion {
    /// Every field, as a server fills in what a client left out.
    Whole,
    /// The fields it cannot do without. What is missing from a record that
    /// somebody wrote down is missing from the record.
    Required,
}

/// A change laid over the base world.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
enum Delta {
    Created(JsonMap<String, JsonValue>),
    /// Fields merged over what the record derives.
    Patched(JsonMap<String, JsonValue>),
    /// The whole record, standing in place of what it derives.
    ///
    /// Distinct from a patch because a replacement is not a layer: a `PUT`
    /// that omits a field means the field is gone, and merging it back over
    /// the derived values would hand the caller a value it had just removed.
    Replaced(JsonMap<String, JsonValue>),
    Tombstone,
}

/// One candidate reverse edge stored in [`DeltaReverseIndex`]:
/// `(child_entity, field_name, child_key)`.
type ReverseChildRef = (LeanString, LeanString, EntityKey);

/// One forward target edge stored in [`DeltaReverseIndex`]:
/// `(target_entity, target_key, field_name)`.
type ReverseTargetRef = (LeanString, EntityKey, LeanString);

/// A record that belongs to another one.
type Dependent = (LeanString, EntityKey);

/// A record that refers to another one, and the field it does so in.
type LooseLink = ReverseChildRef;

/// Per-child reverse target lists keyed by [`EntityKey`].
type ChildTargetsMap = FxHashMap<EntityKey, Vec<ReverseTargetRef>>;

/// Delta-maintained reverse index for to-one links originating from written
/// records (created, patched, or replaced).
///
/// Combined with [`Ownership::children_of`] for unwritten derived records, this
/// makes `dependents_of` O(children) instead of O(total census) on cascade
/// deletes.
#[derive(Debug, Default)]
struct DeltaReverseIndex {
    /// `target_entity -> target_key -> {(child_entity, field_name, child_key)}`
    by_target: FxHashMap<LeanString, FxHashMap<EntityKey, FxHashSet<ReverseChildRef>>>,
    /// `child_entity -> child_key -> [(target_entity, target_key, field_name)]`
    by_child: FxHashMap<LeanString, ChildTargetsMap>,
}

impl DeltaReverseIndex {
    fn remove_child(&mut self, child_entity: &str, child_key: &EntityKey) {
        let Some(old_targets) = self
            .by_child
            .get_mut(child_entity)
            .and_then(|map| map.remove(child_key))
        else {
            return;
        };
        let child_name = LeanString::from(child_entity);
        for (target_entity, target_key, field_name) in old_targets {
            if let Some(target_map) = self.by_target.get_mut(target_entity.as_str()) {
                let empty_bucket = if let Some(bucket) = target_map.get_mut(&target_key) {
                    bucket.remove(&(child_name.clone(), field_name, child_key.clone()));
                    bucket.is_empty()
                } else {
                    false
                };
                if empty_bucket {
                    target_map.remove(&target_key);
                }
            }
        }
    }

    fn set_child_targets(
        &mut self,
        child_entity: &LeanString,
        child_key: &EntityKey,
        targets: Vec<(LeanString, EntityKey, LeanString)>,
    ) {
        self.remove_child(child_entity.as_str(), child_key);
        if targets.is_empty() {
            return;
        }
        for (target_entity, target_key, field_name) in &targets {
            self.by_target
                .entry(target_entity.clone())
                .or_default()
                .entry(target_key.clone())
                .or_default()
                .insert((child_entity.clone(), field_name.clone(), child_key.clone()));
        }
        self.by_child
            .entry(child_entity.clone())
            .or_default()
            .insert(child_key.clone(), targets);
    }

    fn candidates_for(&self, target_entity: &str, target_key: &EntityKey) -> Vec<ReverseChildRef> {
        self.by_target
            .get(target_entity)
            .and_then(|map| map.get(target_key))
            .map_or_default(|set| set.iter().cloned().collect())
    }

    fn clear(&mut self) {
        self.by_target.clear();
        self.by_child.clear();
    }
}

pub struct EntityStore {
    graph: Arc<EntityGraph>,
    config: StoreConfig,
    census: FxHashMap<LeanString, Census>,
    /// Per-entity mutable delta maps initialized from `graph` so lookups borrow
    /// `(&str, &EntityKey)` with zero tuple or string allocation.
    delta: FxHashMap<LeanString, DashMap<EntityKey, Delta>>,
    /// Precomputed schema adjacency: `target_entity -> [(child_entity, field_name)]`
    /// for all to-one relations whose concrete targets include `target_entity`.
    incoming_to_one: FxHashMap<LeanString, Vec<(LeanString, LeanString)>>,
    /// Reverse index for to-one links originating from written records in `delta`.
    reverse_links: RwLock<DeltaReverseIndex>,
    /// Broadcast channel for live entity mutations (`Created`, `Updated`, `Deleted`).
    changes: tokio::sync::broadcast::Sender<EntityChange>,
    /// Keys created at runtime, in creation order, per entity. Their namespace
    /// is disjoint from the derived one so a creation can never collide with a
    /// key the base layer would hand out.
    created: RwLock<CreatedKeys>,
    next_created: AtomicU64,
    /// What [`StoreConfig::records`] came to. Held as creations that nobody
    /// counts as writes: they are what a reset goes back to, and what a
    /// snapshot leaves out.
    given: DeltaSnapshot,
    /// How many records of each entity are tombstoned. Counted as they are
    /// written rather than scanned for: `count` is on the request path of every
    /// paginated list, and walking the whole delta to answer it made the cost
    /// of a read grow with the number of writes that had ever happened.
    tombstones: RwLock<FxHashMap<LeanString, usize>>,
    /// One ownership per relation, built on first use. It depends only on the
    /// seed and the two census sizes, all of which are fixed for the life of a
    /// store, so it is computed once and never invalidated.
    ownership: RwLock<FxHashMap<(LeanString, LeanString, LeanString), Arc<Ownership>>>,
    /// One membership table per many-to-many, on the same terms as
    /// `partitions`: built on first use, never invalidated.
    memberships: RwLock<FxHashMap<(LeanString, LeanString), Arc<Membership>>>,
    /// Serializes `insert` ordinal allocation + atomic delta/created publication.
    insert_lock: Mutex<()>,
    /// Striped per-`(entity, key)` write lock serializing read-check-modify-write
    /// mutations (PATCH, PUT, DELETE, and conditional `If-Match` preconditions).
    key_locks: KeyLockTable,
}

impl std::fmt::Debug for EntityStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EntityStore")
            .field("entities", &self.graph.len())
            .field("seed", &self.config.seed)
            .finish_non_exhaustive()
    }
}

impl EntityStore {
    /// Build the census for every entity. Records stay unbuilt until read.
    #[must_use]
    pub fn new(graph: Arc<EntityGraph>, config: StoreConfig) -> Self {
        Self::new_reserving(graph, config, &FxHashMap::default())
    }

    /// [`Self::new`], leaving the given keys for records that already hold
    /// them — the ones a previous store's creations own.
    #[must_use]
    pub fn new_reserving(
        graph: Arc<EntityGraph>,
        config: StoreConfig,
        reserved: &FxHashMap<LeanString, Vec<EntityKey>>,
    ) -> Self {
        let mut census = FxHashMap::default();
        let order = graph.seed_order();
        let depths = fanout_depths(&graph, &order.order);
        for name in &order.order {
            let Some(entity) = graph.get(name) else {
                continue;
            };
            let given = given_keys(entity, &config.records);
            let count = config
                .counts
                .get(name)
                .copied()
                .or_else(|| (!given.is_empty()).then_some(given.len()))
                .or(entity.seed_count)
                .unwrap_or_else(|| {
                    let base = config
                        .default_count
                        .unwrap_or_else(|| fanned_out(depths.get(name).copied().unwrap_or(0)));
                    scaled(base, config.scale)
                })
                .saturating_sub(given.len());
            let mut taken = reserved.get(name).cloned().unwrap_or_default();
            taken.extend(given);
            census.insert(
                name.clone(),
                build_census(
                    config.seed,
                    entity,
                    count,
                    (!taken.is_empty()).then_some(&taken),
                ),
            );
        }

        let mut delta = FxHashMap::default();
        let mut incoming_to_one: FxHashMap<LeanString, Vec<(LeanString, LeanString)>> =
            FxHashMap::default();
        for entity in graph.entities() {
            delta.insert(entity.name.clone(), DashMap::new());
            for (field, relation) in entity.relations() {
                if relation.cardinality != Cardinality::One {
                    continue;
                }
                for target in relation.concrete_targets() {
                    incoming_to_one
                        .entry(target.clone())
                        .or_default()
                        .push((entity.name.clone(), field.name.clone()));
                }
            }
        }
        let (changes, _) = tokio::sync::broadcast::channel(CHANGE_CHANNEL_CAPACITY);

        let mut store = Self {
            graph,
            config,
            census,
            delta,
            incoming_to_one,
            reverse_links: RwLock::new(DeltaReverseIndex::default()),
            changes,
            created: RwLock::new(CreatedKeys::default()),
            next_created: AtomicU64::new(0),
            given: DeltaSnapshot::default(),
            tombstones: RwLock::new(FxHashMap::default()),
            ownership: RwLock::new(FxHashMap::default()),
            memberships: RwLock::new(FxHashMap::default()),
            insert_lock: Mutex::new(()),
            key_locks: KeyLockTable::default(),
        };
        store.give();
        store
    }

    /// Put the records in that the world starts with.
    fn give(&mut self) {
        let records = Arc::clone(&self.config.records);
        for (name, given) in records.iter() {
            let Some(entity) = self.graph.get(name).cloned() else {
                continue;
            };
            for record in given {
                if let Err(error) = self.insert_as(
                    &entity,
                    JsonValue::Object(record.clone()),
                    Completion::Required,
                ) {
                    tracing::warn!(entity = %name, %error, "a record of `world.records` was left out");
                }
            }
        }
        self.given = self.export_delta();
    }

    /// The field of `child` that holds the key of the `parent` it belongs to.
    #[must_use]
    pub fn owner_field(&self, child: &str, parent: &str) -> Option<LeanString> {
        let (field, relation) = reciprocal_link(self.graph.get(child)?, parent)?;
        Some(relation.carrier.key_field(&field.name).clone())
    }

    /// Whether somebody said how many instances of an entity there are.
    #[must_use]
    pub fn is_sized(&self, entity: &str) -> bool {
        self.config.counts.contains_key(entity) || self.given_count(entity) > 0
    }

    /// How many of an entity's creations are records it was given.
    fn given_count(&self, entity: &str) -> usize {
        self.given.created.get(entity).map_or(0, Vec::len)
    }

    /// Subscribe to live entity mutations (`Created`, `Updated`, `Deleted`).
    #[must_use]
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<EntityChange> {
        self.changes.subscribe()
    }

    #[must_use]
    pub fn graph(&self) -> &EntityGraph {
        &self.graph
    }

    /// The same world, with every entity nobody sized by name grown to
    /// `count` instances.
    ///
    /// For a reader that needs more evidence than the served census carries
    /// without changing what is served — a lint measuring a distribution can
    /// draw six hundred records of an entity the mount only ever hands out
    /// forty of. A count stated per entity stays where the caller put it, and
    /// no persistence is inherited: this store is read and thrown away.
    #[must_use]
    pub fn resized(&self, count: usize) -> Self {
        let mut config = self.config.clone();
        config.default_count = Some(count);
        config.scale = 1.0;
        config.persist = None;
        Self::new(Arc::clone(&self.graph), config)
    }

    #[must_use]
    pub fn seed(&self) -> u64 {
        self.config.seed
    }

    /// How many instances of an entity are visible: derived, minus tombstones,
    /// plus creations. Arithmetic — nothing is materialised.
    #[must_use]
    pub fn count(&self, entity: &str) -> usize {
        let derived = self.census.get(entity).map_or(0, |c| c.derived.len());
        let created = self.created.read().count(entity);
        let tombstoned = self.tombstones.read().get(entity).copied().unwrap_or(0);
        (derived + created).saturating_sub(tombstoned)
    }

    /// How many writes this store has taken.
    ///
    /// The sequence a replica's lag is measured in. Wall-clock lag would make
    /// `keys()`, `count()` and every page total functions of the clock — two
    /// identical requests answering differently — and a delta snapshot has
    /// nowhere to keep a timer, so a rebuild would restart every one of them
    /// and could resurrect records that had already become visible.
    #[must_use]
    pub fn writes(&self) -> u64 {
        let delta_len: usize = self.delta.values().map(DashMap::len).sum();
        let given = self.given.next_created + self.given.entries.len() as u64;
        (self.next_created.load(Ordering::Relaxed) + delta_len as u64).saturating_sub(given)
    }

    /// When a created record joined the world, in writes.
    #[must_use]
    pub fn created_at(&self, entity: &str, key: &EntityKey) -> Option<u64> {
        let position = self.created.read().position_of(entity, key)?;
        position.checked_sub(self.given_count(entity) as u64)
    }

    /// How many live created records of `entity` are currently hidden behind a
    /// replica lag of `lag` writes at write-clock `now`.
    #[must_use]
    pub fn lag_hidden_count(&self, entity: &str, now: u64, lag: u64) -> usize {
        if lag == 0 {
            return 0;
        }
        let created = self.created.read();
        let Some(keys) = created.keys_of(entity) else {
            return 0;
        };
        keys.iter()
            .skip(self.given_count(entity))
            .enumerate()
            .filter(|(pos, key)| {
                !self.is_tombstoned(entity, key) && now.saturating_sub(*pos as u64) <= lag
            })
            .count()
    }

    /// Every visible key of an entity in a stable order: the records it was
    /// given, those that are derived, and then what was created.
    #[must_use]
    pub fn keys(&self, entity: &str) -> Vec<EntityKey> {
        let created = self.created.read();
        let made = created.keys_of(entity).map_or(&[][..], Vec::as_slice);
        let (given, made) = made
            .split_at_checked(self.given_count(entity))
            .unwrap_or((made, &[]));
        let derived = self.census.get(entity).map_or(&[][..], |c| &c.derived);
        let mut keys: Vec<EntityKey> = Vec::with_capacity(given.len() + derived.len() + made.len());
        keys.extend_from_slice(given);
        keys.extend_from_slice(derived);
        keys.extend_from_slice(made);
        drop(created);
        keys.retain(|key| !self.is_tombstoned(entity, key));
        keys
    }

    /// Read one instance. `None` means it never existed or was removed.
    #[must_use]
    pub fn get(&self, entity: &str, key: &EntityKey) -> Option<Record> {
        let entity_type = self.graph.get(entity)?;

        // Single per-entity delta lookup borrows `&EntityKey` with zero tuple
        // or string allocation and handles tombstones, creations, replacements,
        // and patches in one shot.
        let fields = match self
            .delta
            .get(entity)
            .and_then(|map| map.get(key))
            .as_deref()
        {
            Some(Delta::Tombstone) => return None,
            Some(Delta::Created(values) | Delta::Replaced(values)) => values.clone(),
            Some(Delta::Patched(patch)) => {
                let mut base = self.base_fields(entity_type, key)?;
                for (k, v) in patch {
                    base.insert(k.clone(), v.clone());
                }
                base
            }
            None => self.base_fields(entity_type, key)?,
        };

        Some(Record {
            entity: entity_type.name.clone(),
            key: key.clone(),
            fields,
        })
    }

    /// Read one instance of whichever of `entities` holds it.
    ///
    /// An interface or union has no storage of its own; the instance lives in
    /// exactly one of the concrete types behind it.
    #[must_use]
    pub fn get_any(&self, entities: &[LeanString], key: &EntityKey) -> Option<Record> {
        entities
            .iter()
            .find_map(|entity| self.get(entity.as_str(), key))
    }

    /// Read a slice across several entities, as one list.
    pub fn list_any(
        &self,
        entities: &[LeanString],
        selection: &Selection,
    ) -> crate::Result<PageResult> {
        if let [only] = entities {
            return self.list(only.as_str(), selection);
        }

        let mut records = Vec::new();
        for entity in entities {
            if !self.graph.contains(entity.as_str()) {
                continue;
            }
            records.extend(
                self.keys(entity.as_str())
                    .into_iter()
                    .filter_map(|key| self.get(entity.as_str(), &key))
                    .filter(|record| selection.filters.iter().all(|p| matches(record, p))),
            );
        }
        // Ordered by key so a page boundary does not depend on which concrete
        // type happened to be walked first.
        sort_records(&mut records, &selection.sort);
        Ok(paginate(&records, &selection.page))
    }

    /// Read a slice of an entity's instances.
    pub fn list(&self, entity: &str, selection: &Selection) -> crate::Result<PageResult> {
        if !self.graph.contains(entity) {
            return Err(crate::mp_err!("Unknown entity `{entity}`"));
        }

        // A page with nothing to filter or sort by is answerable from the
        // census alone: keys are already in their final order, so only the
        // requested window has to be derived. Without this a `limit: 25` on a
        // large entity builds every record and throws all but 25 away —
        // measurably the difference between microseconds and tens of
        // milliseconds on the request path.
        if selection.filters.is_empty() && selection.sort.is_empty() {
            return Ok(self.page_from_keys(entity, &selection.page));
        }

        let mut records: Vec<Record> = self
            .keys(entity)
            .into_iter()
            .filter_map(|key| self.get(entity, &key))
            .filter(|record| selection.filters.iter().all(|p| matches(record, p)))
            .collect();

        sort_records(&mut records, &selection.sort);
        Ok(paginate(&records, &selection.page))
    }

    /// Slice a page out of an entity's keys, deriving only that window.
    ///
    /// Sound only when nothing filters or sorts: cursors are the record's key
    /// and `keys` is already the order `paginate` would have produced, so the
    /// answer is identical to materialising everything first.
    fn page_from_keys(&self, entity: &str, page: &Page) -> PageResult {
        // O(page_size) fast path when the entity has neither runtime creations
        // nor tombstones: slice directly out of the immutable census without
        // cloning the entire `Vec<EntityKey>`.
        let has_tombstones = self.tombstones.read().get(entity).copied().unwrap_or(0) > 0;
        let has_created = self.created.read().count(entity) > 0;
        if !has_tombstones
            && !has_created
            && let Some(census) = self.census.get(entity)
        {
            let derived = &census.derived;
            let total = derived.len();
            let (start, end) = match page {
                Page::All => (0, total),
                Page::Offset { skip, take } => {
                    let start = (*skip).min(total);
                    (start, start.saturating_add(*take).min(total))
                }
                Page::After { cursor, first } => {
                    let start = cursor
                        .as_ref()
                        .and_then(|c| key_position(derived, c).map(|i| i + 1))
                        .unwrap_or(0)
                        .min(total);
                    (start, start.saturating_add(*first).min(total))
                }
                Page::Before { cursor, last } => {
                    let end = cursor
                        .as_ref()
                        .and_then(|c| key_position(derived, c))
                        .unwrap_or(total)
                        .min(total);
                    (end.saturating_sub(*last), end)
                }
            };

            let window = derived.get(start..end).unwrap_or_default();
            let records: Vec<Record> = window
                .iter()
                .filter_map(|key| self.get(entity, key))
                .collect();

            return PageResult {
                has_previous: start > 0,
                has_next: end < total,
                start_cursor: window.first().map(|key| Cursor::new(key.to_string())),
                end_cursor: window.last().map(|key| Cursor::new(key.to_string())),
                records,
                total,
            };
        }

        let keys = self.keys(entity);
        let total = keys.len();

        let (start, end) = match page {
            Page::All => (0, total),
            Page::Offset { skip, take } => {
                let start = (*skip).min(total);
                (start, start.saturating_add(*take).min(total))
            }
            Page::After { cursor, first } => {
                let start = cursor
                    .as_ref()
                    .and_then(|c| key_position(&keys, c).map(|i| i + 1))
                    .unwrap_or(0)
                    .min(total);
                (start, start.saturating_add(*first).min(total))
            }
            Page::Before { cursor, last } => {
                let end = cursor
                    .as_ref()
                    .and_then(|c| key_position(&keys, c))
                    .unwrap_or(total)
                    .min(total);
                (end.saturating_sub(*last), end)
            }
        };

        let window = keys.get(start..end).unwrap_or_default();
        let records: Vec<Record> = window
            .iter()
            .filter_map(|key| self.get(entity, key))
            .collect();

        PageResult {
            has_previous: start > 0,
            has_next: end < total,
            start_cursor: window.first().map(|key| Cursor::new(key.to_string())),
            end_cursor: window.last().map(|key| Cursor::new(key.to_string())),
            records,
            total,
        }
    }

    /// Follow a relation from one instance.
    pub fn related(
        &self,
        entity: &str,
        key: &EntityKey,
        field: &str,
        selection: &Selection,
    ) -> crate::Result<PageResult> {
        let entity_type = self
            .graph
            .get(entity)
            .ok_or_else(|| crate::mp_err!("Unknown entity `{entity}`"))?;
        let field_def = entity_type
            .field(field)
            .ok_or_else(|| crate::mp_err!("`{entity}` has no field `{field}`"))?;
        let relation = field_def
            .relation()
            .ok_or_else(|| crate::mp_err!("`{entity}.{field}` is not a relation"))?;

        let mut records = match relation.cardinality {
            Cardinality::One => self
                .relation_target(entity, key, field, relation)
                .into_iter()
                .collect::<Vec<_>>(),
            Cardinality::Many => self.relation_children(entity, key, relation),
        };

        records.retain(|record| selection.filters.iter().all(|p| matches(record, p)));
        sort_records(&mut records, &selection.sort);
        Ok(paginate(&records, &selection.page))
    }

    /// The single instance a to-one relation points at.
    #[must_use]
    pub fn relation_target(
        &self,
        entity: &str,
        key: &EntityKey,
        field: &str,
        relation: &Relation,
    ) -> Option<Record> {
        let (target, target_key) = self.link_key(entity, key, field, relation)?;
        self.get(target.as_str(), &target_key)
    }

    /// Which instance a to-one link points at, as an entity and a key.
    ///
    /// Answering with the key rather than the record is what lets a delete
    /// check every referencing record without building one: the derived case
    /// is pure arithmetic over the census, and only a record that has actually
    /// been written has to be read.
    fn link_key(
        &self,
        entity: &str,
        key: &EntityKey,
        field: &str,
        relation: &Relation,
    ) -> Option<(LeanString, EntityKey)> {
        // A write can retarget a relation, and an explicit foreign key wins
        // over the derived one. The key may be carried by a sibling field, so
        // it is the carrier that is read rather than the link's own field.
        if self.is_written(entity, key) {
            let carrier = relation.carrier.key_field(&LeanString::from(field)).clone();
            if let Some(record) = self.get(entity, key)
                && let Some(stated) = record
                    .fields
                    .get(carrier.as_str())
                    .and_then(values::key_text)
            {
                let candidate = self.entity_key_of(relation.target.as_str(), &stated);
                if let Some(found) = relation
                    .concrete_targets()
                    .iter()
                    .find(|target| self.get(target.as_str(), &candidate).is_some())
                {
                    return Some((found.clone(), candidate));
                }
            }
        }

        let ordinal = self.ordinal_of(entity, key)?;
        // An abstract target resolves to one of its members, chosen per
        // instance so a polymorphic field is stable but not uniform.
        let target = self.chosen_member(entity, ordinal, field, relation)?;
        let target_key =
            self.owner_key(entity, self.index_of(entity, key)?, field, target.as_str())?;
        Some((target, target_key))
    }

    /// The key an entity is filed under, read from one string.
    ///
    /// A composite key is written the way it prints: its parts separated by
    /// `/`, which is what a path addressing it looks like anyway.
    #[must_use]
    pub fn entity_key_of(&self, entity: &str, key: &str) -> EntityKey {
        let parts = self
            .graph
            .get(entity)
            .map_or(1, |entity| entity.key.len().max(1));
        if parts <= 1 {
            return EntityKey::single(key);
        }
        EntityKey::from_parts(key.splitn(parts, '/').map(LeanString::from))
    }

    /// Every instance of the target whose owning link resolves back to `key`.
    ///
    /// The inverse of the to-one derivation, so the two sides of one relation
    /// always agree: `user.posts` contains exactly the posts whose `author`
    /// resolves to that user.
    fn relation_children(&self, entity: &str, key: &EntityKey, relation: &Relation) -> Vec<Record> {
        // An abstract collection draws from every concrete member, so a
        // polymorphic list contains a mixture the way the real one does.
        let mut children = Vec::new();
        for member in relation.concrete_targets() {
            let Some(target) = self.graph.get(member.as_str()) else {
                continue;
            };

            // When both sides are collections there is no owner to derive
            // from — a file belongs to several collections and a collection
            // holds several files. Membership has to be computed the same way
            // from either end, or the two directions disagree.
            if is_membership(target, entity) {
                children.extend(
                    self.membership_positions(entity, key, member.as_str())
                        .into_iter()
                        .filter_map(|position| {
                            self.census
                                .get(member.as_str())?
                                .derived
                                .get(usize::try_from(position).ok()?)
                                .cloned()
                        })
                        .filter_map(|child_key| self.get(member.as_str(), &child_key)),
                );
                // Members created at runtime are not in the table. Bounded by
                // the number of creations rather than by the size of the world.
                children.extend(
                    self.created_keys(member.as_str())
                        .into_iter()
                        .filter(|child_key| {
                            self.shares_membership(member.as_str(), child_key, entity, key)
                        })
                        .filter_map(|child_key| self.get(member.as_str(), &child_key)),
                );
                continue;
            }

            let back = reciprocal_link(target, entity);
            let role = back.map_or_else(String::new, |(field, _)| field.name.to_string());
            let carrier =
                back.map(|(field, relation)| relation.carrier.key_field(&field.name).clone());

            // The derived children are a contiguous run of the member's
            // partition positions, so this reads only that run rather than
            // filtering every child of every parent.
            if let Some(parent_index) = self.index_of(entity, key) {
                let ownership = self.ownership(member.as_str(), entity, &role);
                children.extend(ownership.children_of(parent_index).into_iter().filter_map(
                    |index| {
                        let child_key = self
                            .census
                            .get(member.as_str())?
                            .derived
                            .get(usize::try_from(index).ok()?)?
                            .clone();
                        // A child that has been written answers from its own
                        // fields, and may have been pointed somewhere else since.
                        if self.is_written(member.as_str(), &child_key) {
                            return None;
                        }
                        self.get(member.as_str(), &child_key)
                    },
                ));
            }

            // Everything written: records created here, and derived records
            // whose link was changed. Bounded by the number of writes rather
            // than by the size of the world.
            let Some(carrier) = &carrier else {
                continue;
            };
            let role = role.as_str();
            let mut written: Vec<EntityKey> = self
                .reverse_links
                .read()
                .candidates_for(entity, key)
                .into_iter()
                .filter(|(child, field, _)| child == member && field == role)
                .map(|(.., child_key)| child_key)
                .collect();
            // As they are listed anywhere else, and not as a hash has them.
            written.sort_by_cached_key(|child| {
                let is_made = self.index_of(member.as_str(), child).is_none();
                let place = self.ordinal_of(member.as_str(), child);
                (is_made, place, child.clone())
            });
            children.extend(written.into_iter().filter_map(|child_key| {
                let record = self.get(member.as_str(), &child_key)?;
                let stated = record
                    .fields
                    .get(carrier.as_str())
                    .and_then(values::key_text)?;
                (self.entity_key_of(entity, &stated) == *key).then_some(record)
            }));
        }
        children
    }

    /// Every key of an entity that a write brought into being.
    ///
    /// Its size is the number of creations, not the size of the world.
    fn created_keys(&self, entity: &str) -> Vec<EntityKey> {
        self.created
            .read()
            .keys_of(entity)
            .cloned()
            .unwrap_or_default()
    }

    /// The positions of `target` sharing a membership with one instance.
    ///
    /// A derived instance reads the inverted table; one created at runtime is
    /// not in it, so its own side is drawn from the function the table was
    /// built from. Both ends of a membership therefore answer from one
    /// derivation, which is what stops `collection.items` and
    /// `doc.collections` contradicting each other.
    fn membership_positions(&self, entity: &str, key: &EntityKey, target: &str) -> Vec<u32> {
        let table = self.membership(entity, target);
        let index = self.index_of(entity, key);

        // A membership an entity has with itself has one side, so it is only
        // symmetric if both are read: two instances are related when either
        // one drew the other.
        if entity == target {
            let Some(index) = index.and_then(|index| usize::try_from(index).ok()) else {
                return Vec::new();
            };
            let mut both = table.by_anchor.get(index).cloned().unwrap_or_default();
            both.extend(table.by_member.get(index).into_iter().flatten().copied());
            both.sort_unstable();
            both.dedup();
            return both;
        }

        let (anchor, _) = membership_sides(entity, target);
        if let Some(index) = index.and_then(|index| usize::try_from(index).ok()) {
            let side = if anchor == entity {
                &table.by_anchor
            } else {
                &table.by_member
            };
            return side.get(index).cloned().unwrap_or_default();
        }

        // Nothing draws an anchor created at runtime: the draw lands inside
        // the anchor's census, which a created key sits past the end of.
        if anchor == entity {
            return Vec::new();
        }
        let Some(ordinal) = self.ordinal_of(entity, key) else {
            return Vec::new();
        };
        let mut drawn: Vec<u32> =
            membership_of(self.config.seed, target, &table.preference, entity, ordinal)
                .into_iter()
                .filter_map(|index| u32::try_from(index).ok())
                .collect();
        drawn.sort_unstable();
        drawn.dedup();
        drawn
    }

    /// Whether two instances are on opposite ends of the same many-to-many
    /// membership.
    fn shares_membership(
        &self,
        left: &str,
        left_key: &EntityKey,
        right: &str,
        right_key: &EntityKey,
    ) -> bool {
        let Some(index) = self.index_of(right, right_key) else {
            return false;
        };
        self.membership_positions(left, left_key, right)
            .contains(&index)
    }

    /// How many instances of `target` share a membership with one instance.
    ///
    /// The same enumeration `relation_children` walks, counted rather than
    /// built, so a count field and the collection it names cannot disagree.
    fn membership_count(&self, entity: &str, key: &EntityKey, target: &str) -> usize {
        let derived = self
            .membership_positions(entity, key, target)
            .into_iter()
            .filter_map(|position| {
                self.census
                    .get(target)?
                    .derived
                    .get(usize::try_from(position).ok()?)
            })
            .filter(|child_key| !self.is_tombstoned(target, child_key))
            .count();
        let created = self
            .created_keys(target)
            .into_iter()
            .filter(|child_key| !self.is_tombstoned(target, child_key))
            .filter(|child_key| self.shares_membership(target, child_key, entity, key))
            .count();
        derived + created
    }

    /// Which concrete entity an abstract link resolves to for one instance.
    fn chosen_member(
        &self,
        entity: &str,
        ordinal: u64,
        field: &str,
        relation: &Relation,
    ) -> Option<LeanString> {
        let members = relation.concrete_targets();
        match members {
            [] => None,
            [only] => Some(only.clone()),
            many => {
                let stream = format!("{entity}.{field}#member");
                let derived = rng::derive_seed(self.config.seed, &stream, ordinal);
                let index = usize::try_from(derived % many.len() as u64).ok()?;
                many.get(index).cloned()
            }
        }
    }

    /// Apply a write.
    pub fn apply(&self, entity: &str, mutation: Mutation) -> crate::Result<Written> {
        let entity_type = self
            .graph
            .get(entity)
            .ok_or_else(|| crate::mp_err!("Unknown entity `{entity}`"))?;

        match mutation {
            Mutation::Insert { values } => self.insert(entity_type, values),
            Mutation::Patch { key, values } => self.patch(entity_type, &key, values, false),
            Mutation::Replace { key, values } => self.patch(entity_type, &key, values, true),
            Mutation::Remove { key } => self.remove(entity_type, &key),
        }
    }

    /// Atomically evaluate `precondition` against the current record and apply
    /// `mutation` under the same per-`(entity, key)` write lock.
    ///
    /// Used by conditional HTTP writes (`If-Match` / `ETag`) so concurrent
    /// updates against the same tag cannot both pass the precondition check.
    /// If the target record does not exist, `precondition` is not invoked and
    /// the normal not-found error is returned.
    pub fn apply_if<F>(
        &self,
        entity: &str,
        mutation: Mutation,
        precondition: F,
    ) -> crate::Result<ConditionalWrite>
    where
        F: FnOnce(&Record) -> bool,
    {
        let entity_type = self
            .graph
            .get(entity)
            .ok_or_else(|| crate::mp_err!("Unknown entity `{entity}`"))?;

        match mutation {
            Mutation::Insert { values } => self
                .insert(entity_type, values)
                .map(ConditionalWrite::Applied),
            Mutation::Patch { key, values } => {
                self.patch_if(entity_type, &key, values, false, precondition)
            }
            Mutation::Replace { key, values } => {
                self.patch_if(entity_type, &key, values, true, precondition)
            }
            Mutation::Remove { key } => self.remove_if(entity_type, &key, precondition),
        }
    }

    fn insert(&self, entity: &EntityType, values: JsonValue) -> crate::Result<Written> {
        self.insert_as(entity, values, Completion::Whole)
    }

    fn insert_as(
        &self,
        entity: &EntityType,
        values: JsonValue,
        completion: Completion,
    ) -> crate::Result<Written> {
        let JsonValue::Object(provided) = values else {
            return Err(crate::mp_err!(
                "`{}` can only be created from an object",
                entity.name
            ));
        };
        let provided = self.read_links(entity, provided);

        // Lock order: `insert_lock` -> `key_locks` -> `created` -> `delta`.
        // Holding `insert_lock` ensures ordinal allocation, `Delta::Created`
        // insertion, and `created` publication happen without any visibility
        // window where `keys()`/`count()` sees `key` before `get(key)` can
        // read it.
        let _insert_guard = self.insert_lock.lock();

        let sequence = self.next_created.fetch_add(1, Ordering::Relaxed);
        let key = match key_from_values(entity, &provided) {
            Some(key) => key,
            None => self.created_key(entity, sequence),
        };

        let _key_guard = self.key_locks.lock(entity.name.as_str(), &key);

        if self.get(entity.name.as_str(), &key).is_some()
            || self.created.read().contains(entity.name.as_str(), &key)
        {
            return Err(crate::mp_err!(
                "`{}` with key `{key}` already exists",
                entity.name
            ));
        }

        // The ordinal a created record derives from sits past the census, so
        // every ordinal-keyed derivation — its values, its links, which
        // collections it belongs to — works for it exactly as for a seeded one.
        let base = self
            .census
            .get(entity.name.as_str())
            .map_or(0, |census| census.derived.len() as u64);
        let next_pos = self.created.read().count(entity.name.as_str()) as u64;
        let ordinal = base.saturating_add(next_pos);

        // Fields the caller left out still have to exist: the response is
        // validated against the same schema a real one would be.
        // A record a client just made came into being now, whatever ordinal
        // it derives its values from: the census runs backward in time and its
        // far end is where the oldest instances are.
        let mut fields = values::generate_fields(
            &entity.fields,
            "",
            ValueSeed::arriving(
                self.config.seed,
                entity.name.as_str(),
                ordinal,
                clock::now(),
            ),
        );
        // A created record is not part of the derived partition, so its links
        // are drawn from the child position its ordinal would have had — enough
        // to give it a plausible owner, with anything the caller stated
        // overriding it below.
        let children = self
            .census
            .get(entity.name.as_str())
            .map_or(0, |census| census.derived.len());
        let index = (children > 0).then(|| u32::try_from(ordinal % children as u64).unwrap_or(0));
        self.write_links(entity, ordinal, index, &mut fields);
        self.write_counts(entity, &key, &mut fields);
        if completion == Completion::Required {
            fields.retain(|name, _| entity.field(name).is_some_and(|field| field.required));
        }
        if completion == Completion::Whole {
            // What somebody just made has not been anywhere yet.
            for field in &entity.fields {
                if let ValueSpec::Lifecycle(machine) = &field.value
                    && let Some(first) = machine.initial()
                {
                    fields.insert(field.name.to_string(), first.name.as_str().into());
                }
            }
        }
        let stated: Vec<String> = provided.keys().cloned().collect();
        for (name, value) in provided {
            fields.insert(name, value);
        }
        write_key_fields(entity, &key, &mut fields);
        // What the caller wrote stands, even where it disagrees with the rest
        // of the record — that is what the caller asked for.
        values::wire(&entity.fields, &mut fields, &stated);

        // Publish `Delta::Created` BEFORE exposing `key` in `self.created` so
        // `keys()`/`count()` can never observe a key whose `get()` returns None.
        if let Some(map) = self.delta.get(entity.name.as_str()) {
            map.insert(key.clone(), Delta::Created(fields.clone()));
        }
        self.index_written_links(entity, &key, &fields);
        self.created.write().push(&entity.name, key.clone());

        let record = Record {
            entity: entity.name.clone(),
            key,
            fields,
        };
        if self.changes.receiver_count() > 0 {
            let _ = self.changes.send(EntityChange::Created {
                entity: record.entity.clone(),
                key: record.key.clone(),
                record: record.clone(),
            });
        }

        Ok(Written::Created(record))
    }

    fn patch(
        &self,
        entity: &EntityType,
        key: &EntityKey,
        values: JsonValue,
        replace: bool,
    ) -> crate::Result<Written> {
        match self.patch_if(entity, key, values, replace, |_| true)? {
            ConditionalWrite::Applied(written) => Ok(written),
            ConditionalWrite::PreconditionFailed => Err(crate::mp_err!(
                "precondition failed for `{}` `{key}`",
                entity.name
            )),
        }
    }

    fn patch_if<F>(
        &self,
        entity: &EntityType,
        key: &EntityKey,
        values: JsonValue,
        replace: bool,
        precondition: F,
    ) -> crate::Result<ConditionalWrite>
    where
        F: FnOnce(&Record) -> bool,
    {
        let JsonValue::Object(provided) = values else {
            return Err(crate::mp_err!(
                "`{}` can only be updated from an object",
                entity.name
            ));
        };
        let provided = self.read_links(entity, provided);

        let _key_guard = self.key_locks.lock(entity.name.as_str(), key);
        let existing = self
            .get(entity.name.as_str(), key)
            .ok_or_else(|| crate::mp_err!("`{}` with key `{key}` not found", entity.name))?;

        if !precondition(&existing) {
            return Ok(ConditionalWrite::PreconditionFailed);
        }

        refuse_undeclared_states(entity, &existing.fields, &provided)?;

        let mut fields = if replace {
            JsonMap::new()
        } else {
            existing.fields
        };
        for (name, value) in provided {
            fields.insert(name, value);
        }
        write_key_fields(entity, key, &mut fields);

        // A replacement is stored as one, whatever the record's provenance.
        // Keeping it as a patch made the same verb mean two things: on a
        // seeded record `get` merged it back over the derived values, so a
        // `PUT` that dropped a field got that field back on the next `GET`,
        // while on a created record the delta was returned verbatim and the
        // replacement really replaced.
        let created = self
            .delta
            .get(entity.name.as_str())
            .is_some_and(|map| matches!(map.get(key).as_deref(), Some(Delta::Created(_))));
        let held = match (created, replace) {
            (true, _) => Delta::Created(fields.clone()),
            (false, true) => Delta::Replaced(fields.clone()),
            (false, false) => Delta::Patched(fields.clone()),
        };
        if let Some(map) = self.delta.get(entity.name.as_str()) {
            map.insert(key.clone(), held);
        }
        self.index_written_links(entity, key, &fields);

        let record = Record {
            entity: entity.name.clone(),
            key: key.clone(),
            fields,
        };
        if self.changes.receiver_count() > 0 {
            let _ = self.changes.send(EntityChange::Updated {
                entity: record.entity.clone(),
                key: record.key.clone(),
                record: record.clone(),
            });
        }

        Ok(ConditionalWrite::Applied(Written::Updated(record)))
    }

    fn remove(&self, entity: &EntityType, key: &EntityKey) -> crate::Result<Written> {
        match self.remove_if(entity, key, |_| true)? {
            ConditionalWrite::Applied(written) => Ok(written),
            ConditionalWrite::PreconditionFailed => Err(crate::mp_err!(
                "precondition failed for `{}` `{key}`",
                entity.name
            )),
        }
    }

    fn remove_if<F>(
        &self,
        entity: &EntityType,
        key: &EntityKey,
        precondition: F,
    ) -> crate::Result<ConditionalWrite>
    where
        F: FnOnce(&Record) -> bool,
    {
        let _key_guard = self.key_locks.lock(entity.name.as_str(), key);
        let Some(existing) = self.get(entity.name.as_str(), key) else {
            return Err(crate::mp_err!(
                "`{}` with key `{key}` not found",
                entity.name
            ));
        };

        if !precondition(&existing) {
            return Ok(ConditionalWrite::PreconditionFailed);
        }

        let (dependents, loose) = self.split_dependents(entity.name.as_str(), key);
        if !dependents.is_empty() && !self.config.cascade_delete {
            return Err(crate::FerrimockError::Conflict(format!(
                "`{}` `{key}` still has {} dependent record(s)",
                entity.name,
                dependents.len()
            )));
        }

        // To a fixpoint, not one generation. Over a real hierarchy a single
        // level of cascade tombstones the children and leaves every generation
        // below them pointing at a record that is gone — the dangling key this
        // store exists to make impossible. `seen` is what stops a link a write
        // retargeted from walking in a circle.
        let notify = self.changes.receiver_count() > 0;
        let mut seen: FxHashSet<(LeanString, EntityKey)> = FxHashSet::default();
        seen.insert((entity.name.clone(), key.clone()));
        let mut pending = dependents;
        let mut loose = loose;
        while let Some((child_entity, child_key)) = pending.pop() {
            if !seen.insert((child_entity.clone(), child_key.clone())) {
                continue;
            }
            let (more, more_loose) = self.split_dependents(child_entity.as_str(), &child_key);
            pending.extend(more);
            loose.extend(more_loose);
            if self.tombstone(child_entity.clone(), &child_key) && notify {
                let _ = self.changes.send(EntityChange::Deleted {
                    entity: child_entity,
                    key: child_key,
                });
            }
        }

        for (child_entity, field, child_key) in loose {
            if !seen.contains(&(child_entity.clone(), child_key.clone())) {
                self.let_go(child_entity.as_str(), &field, &child_key);
            }
        }

        if self.tombstone(entity.name.clone(), key) && notify {
            let _ = self.changes.send(EntityChange::Deleted {
                entity: entity.name.clone(),
                key: key.clone(),
            });
        }
        Ok(ConditionalWrite::Applied(Written::Removed(key.clone())))
    }

    /// The records that go with one, and those that only lose their link to it.
    ///
    /// An order without its customer is no order. A person whose manager left
    /// is still there, and the schema says so: the field may be null or absent.
    fn split_dependents(&self, entity: &str, key: &EntityKey) -> (Vec<Dependent>, Vec<LooseLink>) {
        let mut bound = Vec::new();
        let mut loose = Vec::new();
        for (child_entity, field, child_key) in self.dependents_of(entity, key) {
            // What has no parent is the top of a tree, and not what is left of one.
            let is_branch = field.to_ascii_lowercase().starts_with("parent");
            let may_lack_it = self.config.keep_loose
                && !is_branch
                && self
                    .graph
                    .get(child_entity.as_str())
                    .and_then(|child| child.field(field.as_str()))
                    .is_some_and(|held| held.nullable || !held.required);
            if may_lack_it {
                loose.push((child_entity, field, child_key));
            } else {
                bound.push((child_entity, child_key));
            }
        }
        (bound, loose)
    }

    /// Take the link in `field` out of a record.
    ///
    /// Takes no key lock: the record it is let go of is being removed under
    /// one, and both keys may be in the same stripe.
    fn let_go(&self, entity: &str, field: &str, key: &EntityKey) {
        let (Some(definition), Some(mut record)) = (self.graph.get(entity), self.get(entity, key))
        else {
            return;
        };
        let Some(held) = definition.field(field) else {
            return;
        };
        let carrier = held.relation().map_or_else(
            || held.name.clone(),
            |relation| relation.carrier.key_field(&held.name).clone(),
        );
        if held.nullable {
            record.fields.insert(carrier.to_string(), JsonValue::Null);
        } else {
            record.fields.remove(carrier.as_str());
        }
        let Some(map) = self.delta.get(entity) else {
            return;
        };
        let is_created = matches!(map.get(key).as_deref(), Some(Delta::Created(_)));
        // Whole, because a patch without a field is one that says nothing of it.
        let written = if is_created {
            Delta::Created(record.fields.clone())
        } else {
            Delta::Replaced(record.fields.clone())
        };
        map.insert(key.clone(), written);
        self.index_written_links(definition, key, &record.fields);
        if self.changes.receiver_count() > 0 {
            let _ = self.changes.send(EntityChange::Updated {
                entity: record.entity.clone(),
                key: record.key.clone(),
                record,
            });
        }
    }

    /// Mark a record removed, keeping the per-entity tally `count` reads and
    /// clearing any reverse-link entries originating from it. Returns `true`
    /// when the record was newly tombstoned.
    fn tombstone(&self, entity: LeanString, key: &EntityKey) -> bool {
        let replaced = self
            .delta
            .get(entity.as_str())
            .and_then(|map| map.insert(key.clone(), Delta::Tombstone));
        // Removing something already removed must not count twice.
        if matches!(replaced, Some(Delta::Tombstone)) {
            return false;
        }
        self.reverse_links
            .write()
            .remove_child(entity.as_str(), key);
        *self.tombstones.write().entry(entity).or_default() += 1;
        true
    }

    /// Update the delta reverse-link index for a written (created, patched, or
    /// replaced) record so `dependents_of` finds it in O(children).
    fn index_written_links(
        &self,
        entity: &EntityType,
        key: &EntityKey,
        fields: &JsonMap<String, JsonValue>,
    ) {
        let mut targets: Vec<(LeanString, EntityKey, LeanString)> = Vec::new();
        let child_index = self.index_of(entity.name.as_str(), key);
        let child_ordinal = child_index.and_then(|_| self.ordinal_of(entity.name.as_str(), key));

        for (field, relation) in entity.relations() {
            if relation.cardinality != Cardinality::One {
                continue;
            }
            let carrier = relation.carrier.key_field(&field.name);
            if let Some(stated) = fields.get(carrier.as_str()).and_then(values::key_text) {
                let target_key = self.entity_key_of(relation.target.as_str(), &stated);
                for concrete in relation.concrete_targets() {
                    targets.push((concrete.clone(), target_key.clone(), field.name.clone()));
                }
            }
            // Derived records with a written delta fall back to their derived
            // owner in `link_key` whenever the carrier is null/absent or does
            // not resolve, so index that derived target as a candidate too.
            if let (Some(idx), Some(ord)) = (child_index, child_ordinal)
                && let Some(derived_target) =
                    self.chosen_member(entity.name.as_str(), ord, field.name.as_str(), relation)
                && let Some(derived_owner) = self.owner_key(
                    entity.name.as_str(),
                    idx,
                    field.name.as_str(),
                    derived_target.as_str(),
                )
            {
                targets.push((derived_target, derived_owner, field.name.clone()));
            }
        }

        self.reverse_links
            .write()
            .set_child_targets(&entity.name, key, targets);
    }

    /// Records that point at `key` through a to-one relation, in O(children).
    ///
    /// Unwritten derived dependents come straight from each incoming relation's
    /// [`Ownership`] partition range; written (created/retargeted) dependents
    /// come from [`DeltaReverseIndex`] verified against [`Self::link_key`].
    fn dependents_of(&self, entity: &str, key: &EntityKey) -> Vec<LooseLink> {
        let mut found = Vec::new();

        // 1. Derived (unwritten) dependents via Ownership reverse partition ranges.
        if let Some(parent_index) = self.index_of(entity, key)
            && let Some(incoming) = self.incoming_to_one.get(entity)
        {
            for (child_entity, field_name) in incoming {
                let (Some(candidate), Some(child_census)) = (
                    self.graph.get(child_entity.as_str()),
                    self.census.get(child_entity.as_str()),
                ) else {
                    continue;
                };
                let Some(relation) = candidate
                    .field(field_name.as_str())
                    .and_then(FieldDef::relation)
                else {
                    continue;
                };
                let polymorphic = relation.concrete_targets().len() > 1;
                let ownership = self.ownership(child_entity.as_str(), entity, field_name.as_str());

                for child_index in ownership.children_of(parent_index) {
                    let Some(child_key) = usize::try_from(child_index)
                        .ok()
                        .and_then(|at| child_census.derived.get(at))
                    else {
                        continue;
                    };
                    // Written records (including tombstones) are handled via
                    // `reverse_links` below.
                    if self.is_written(child_entity.as_str(), child_key) {
                        continue;
                    }
                    if polymorphic {
                        let Some(slot) = child_census.slots.get(child_key) else {
                            continue;
                        };
                        let matches_target = self
                            .chosen_member(
                                child_entity.as_str(),
                                slot.ordinal,
                                field_name.as_str(),
                                relation,
                            )
                            .is_some_and(|chosen| chosen == entity);
                        if !matches_target {
                            continue;
                        }
                    }
                    found.push((child_entity.clone(), field_name.clone(), child_key.clone()));
                }
            }
        }

        // 2. Written (created/patched/replaced) dependents via DeltaReverseIndex.
        let written_candidates = self.reverse_links.read().candidates_for(entity, key);
        for (child_entity, field_name, child_key) in written_candidates {
            if self.is_tombstoned(child_entity.as_str(), &child_key) {
                continue;
            }
            let Some(relation) = self
                .graph
                .get(child_entity.as_str())
                .and_then(|candidate| candidate.field(field_name.as_str()))
                .and_then(FieldDef::relation)
            else {
                continue;
            };
            let points_at = self
                .link_key(
                    child_entity.as_str(),
                    &child_key,
                    field_name.as_str(),
                    relation,
                )
                .is_some_and(|(target, target_key)| target == entity && &target_key == key);
            if points_at {
                found.push((child_entity, field_name, child_key));
            }
        }

        found
    }

    /// A key for a record created at runtime.
    ///
    /// Derived the same way the base layer derives keys, but from an ordinal
    /// past the end of the census — so it looks like every other key of that
    /// entity (a uuid stays a uuid, an integer keeps counting) while being
    /// unable to collide with one the base layer would hand out.
    fn created_key(&self, entity: &EntityType, sequence: u64) -> EntityKey {
        let census = self.census.get(entity.name.as_str());
        let base = census.map_or(0, |census| census.derived.len() as u64);
        let scalars = key_scalars(entity);
        let created = self.created.read();

        // Numbers go on from the records that were given.
        if self.given_count(entity.name.as_str()) > 0
            && let [(_, scalar)] = scalars.as_slice()
            && matches!(scalar.kind, ScalarKind::Int)
        {
            let known = created.keys_of(entity.name.as_str()).into_iter().flatten();
            let derived = census.into_iter().flat_map(|census| &census.derived);
            let last = known
                .chain(derived)
                .filter_map(|key| key.parts().next()?.parse::<i64>().ok())
                .max();
            if let Some(next) = last.and_then(|last| last.checked_add(1)) {
                return EntityKey::single(next.to_string());
            }
        }

        // Probing rather than trusting the arithmetic: `base + sequence` is
        // free the moment it is computed, but a rebuild that grew the entity
        // can have handed the same ordinal to the census since, and two records
        // under one key is worse than a gap in the numbering.
        let mut ordinal = base.saturating_add(sequence);
        loop {
            let arrival = Arrival::created(clock::now());
            let key = derive_key(
                self.config.seed,
                entity.name.as_str(),
                &scalars,
                ordinal,
                arrival,
            );
            let clashes = census.is_some_and(|census| census.slots.contains_key(&key))
                || created.contains(entity.name.as_str(), &key);
            if !clashes {
                return key;
            }
            ordinal = ordinal.saturating_add(1);
        }
    }

    /// Lift every write off the store.
    ///
    /// The base layer is derived from the seed and never stored, so a snapshot
    /// plus the seed is the whole world.
    #[must_use]
    pub fn export_delta(&self) -> DeltaSnapshot {
        let given: FxHashMap<(&LeanString, &EntityKey), &Delta> = self
            .given
            .entries
            .iter()
            .map(|(entity, key, delta)| ((entity, key), delta))
            .collect();
        let mut entries: Vec<(LeanString, EntityKey, Delta)> = self
            .delta
            .iter()
            .flat_map(|(entity, map)| {
                map.iter()
                    .filter(|held| given.get(&(entity, held.key())) != Some(&held.value()))
                    .map(|held| (entity.clone(), held.key().clone(), held.value().clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        // DashMap iterates arbitrarily; a snapshot that reorders writes would
        // make a rebuild depend on hash order.
        entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let mut created = self.created.read().order.clone();
        for (entity, keys) in &mut created {
            keys.drain(..self.given_count(entity.as_str()).min(keys.len()));
        }
        created.retain(|_, keys| !keys.is_empty());

        DeltaSnapshot {
            entries,
            created,
            next_created: self.next_created.load(Ordering::Relaxed),
        }
    }

    /// Put a snapshot's writes back on, reporting the ones that no longer fit.
    ///
    /// A creation carries its own fields, so it survives any rebuild. A patch
    /// or a replacement stands in for a derived record, so it survives only
    /// while the record it stands in for still exists — shrinking an entity's
    /// count can take that away, and the caller is told rather than left with
    /// a silent hole.
    pub fn import_delta(&self, snapshot: DeltaSnapshot) -> Vec<DeltaConflict> {
        let mut conflicts = Vec::new();
        let mut to_index: Vec<(LeanString, EntityKey, JsonMap<String, JsonValue>)> = Vec::new();

        for (entity, key, delta) in snapshot.entries {
            // Both layer over a record the census still has to hold.
            if matches!(delta, Delta::Patched(_) | Delta::Replaced(_))
                && self.ordinal_of(entity.as_str(), &key).is_none()
            {
                conflicts.push(DeltaConflict {
                    entity,
                    key,
                    reason: "the record this patch layered over no longer exists",
                });
                continue;
            }
            if matches!(delta, Delta::Tombstone) {
                self.tombstone(entity, &key);
                continue;
            }
            // A change of a record that was given, which nobody gives any more.
            if matches!(delta, Delta::Created(_))
                && !self.created.read().contains(entity.as_str(), &key)
                && !snapshot
                    .created
                    .get(entity.as_str())
                    .is_some_and(|keys| keys.contains(&key))
            {
                conflicts.push(DeltaConflict {
                    entity,
                    key,
                    reason: "the record this write changed is no longer given",
                });
                continue;
            }
            if let Delta::Created(ref fields)
            | Delta::Patched(ref fields)
            | Delta::Replaced(ref fields) = delta
            {
                to_index.push((entity.clone(), key.clone(), fields.clone()));
            }
            if let Some(map) = self.delta.get(entity.as_str()) {
                map.insert(key, delta);
            }
        }

        {
            let mut created = self.created.write();
            for (entity, keys) in snapshot.created {
                for key in keys {
                    if !created.contains(entity.as_str(), &key) {
                        created.push(&entity, key);
                    }
                }
            }
        }
        self.next_created
            .fetch_max(snapshot.next_created, Ordering::Relaxed);

        for (entity, key, fields) in to_index {
            if let Some(entity_type) = self.graph.get(entity.as_str()) {
                self.index_written_links(entity_type, &key, &fields);
            }
        }

        conflicts
    }

    /// Drop every write, leaving exactly what the seed derives.
    pub fn reset(&self) {
        for map in self.delta.values() {
            map.clear();
        }
        self.reverse_links.write().clear();
        self.created.write().clear();
        self.tombstones.write().clear();
        self.next_created.store(0, Ordering::Relaxed);
        self.import_delta(self.given.clone());
    }

    /// Whether this key names something the world remembers removing.
    ///
    /// The difference between "there is nothing here" and "there was, and it
    /// is gone" is a real one to a client: one says try a different key, the
    /// other says stop asking.
    #[must_use]
    pub fn was_removed(&self, entity: &str, key: &EntityKey) -> bool {
        self.is_tombstoned(entity, key)
    }

    fn is_tombstoned(&self, entity: &str, key: &EntityKey) -> bool {
        self.delta
            .get(entity)
            .and_then(|map| map.get(key))
            .is_some_and(|entry| matches!(entry.value(), Delta::Tombstone))
    }

    /// The ordinal an instance derives from: its census ordinal, or — for a
    /// record created at runtime — its position past the end of the census.
    fn ordinal_of(&self, entity: &str, key: &EntityKey) -> Option<u64> {
        if let Some(slot) = self
            .census
            .get(entity)
            .and_then(|census| census.slots.get(key))
        {
            return Some(slot.ordinal);
        }
        let base = self
            .census
            .get(entity)
            .map_or(0, |census| census.derived.len() as u64);
        let position = self.created.read().position_of(entity, key)?;
        Some(base.saturating_add(position))
    }

    /// Where a derived instance sits among its siblings. `None` for a record
    /// created at runtime: those are not part of the derived partition, and
    /// their links are read from what they were written with.
    fn index_of(&self, entity: &str, key: &EntityKey) -> Option<u32> {
        Some(self.census.get(entity)?.slots.get(key)?.index)
    }

    /// Where a record is.
    ///
    /// One hop, along the derived path only. A folder's files are in the same
    /// place the folder is, which is what a place is *for* — but the parent's
    /// own place is its own draw rather than its parent's, because a chain
    /// would put every record in the world in one country, and because
    /// resolving a parent through the delta would reach `get`, which reaches
    /// `base_fields`, which is where this is called from.
    ///
    /// The stated consequence: a client that retargets a relation gets a child
    /// whose placed fields still agree with the parent the seed gave it.
    fn place_of(&self, entity: &EntityType, key: &EntityKey) -> &'static fake_data::Place {
        let ordinal = self.ordinal_of(entity.name.as_str(), key);
        let own =
            || ValueSeed::place_for(self.config.seed, entity.name.as_str(), ordinal.unwrap_or(0));
        let Some(index) = self.index_of(entity.name.as_str(), key) else {
            return own();
        };
        let Some(parent) = self.parent_of(entity, index) else {
            return own();
        };
        parent
    }

    /// The place of the instance this one's first functional link points at.
    fn parent_of(&self, entity: &EntityType, index: u32) -> Option<&'static fake_data::Place> {
        for (field, relation) in entity.relations() {
            if relation.cardinality != Cardinality::One {
                continue;
            }
            for target in relation.concrete_targets() {
                if target == &entity.name {
                    continue;
                }
                let Some(owner) = self.owner_key(
                    entity.name.as_str(),
                    index,
                    field.name.as_str(),
                    target.as_str(),
                ) else {
                    continue;
                };
                let ordinal = self
                    .census
                    .get(target.as_str())
                    .and_then(|census| census.slots.get(&owner))
                    .map(|slot| slot.ordinal)?;
                return Some(ValueSeed::place_for(
                    self.config.seed,
                    target.as_str(),
                    ordinal,
                ));
            }
        }
        None
    }

    /// Who owns whom for one relation.
    fn ownership(&self, child: &str, parent: &str, role: &str) -> Arc<Ownership> {
        let slot = (
            LeanString::from(child),
            LeanString::from(parent),
            LeanString::from(role),
        );
        if let Some(held) = self.ownership.read().get(&slot) {
            return Arc::clone(held);
        }
        let children = u32::try_from(self.census.get(child).map_or(0, |c| c.derived.len()))
            .unwrap_or(u32::MAX);
        let parents = u32::try_from(self.census.get(parent).map_or(0, |c| c.derived.len()))
            .unwrap_or(u32::MAX);
        let cut = if child == parent {
            Cut::Levelled(Hierarchy::of(self.config.seed, child, role, children))
        } else {
            Cut::Flat(Partition::of(
                self.config.seed,
                child,
                parent,
                role,
                children,
                parents,
            ))
        };
        let built = Arc::new(Ownership {
            cut,
            scatter: Scatter::of(self.config.seed, child, parent, role, children),
        });
        self.ownership.write().insert(slot, Arc::clone(&built));
        built
    }

    /// The membership table two collections share.
    fn membership(&self, left: &str, right: &str) -> Arc<Membership> {
        let (anchor, member) = membership_sides(left, right);
        let slot = (LeanString::from(anchor), LeanString::from(member));
        if let Some(held) = self.memberships.read().get(&slot) {
            return Arc::clone(held);
        }
        let anchors = self.census.get(anchor).map_or(0, |c| c.derived.len());
        let ordinals: Vec<u64> = self.census.get(member).map_or_else(Vec::new, |census| {
            census
                .derived
                .iter()
                .filter_map(|key| census.slots.get(key).map(|slot| slot.ordinal))
                .collect()
        });
        let built = Arc::new(Membership::of(
            self.config.seed,
            anchor,
            anchors,
            member,
            &ordinals,
        ));
        self.memberships.write().insert(slot, Arc::clone(&built));
        built
    }

    /// Whether a record has been written to, so its own fields are the answer
    /// rather than what its ordinal derives.
    fn is_written(&self, entity: &str, key: &EntityKey) -> bool {
        self.delta
            .get(entity)
            .is_some_and(|map| map.contains_key(key))
    }

    /// The base layer: derived values plus derived relation keys. Pure, so it
    /// never has to be stored.
    fn base_fields(
        &self,
        entity: &EntityType,
        key: &EntityKey,
    ) -> Option<JsonMap<String, JsonValue>> {
        let ordinal = self.ordinal_of(entity.name.as_str(), key)?;
        let seed = ValueSeed::new(self.config.seed, entity.name.as_str(), ordinal)
            .at_place(self.place_of(entity, key));
        let mut fields = values::generate_fields(&entity.fields, "", seed);
        let index = self.index_of(entity.name.as_str(), key);
        self.write_links(entity, ordinal, index, &mut fields);
        self.write_counts(entity, key, &mut fields);
        write_key_fields(entity, key, &mut fields);
        // Again now the key is the one the record is filed under, rather than
        // the one its own field happened to derive.
        values::wire(&entity.fields, &mut fields, &[]);
        Some(fields)
    }

    /// Write every to-one link an instance carries, into the field the schema
    /// said carries it.
    ///
    /// Shared by the base layer and by creation, because a record a client made
    /// has to carry the same links a seeded one does — a `POST` that answered
    /// with a null where every other instance has an object is the difference
    /// between a mock a client can develop against and one it cannot.
    fn write_links(
        &self,
        entity: &EntityType,
        ordinal: u64,
        index: Option<u32>,
        fields: &mut JsonMap<String, JsonValue>,
    ) {
        for (field, relation) in entity.relations() {
            if relation.cardinality != Cardinality::One {
                continue;
            }
            let carrier = relation.carrier.key_field(&field.name);
            match self.derived_link(entity.name.as_str(), ordinal, index, &field.name, relation) {
                Some(value) => {
                    fields.insert(carrier.to_string(), value);
                }
                // Nothing to point at — a root of a hierarchy, or a target
                // with no instances. A link with a field of its own says so,
                // and so does one the schema said may be absent. What is left
                // is a declared scalar the spec marked required, where the
                // relation was usually inferred from the field's name: nulling
                // that on the strength of a name match is worse than leaving
                // the value its own type generated, and `world explain` reports
                // the hole either way.
                None if field.nullable
                    || relation.carrier.is_inline_key(&field.name)
                    || matches!(relation.carrier, Carrier::Embedded | Carrier::Connection(_)) =>
                {
                    fields.insert(carrier.to_string(), JsonValue::Null);
                }
                None => {}
            }
        }
    }

    /// Read the links a write states, wherever the caller put them.
    ///
    /// A client names a link the way its own schema does — `{"author": "<id>"}`,
    /// `{"author": {"id": "<id>"}}`, `{"authorId": "<id>"}` or the carrier field
    /// outright — and all four mean the same thing. Landing them all in the
    /// carrier is what makes a write actually retarget the relation instead of
    /// being kept as a field nothing reads.
    fn read_links(
        &self,
        entity: &EntityType,
        mut provided: JsonMap<String, JsonValue>,
    ) -> JsonMap<String, JsonValue> {
        // Nothing was stated, so there is nothing to read. Worth the check:
        // a bare create is the common one, and walking the relations to build
        // the names a caller *might* have used is pure waste when it sent none.
        if provided.is_empty() {
            return provided;
        }

        for (field, relation) in entity.relations() {
            if relation.cardinality != Cardinality::One {
                continue;
            }
            let carrier = relation.carrier.key_field(&field.name).clone();
            // Already a usable key. An *object* sitting there is not one: a
            // caller who sent `{"author": {"id": …}}` named the link, and
            // keeping the object would store a field nothing resolves.
            if provided
                .get(carrier.as_str())
                .is_some_and(|value| values::key_text(value).is_some())
            {
                continue;
            }

            let Some(target) = self.graph.get(relation.target.as_str()) else {
                continue;
            };
            let target_key = target
                .key
                .as_single()
                .cloned()
                .unwrap_or_else(|| LeanString::from("id"));

            // The link's own field, then the spellings an input object uses
            // for it. The aliases are only spelled out when the caller did not
            // use the field's own name, so the common write allocates nothing.
            let mut stated = provided
                .get(field.name.as_str())
                .and_then(|value| link_key_in(value, target_key.as_str()))
                .map(|key| (field.name.to_string(), key));

            if stated.is_none() {
                for alias in [format!("{}Id", field.name), format!("{}_id", field.name)] {
                    // An alias is only consumed when the entity has no field of
                    // that name, so a declared `user_id` is never mistaken for
                    // one.
                    if entity.field(&alias).is_some() {
                        continue;
                    }
                    if let Some(key) = provided
                        .get(&alias)
                        .and_then(|value| link_key_in(value, target_key.as_str()))
                    {
                        stated = Some((alias, key));
                        break;
                    }
                }
            }

            let Some((source, key)) = stated else {
                continue;
            };
            if source != carrier {
                provided.remove(&source);
            }
            provided.insert(carrier.to_string(), key_value_json(target, &key));
        }
        provided
    }

    /// The key a to-one link derives to for one instance, as the target's
    /// declared key kind.
    fn derived_link(
        &self,
        entity: &str,
        ordinal: u64,
        index: Option<u32>,
        field: &LeanString,
        relation: &Relation,
    ) -> Option<JsonValue> {
        let target = self.chosen_member(entity, ordinal, field.as_str(), relation)?;
        let target_type = self.graph.get(target.as_str())?;
        let key = self.owner_key(entity, index?, field.as_str(), target.as_str())?;
        Some(key_value_json(target_type, &key.to_string()))
    }

    /// How many children a parent has, without building any of them.
    ///
    /// The derived answer is the width of the partition's range. Writes move
    /// the edges: a child pointed somewhere else leaves, one pointed here
    /// arrives, and a removed one is gone — all read straight off the delta,
    /// so a count never materialises a record and can never recurse back into
    /// the record it is being written into.
    fn child_count(
        &self,
        entity: &str,
        key: &EntityKey,
        field: &FieldDef,
        relation: &Relation,
    ) -> usize {
        let Some(parent_index) = self.index_of(entity, key) else {
            return 0;
        };
        let mut total: i64 = 0;

        for member in relation.concrete_targets() {
            let Some(target) = self.graph.get(member.as_str()) else {
                continue;
            };

            // The same question `relation_children` asks, so the count and the
            // collection cannot land on different mechanisms.
            if is_membership(target, entity) {
                total += i64::try_from(self.membership_count(entity, key, member.as_str()))
                    .unwrap_or(i64::MAX);
                continue;
            }

            let back = reciprocal_link(target, entity);
            let role = back.map_or_else(String::new, |(field, _)| field.name.to_string());
            let carrier =
                back.map(|(field, relation)| relation.carrier.key_field(&field.name).clone());

            let ownership = self.ownership(member.as_str(), entity, &role);
            total += i64::from(ownership.child_span(parent_index));

            for (child_key, stated) in self.stated_owners(member.as_str(), carrier.as_ref()) {
                let derived_here = self
                    .census
                    .get(member.as_str())
                    .and_then(|census| census.slots.get(&child_key))
                    .is_some_and(|slot| ownership.holds(parent_index, slot.index));
                let stated_here = stated
                    .as_ref()
                    .is_some_and(|stated| self.entity_key_of(entity, stated) == *key);
                match (derived_here, stated_here) {
                    (true, false) => total -= 1,
                    (false, true) => total += 1,
                    _ => {}
                }
            }
            let _ = field;
        }
        usize::try_from(total.max(0)).unwrap_or(0)
    }

    /// What every written record of an entity says its owner is.
    ///
    /// Read from the delta rather than through `get`, so nothing is
    /// materialised. A tombstone reports no owner, which is what removes it
    /// from whichever collection it was in — and so does a relation with no
    /// carrier to read, where a written record has left the derived collection
    /// with nothing to say where it went.
    fn stated_owners(
        &self,
        entity: &str,
        carrier: Option<&LeanString>,
    ) -> Vec<(EntityKey, Option<String>)> {
        self.delta.get(entity).map_or_default(|map| {
            map.iter()
                .map(|entry| {
                    let stated = match entry.value() {
                        Delta::Created(fields)
                        | Delta::Patched(fields)
                        | Delta::Replaced(fields) => carrier
                            .and_then(|carrier| fields.get(carrier.as_str()))
                            .and_then(values::key_text),
                        Delta::Tombstone => None,
                    };
                    (entry.key().clone(), stated)
                })
                .collect()
        })
    }

    /// Write the fields that count a relation rather than holding one.
    ///
    /// `item_count` beside an `items` link is a thing real payloads carry and
    /// clients assert on, and a generated number that disagrees with the list
    /// endpoint is worse than no field at all.
    fn write_counts(
        &self,
        entity: &EntityType,
        key: &EntityKey,
        fields: &mut JsonMap<String, JsonValue>,
    ) {
        for field in &entity.fields {
            if field.relation().is_some() {
                continue;
            }
            let Some((counted, relation)) = counted_relation(entity, field.name.as_str()) else {
                continue;
            };
            let total = self.child_count(entity.name.as_str(), key, counted, relation);
            fields.insert(field.name.to_string(), JsonValue::from(total));
        }
    }

    /// The parent a child position belongs to, as that parent's key.
    ///
    /// The same partition both directions read, which is what makes them agree:
    /// `user.posts` is the range this function maps back into.
    fn owner_key(
        &self,
        child: &str,
        child_index: u32,
        role: &str,
        parent: &str,
    ) -> Option<EntityKey> {
        let ownership = self.ownership(child, parent, role);
        let owner = ownership.owner_of(child_index)?;
        self.census
            .get(parent)?
            .derived
            .get(usize::try_from(owner).ok()?)
            .cloned()
    }
}

/// How many instances an entity at a given depth gets.
fn fanned_out(depth: u32) -> usize {
    DEFAULT_SEED_COUNT
        .saturating_mul(FANOUT.saturating_pow(depth))
        .min(MAX_SEED_COUNT)
}

/// A count with the world's scale applied, never rounded away to nothing.
///
/// Zero is the exception, because it was asked for rather than arrived at: a
/// world that starts empty and fills up through the API is a thing a caller
/// wants, and the clamp below exists to stop a scale factor rounding a real
/// count away, not to overrule that.
fn scaled(count: usize, scale: f64) -> usize {
    if count == 0 {
        return 0;
    }
    if !scale.is_finite() || scale <= 0.0 {
        return count;
    }
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a census size, clamped below by one and above by the cap"
    )]
    let wanted = (count as f64 * scale).round() as usize;
    wanted.clamp(1, MAX_SEED_COUNT.max(count))
}

/// How far each entity sits below the top of the graph.
///
/// Read off the seed order, which is already the order that puts a link's
/// target before the entity holding it — so one forward pass answers it, with
/// no recursion to overflow on a long chain. An edge that had to be cut to
/// break a cycle contributes nothing, which is the same thing the seeding
/// itself does with it. A self-link is skipped: a hierarchy is one entity, and
/// its depth is levels within itself rather than a step down the graph.
fn fanout_depths(graph: &EntityGraph, order: &[LeanString]) -> FxHashMap<LeanString, u32> {
    let mut depths: FxHashMap<LeanString, u32> = FxHashMap::default();
    for name in order {
        let Some(entity) = graph.get(name.as_str()) else {
            continue;
        };
        let depth = entity
            .relations()
            .filter(|(_, relation)| relation.cardinality == Cardinality::One)
            .flat_map(|(_, relation)| relation.concrete_targets().to_vec())
            .filter(|target| target != name)
            .filter_map(|target| depths.get(&target).copied())
            .map(|above| above.saturating_add(1))
            .max()
            .unwrap_or(0);
        depths.insert(name.clone(), depth);
    }
    depths
}

/// Derive `count` keys for an entity, stepping over any a created record
/// already owns.
///
/// Skipping shifts the ordinal a slot derives from, which is why an instance's
/// ordinal is recorded rather than assumed to equal its position — everything
/// that pairs two instances compares keys, so a gap in the ordinals costs
/// nothing.
fn build_census(
    seed: u64,
    entity: &EntityType,
    count: usize,
    reserved: Option<&Vec<EntityKey>>,
) -> Census {
    let scalars = key_scalars(entity);
    let mut derived = Vec::with_capacity(count);
    let mut slots: FxHashMap<EntityKey, Slot> = FxHashMap::default();

    // With nothing reserved there is nothing to step over, and distinct
    // ordinals derive distinct keys — so the ordinary case pays none of the
    // probing, which is a hash of every key at load.
    let Some(reserved) = reserved else {
        // A key of one part is what almost every entity has, and this loop runs
        // once per instance of every entity in the world: the part is resolved
        // before it rather than per key.
        if let [(field, scalar)] = scalars.as_slice() {
            let field = field.as_deref();
            for ordinal in 0..count as u64 {
                let key = EntityKey::single(values::derive_key_value(
                    seed,
                    entity.name.as_str(),
                    field,
                    scalar,
                    ordinal,
                    Arrival::seeded(seed, entity.name.as_str(), ordinal),
                ));
                slots.insert(key.clone(), slot_at(ordinal, derived.len()));
                derived.push(key);
            }
        } else {
            for ordinal in 0..count as u64 {
                let arrival = Arrival::seeded(seed, entity.name.as_str(), ordinal);
                let key = derive_key(seed, entity.name.as_str(), &scalars, ordinal, arrival);
                slots.insert(key.clone(), slot_at(ordinal, derived.len()));
                derived.push(key);
            }
        }
        return Census { derived, slots };
    };

    let mut ordinal = 0_u64;
    while derived.len() < count {
        let arrival = Arrival::seeded(seed, entity.name.as_str(), ordinal);
        let key = derive_key(seed, entity.name.as_str(), &scalars, ordinal, arrival);
        if !reserved.contains(&key) {
            slots.insert(key.clone(), slot_at(ordinal, derived.len()));
            derived.push(key);
        }
        let Some(next) = ordinal.checked_add(1) else {
            break;
        };
        ordinal = next;
    }

    Census { derived, slots }
}

fn slot_at(ordinal: u64, index: usize) -> Slot {
    Slot {
        ordinal,
        index: u32::try_from(index).unwrap_or(u32::MAX),
    }
}

/// The scalar describing an entity's key field, so keys look like what the
/// spec said they are (a uuid, an integer, an opaque string).
fn key_scalar(entity: &EntityType) -> Scalar {
    entity.key.as_single().map_or_else(
        || Scalar::new(ScalarKind::Id),
        |name| field_scalar(entity, name),
    )
}

/// One scalar per part of an entity's key, each with the field naming it.
///
/// A single-part key carries no field name: it is derived from the entity, the
/// way it always has been, and naming it would change every key in every world
/// that already exists.
fn key_scalars(entity: &EntityType) -> Vec<(Option<LeanString>, Scalar)> {
    if entity.key.is_empty() {
        return vec![(None, Scalar::new(ScalarKind::Id))];
    }
    let composite = entity.key.len() > 1;
    entity
        .key
        .iter()
        .map(|part| {
            let field = composite.then(|| part.field.clone());
            (field, field_scalar(entity, part.field.as_str()))
        })
        .collect()
}

/// A whole key for one instance: every part, each derived as its own field.
fn derive_key(
    seed: u64,
    entity: &str,
    scalars: &[(Option<LeanString>, Scalar)],
    ordinal: u64,
    arrival: Arrival,
) -> EntityKey {
    EntityKey::from_parts(scalars.iter().map(|(field, scalar)| {
        values::derive_key_value(seed, entity, field.as_deref(), scalar, ordinal, arrival)
    }))
}

/// Refuse a write the field's own machine does not allow.
///
/// A delivered order cannot return to draft. A service that let it would be
/// broken, so the mock answers the way the real one does rather than storing
/// the contradiction — which is the whole point of declaring the states at all.
/// Which moves are legal is the machine's question, not the store's: an ordered
/// machine refuses whatever goes back, a drawn one refuses whatever it does not
/// name.
fn refuse_undeclared_states(
    entity: &EntityType,
    held: &JsonMap<String, JsonValue>,
    provided: &JsonMap<String, JsonValue>,
) -> crate::Result<()> {
    for field in &entity.fields {
        let ValueSpec::Lifecycle(machine) = &field.value else {
            continue;
        };
        let Some(wanted) = provided
            .get(field.name.as_str())
            .and_then(JsonValue::as_str)
        else {
            continue;
        };
        let was = held.get(field.name.as_str()).and_then(JsonValue::as_str);
        let refusal = match machine.allows(was, wanted) {
            Move::Allowed => continue,
            Move::NoSuchState => format!("`{}` has no state `{wanted}`", field.name),
            Move::Backward => format!(
                "`{}` cannot move from `{}` back to `{wanted}`",
                field.name,
                was.unwrap_or_default()
            ),
            Move::Undeclared => format!(
                "`{}` declares no move from `{}` to `{wanted}`",
                field.name,
                was.unwrap_or_default()
            ),
        };
        return Err(crate::FerrimockError::Conflict(refusal));
    }
    Ok(())
}

/// The scalar describing one named field, defaulting to an opaque identifier.
fn field_scalar(entity: &EntityType, field: &str) -> Scalar {
    entity
        .field(field)
        .and_then(|field| match &field.value {
            ValueSpec::Scalar(scalar) => Some(scalar.clone()),
            _ => None,
        })
        .unwrap_or_else(|| Scalar::new(ScalarKind::Id))
}

/// An entity's key, rendered as the kind its schema declared.
///
/// Only meaningful for a single-part key: a link to a composite-keyed entity
/// has no one field to write, so the text is kept as it stands.
fn key_value_json(entity: &EntityType, value: &str) -> JsonValue {
    if entity.key.len() > 1 {
        return JsonValue::String(value.to_string());
    }
    values::key_json(&key_scalar(entity).kind, value)
}

/// The anchor instances one member belongs to.
///
/// Which anchors one member holds.
///
/// Keyed by the lexicographically smaller entity name so the answer does not
/// depend on which side is asking, which is what keeps the two directions of a
/// many-to-many agreeing.
///
/// The degree is drawn rather than fixed. `1 + (base % 2)` gave every member
/// exactly one or two anchors, fifty-fifty — a histogram with two bars, no
/// member in nothing, and no member in many. And the anchors are drawn by
/// *preference* rather than uniformly, so some collections are popular and
/// most are not, which is what makes the other side of the relation
/// heavy-tailed too: inverting a uniform attachment gives every anchor the
/// same expected size.
fn membership_of(
    seed: u64,
    anchor: &str,
    preference: &Preference,
    member: &str,
    member_ordinal: u64,
) -> Vec<u64> {
    /// How many anchors a member holds on average.
    const TYPICAL_DEGREE: f64 = 1.6;
    /// Where a long tail stops being a tail.
    const MOST: usize = 24;

    if preference.members() == 0 {
        return Vec::new();
    }
    let stream = format!("{member}<->{anchor}");
    let base = rng::derive_seed(seed, &stream, member_ordinal);
    let drawn = distribution::Spread::Geometric {
        mean: TYPICAL_DEGREE,
    }
    .draw(base);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a degree, clamped to the anchors that exist"
    )]
    let degree = (drawn.max(0.0) as usize)
        .min(MOST)
        .min(preference.members());

    (0..degree as u64)
        .map(|i| {
            let word =
                rng::derive_seed(seed, &stream, member_ordinal.wrapping_add(i * 0x9E37_79B9));
            preference.pick(word) as u64
        })
        .collect()
}

/// Whether a to-many onto `target` is a membership rather than an ownership.
///
/// Both ends being collections leaves no owner to derive from. A to-many
/// pointing back does not settle that on its own — a folder's `children` is
/// itself a to-many at `Folder`, and an unrelated `liked_by` is one at `User` —
/// so it is the absence of a functional carrier that decides. Everything
/// reading the relation has to ask this same question or the readers answer
/// from different mechanisms.
pub(crate) fn is_membership(target: &EntityType, entity: &str) -> bool {
    reciprocal_link(target, entity).is_none()
        && target.relations().any(|(_, relation)| {
            relation.cardinality == Cardinality::Many
                && relation.concrete_targets().iter().any(|t| t == entity)
        })
}

/// The to-many relation a `*_count` field is counting, if it is counting one.
///
/// Matched on the name with the suffix removed: `item_count` counts `items`,
/// `commentCount` counts `comments`. A field whose stem names nothing is an
/// ordinary number.
pub(crate) fn counted_relation<'a>(
    entity: &'a EntityType,
    field: &str,
) -> Option<(&'a FieldDef, &'a Relation)> {
    // Cheap first: this is asked of every field of every record that is read,
    // and almost none of them are counting anything. Only a name that actually
    // ends in `count` is worth normalising.
    let tail = field.len().checked_sub(5).filter(|at| *at > 0);
    if !tail
        .and_then(|at| field.get(at..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case("count"))
    {
        return None;
    }
    let lowered = field.to_ascii_lowercase().replace(['_', '-'], "");
    let stem = lowered.strip_suffix("count")?;
    if stem.is_empty() {
        return None;
    }
    entity.relations().find(|(candidate, relation)| {
        if relation.cardinality != Cardinality::Many {
            return false;
        }
        let name = candidate.name.to_ascii_lowercase().replace(['_', '-'], "");
        name == stem || singular(&name) == singular(stem)
    })
}

/// A crude singular, only ever compared against another crude singular.
fn singular(name: &str) -> String {
    name.strip_suffix('s').unwrap_or(name).to_string()
}

/// The field on `entity` that links back to `target`, naming the relation so
/// both directions derive the same pairing, and carrying it so the field
/// actually holding the key can be read.
fn reciprocal_link<'a>(
    entity: &'a EntityType,
    target: &str,
) -> Option<(&'a FieldDef, &'a Relation)> {
    entity
        .relations()
        .find(|(_, relation)| relation.target == target && relation.cardinality == Cardinality::One)
}

/// The keys of the records an entity is given.
fn given_keys(entity: &EntityType, records: &Records) -> Vec<EntityKey> {
    let mut seen = FxHashSet::default();
    records
        .get(entity.name.as_str())
        .into_iter()
        .flatten()
        .filter_map(|record| key_from_values(entity, record))
        .filter(|key| seen.insert(key.clone()))
        .collect()
}

fn key_from_values(entity: &EntityType, values: &JsonMap<String, JsonValue>) -> Option<EntityKey> {
    let mut parts = Vec::with_capacity(entity.key.len());
    for part in entity.key.iter() {
        let value = values.get(part.field.as_str())?;
        parts.push(LeanString::from(json_to_key_part(value)?));
    }
    (!parts.is_empty()).then(|| EntityKey::from_parts(parts))
}

fn json_to_key_part(value: &JsonValue) -> Option<String> {
    values::key_text(value)
}

/// The key a written value states, whether it is the key itself or an object
/// carrying it.
fn link_key_in(value: &JsonValue, key_field: &str) -> Option<String> {
    match value {
        JsonValue::Object(object) => object.get(key_field).and_then(values::key_text),
        other => values::key_text(other),
    }
}

/// Keep the key fields in the payload agreeing with the key the record is
/// filed under; a record whose `id` disagrees with its own address is the
/// fastest way to lose a client's trust.
fn write_key_fields(entity: &EntityType, key: &EntityKey, fields: &mut JsonMap<String, JsonValue>) {
    for (part, value) in entity.key.iter().zip(key.parts()) {
        let kind = entity
            .field(part.field.as_str())
            .and_then(|field| match &field.value {
                ValueSpec::Scalar(scalar) => Some(&scalar.kind),
                _ => None,
            })
            .unwrap_or(&ScalarKind::Id);
        fields.insert(
            part.field.to_string(),
            values::key_json(kind, value.as_str()),
        );
    }
}

fn matches(record: &Record, predicate: &Predicate) -> bool {
    let Some(actual) = lookup(&record.fields, &predicate.field) else {
        return matches!(predicate.op, PredicateOp::Ne);
    };
    match predicate.op {
        PredicateOp::Eq => actual == &predicate.value,
        PredicateOp::Ne => actual != &predicate.value,
        PredicateOp::In => predicate
            .value
            .as_array()
            .is_some_and(|options| options.contains(actual)),
        PredicateOp::Contains => match (actual, &predicate.value) {
            (JsonValue::String(haystack), JsonValue::String(needle)) => haystack.contains(needle),
            (JsonValue::Array(items), needle) => items.contains(needle),
            _ => false,
        },
        PredicateOp::Gt | PredicateOp::Gte | PredicateOp::Lt | PredicateOp::Lte => {
            match compare(actual, &predicate.value) {
                Some(ordering) => match predicate.op {
                    PredicateOp::Gt => ordering.is_gt(),
                    PredicateOp::Gte => ordering.is_ge(),
                    PredicateOp::Lt => ordering.is_lt(),
                    _ => ordering.is_le(),
                },
                None => false,
            }
        }
    }
}

/// Dotted lookup, so a filter can reach into an embedded value.
fn lookup<'a>(fields: &'a JsonMap<String, JsonValue>, path: &str) -> Option<&'a JsonValue> {
    let mut current = fields.get(path.split('.').next()?)?;
    for segment in path.split('.').skip(1) {
        current = current.as_object()?.get(segment)?;
    }
    Some(current)
}

fn compare(a: &JsonValue, b: &JsonValue) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (JsonValue::Number(x), JsonValue::Number(y)) => x.as_f64()?.partial_cmp(&y.as_f64()?),
        (JsonValue::String(x), JsonValue::String(y)) => Some(x.cmp(y)),
        (JsonValue::Bool(x), JsonValue::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

fn sort_records(records: &mut [Record], keys: &[SortKey]) {
    if keys.is_empty() {
        return;
    }
    records.sort_by(|a, b| {
        for key in keys {
            let left = lookup(&a.fields, &key.field);
            let right = lookup(&b.fields, &key.field);
            let ordering = match (left, right) {
                (Some(l), Some(r)) => compare(l, r).unwrap_or(std::cmp::Ordering::Equal),
                (Some(_), None) => std::cmp::Ordering::Greater,
                (None, Some(_)) => std::cmp::Ordering::Less,
                (None, None) => std::cmp::Ordering::Equal,
            };
            let ordering = if key.descending {
                ordering.reverse()
            } else {
                ordering
            };
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }
        }
        // Ties break on the key, so a page boundary never depends on sort
        // stability across two runs.
        a.key.cmp(&b.key)
    });
}

/// Cursors are the record's key: stable for a given world, and meaningful
/// across a re-sort in a way an index would not be.
fn cursor_of(record: &Record) -> Cursor {
    Cursor::new(record.key.to_string())
}

fn paginate(records: &[Record], page: &Page) -> PageResult {
    let total = records.len();
    let (start, end) = match page {
        Page::All => (0, total),
        Page::Offset { skip, take } => {
            let start = (*skip).min(total);
            (start, start.saturating_add(*take).min(total))
        }
        Page::After { cursor, first } => {
            let start = cursor
                .as_ref()
                .and_then(|c| position_of(records, c).map(|i| i + 1))
                .unwrap_or(0)
                .min(total);
            (start, start.saturating_add(*first).min(total))
        }
        Page::Before { cursor, last } => {
            let end = cursor
                .as_ref()
                .and_then(|c| position_of(records, c))
                .unwrap_or(total)
                .min(total);
            (end.saturating_sub(*last), end)
        }
    };

    let slice = records.get(start..end).unwrap_or_default().to_vec();
    PageResult {
        has_previous: start > 0,
        has_next: end < total,
        start_cursor: slice.first().map(cursor_of),
        end_cursor: slice.last().map(cursor_of),
        records: slice,
        total,
    }
}

/// Where a cursor sits among keys — the key-level twin of [`position_of`],
/// which needs materialised records to ask the same question.
fn key_position(keys: &[EntityKey], cursor: &Cursor) -> Option<usize> {
    keys.iter()
        .position(|key| key.to_string() == cursor.as_str())
}

fn position_of(records: &[Record], cursor: &Cursor) -> Option<usize> {
    records
        .iter()
        .position(|record| record.key.to_string() == cursor.as_str())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod wave3_store_tests {
    use super::*;
    use crate::core::world::model::{
        Carrier, CompositeKey, Confidence, EntityType, FieldDef, Provenance, Relation, Rule,
        Scalar, ScalarKind,
    };

    fn make_blog_store(users: usize, posts: usize, cascade: bool) -> EntityStore {
        let mut graph = EntityGraph::new();
        let id_field =
            |name: &str| FieldDef::new(name, ValueSpec::Scalar(Scalar::new(ScalarKind::Id)), false);
        let str_field = |name: &str| {
            FieldDef::new(
                name,
                ValueSpec::Scalar(Scalar::new(ScalarKind::String)),
                false,
            )
        };

        let user = EntityType::new(
            "User",
            CompositeKey::single("id"),
            Provenance::new(Rule::GraphQLSchema, "User"),
        )
        .with_field(id_field("id"))
        .with_field(str_field("name"))
        .with_field(FieldDef::new(
            "posts",
            ValueSpec::List(Box::new(ValueSpec::Relation(Box::new(Relation::new(
                "Post",
                Cardinality::Many,
                Carrier::Embedded,
                Confidence::STRUCTURAL,
                Provenance::new(Rule::GraphQLSchema, "posts"),
            ))))),
            true,
        ));

        let post = EntityType::new(
            "Post",
            CompositeKey::single("id"),
            Provenance::new(Rule::GraphQLSchema, "Post"),
        )
        .with_field(id_field("id"))
        .with_field(str_field("title"))
        .with_field(FieldDef::new(
            "author",
            ValueSpec::Relation(Box::new(Relation::new(
                "User",
                Cardinality::One,
                Carrier::Embedded,
                Confidence::STRUCTURAL,
                Provenance::new(Rule::GraphQLSchema, "author"),
            ))),
            true,
        ));

        graph.insert(user);
        graph.insert(post);

        let mut cfg = StoreConfig::seeded(42)
            .with_count("User", users)
            .with_count("Post", posts);
        cfg.cascade_delete = cascade;
        EntityStore::new(Arc::new(graph), cfg)
    }

    #[test]
    fn subscribe_receives_created_updated_and_deleted_events() {
        let store = make_blog_store(3, 12, true);
        let mut rx = store.subscribe();

        // Create
        let Written::Created(created) = store
            .apply(
                "User",
                Mutation::Insert {
                    values: serde_json::json!({ "name": "Grace" }),
                },
            )
            .unwrap()
        else {
            panic!("expected Created");
        };
        let ev1 = rx.try_recv().unwrap();
        assert_eq!(
            ev1,
            EntityChange::Created {
                entity: LeanString::from("User"),
                key: created.key.clone(),
                record: created.clone(),
            }
        );

        // Update (Patch)
        let Written::Updated(updated) = store
            .apply(
                "User",
                Mutation::Patch {
                    key: created.key.clone(),
                    values: serde_json::json!({ "name": "Grace Hopper" }),
                },
            )
            .unwrap()
        else {
            panic!("expected Updated");
        };
        let ev2 = rx.try_recv().unwrap();
        assert_eq!(
            ev2,
            EntityChange::Updated {
                entity: LeanString::from("User"),
                key: created.key.clone(),
                record: updated,
            }
        );

        // Create a Post pointing at the created User, then cascade-delete the User
        let Written::Created(child_post) = store
            .apply(
                "Post",
                Mutation::Insert {
                    values: serde_json::json!({
                        "title": "Compilers",
                        "author": created.key.to_string(),
                    }),
                },
            )
            .unwrap()
        else {
            panic!("expected Created post");
        };
        let _ = rx.try_recv().unwrap(); // Created Post

        store
            .apply(
                "User",
                Mutation::Remove {
                    key: created.key.clone(),
                },
            )
            .unwrap();

        let mut deleted = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EntityChange::Deleted { entity, key } = ev {
                deleted.push((entity, key));
            }
        }
        assert!(deleted.contains(&(LeanString::from("Post"), child_post.key)));
        assert!(deleted.contains(&(LeanString::from("User"), created.key)));
    }

    #[test]
    fn dependents_of_handles_retargeted_created_and_tombstoned_links() {
        let store = make_blog_store(4, 20, true);
        let users = store.keys("User");
        let u0 = users[0].clone();
        let u1 = users[1].clone();

        // Find a derived post belonging to u0 and retarget it to u1
        let u0_posts = store
            .related("User", &u0, "posts", &Selection::new())
            .unwrap()
            .records;
        let moved_key = u0_posts[0].key.clone();
        store
            .apply(
                "Post",
                Mutation::Patch {
                    key: moved_key.clone(),
                    values: serde_json::json!({ "author": u1.to_string() }),
                },
            )
            .unwrap();

        // Create a new post pointing at u0
        let Written::Created(new_post) = store
            .apply(
                "Post",
                Mutation::Insert {
                    values: serde_json::json!({
                        "title": "Fresh",
                        "author": u0.to_string(),
                    }),
                },
            )
            .unwrap()
        else {
            panic!("expected Created");
        };

        // Delete u0: should delete new_post and remaining u0 derived posts,
        // while keeping moved_key (which now belongs to u1)!
        store.apply("User", Mutation::Remove { key: u0 }).unwrap();

        assert!(
            store.get("Post", &new_post.key).is_none(),
            "created child of deleted parent must be cascade deleted"
        );
        assert!(
            store.get("Post", &moved_key).is_some(),
            "retargeted child moved to another parent must survive"
        );
    }
}
