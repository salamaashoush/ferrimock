//! Mock collection configuration and format parsing

use super::duration::parse_duration;
use super::matcher::MatchConfig;
use super::request_transform::RequestTransformConfig;
use super::response::{Body, ResponseConfig, ResponsePatchesConfig, parse_patches_config};
use super::serve::{Actions, Behaviour, Does, OperationOptions, RouteOptions, ServeConfig};
use crate::Result;
use crate::types::MockDefinition;
use crate::written::{whole_of, written_at};
use lean_string::LeanString;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Mock collection configuration (top-level structure)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MockCollectionConfig {
    /// Collection metadata
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    #[serde(default = "default_enabled", skip_serializing_if = "is_true")]
    pub enabled: bool,

    /// Collection-level variables available in all mock templates as {{ vars.key }}
    /// These shadow global vars and are shadowed by mock-level vars
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<std::collections::HashMap<String, serde_json::Value>>")
    )]
    pub vars: Option<serde_json::Map<String, serde_json::Value>>,

    /// The entity world this collection contributes to.
    ///
    /// Declares *entities*, not routes — the way `vars` declares values rather
    /// than mocks. There is one world per process, so several collections may
    /// add schemas to it but only one may set its seed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world: Option<WorldConfig>,

    /// Machines this collection declares, by name.
    ///
    /// Beside `mocks:` and `world:` rather than inside either, because a
    /// machine is not an entity's idea: the same declaration is what a
    /// `world.states` entry names and what a route will read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machines: Option<std::collections::BTreeMap<String, MachineConfig>>,

    /// Collection-level deterministic chaos & fault-injection profile.
    /// Inherited by every mock in this collection unless overridden on the mock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chaos: Option<super::chaos::ChaosConfig>,

    /// List of mock definitions
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mocks: Vec<MockConfig>,

    /// Declarative formal invariants verified over this collection's machines,
    /// routes, and MCP interactions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invariants: Vec<super::invariants::InvariantConfig>,

    /// How each machine maps onto a real API, by machine name. Read by
    /// `ferrimock check conform`; serving mocks ignores it.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub conformance: std::collections::BTreeMap<String, super::conformance::ConformanceConfig>,
}

/// A collection's contribution to the entity world.
///
/// `world.define()` of a script takes the same.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorldConfig {
    /// Schemas to read entities from, relative to the collection file.
    ///
    /// A `.graphql` beside the collection is picked up without being listed;
    /// anything with an ordinary extension has to be named here, because a
    /// `.yaml` is a mock collection and guessing between the two by sniffing
    /// content is the kind of magic that breaks silently.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schemas: Vec<String>,

    /// Entity types of your own, for an API that no schema describes: a JSON
    /// Schema, or each field with its type, as in `User: { id: string, email: email }`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub types: std::collections::BTreeMap<String, serde_json::Value>,

    /// Which fields of `types` refer to another one, where the type cannot say so:
    /// `Order.approved_by: Customer` for a key, `Order.products: Product[]` for the
    /// records themselves. `customer_id` finds a `Customer` without being told.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub relations: std::collections::BTreeMap<String, String>,

    /// Seed for the generated world. Defaults to the process seed (`--seed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,

    /// Instances per entity when the entity does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,

    /// Multiplies whatever the default count resolves to.
    ///
    /// A schema does not say how big its world should be, and the answer is
    /// different for a unit test and for a screen someone is looking at. This
    /// is how a mount asks for a bigger one without naming every entity in it;
    /// a count stated per entity is what the caller said and is left alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,

    /// Per-entity instance counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<std::collections::HashMap<String, usize>>")
    )]
    pub counts: Option<std::collections::BTreeMap<String, usize>>,

    /// Records the world starts with, by entity: written here, or the name of
    /// a `.records.json` or `.records.yaml` file with them.
    ///
    /// They are answered as they are written. `counts` says how many records an
    /// entity has in all, with these among them; without it there are only these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<RecordsSchema>"))]
    pub records: Option<RecordsConfig>,

    /// Where to keep writes so the world outlives the process.
    ///
    /// The file holds the delta — the writes laid over the seed — not the
    /// entities, because the entities are derived and a seed already
    /// reproduces them exactly. Relative to the collection file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistence: Option<String>,

    /// Repair malformed schemas rather than refusing them.
    #[serde(default, skip_serializing_if = "is_false")]
    pub lenient: bool,

    /// What becomes of the records that refer to one that is removed.
    ///
    /// `true`, which is the default, removes them too, the way a database with
    /// `ON DELETE CASCADE` would. `false` refuses to remove what is still
    /// referred to, as an API does that enforces referential integrity.
    ///
    /// `required` takes only the records along that cannot be without it. Where
    /// a schema says that the link may be missing, the record stays and loses
    /// it, except for a `parent`: a branch goes with all that is on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cascade_delete: Option<CascadeDelete>,

    /// What a field should hold, keyed by `Entity.field` or `*.field`.
    ///
    /// A schema types a field as `String` and stops; which string it is remains
    /// a product decision. `*.field` reaches every entity that has it, and
    /// `Entity.field` beats it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<std::collections::BTreeMap<String, serde_json::Value>>")
    )]
    pub fields: Option<std::collections::BTreeMap<String, FieldOverride>>,

    /// The same, keyed by a *kind* of value rather than a place: a GraphQL
    /// custom scalar (`Money`) or an OpenAPI `format` (`date-time`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<std::collections::BTreeMap<String, serde_json::Value>>")
    )]
    pub scalars: Option<std::collections::BTreeMap<String, FieldOverride>>,

    /// Which entity a request's credential is an instance of.
    ///
    /// A root field returning one instance with no way to say which — `viewer`,
    /// `me`, `currentUser` — is the one endpoint whose whole purpose is to be
    /// different per caller, and a schema cannot say who the caller is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,

    /// What a status field means, keyed by `Entity.field`.
    ///
    /// A sequence rather than a mapping, because the order *is* the lifecycle:
    /// a record moves to a later state and never to an earlier one, and a YAML
    /// mapping does not promise to keep the order it was written in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub states: Option<std::collections::BTreeMap<String, StatesConfig>>,
}

/// What becomes of the records that refer to one that is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum CascadeDelete {
    /// All of them go too, or none may be there.
    All(bool),
    Some(CascadeWhere),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum CascadeWhere {
    /// Those whose link to it is required.
    Required,
}

/// The records of a world, or the file that has them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RecordsConfig {
    File(String),
    Inline(crate::core::world::store::Records),
}

#[cfg(feature = "schema")]
#[derive(schemars::JsonSchema)]
#[serde(untagged)]
#[expect(
    dead_code,
    reason = "says what the field looks like, and is never built"
)]
enum RecordsSchema {
    File(String),
    Inline(
        std::collections::BTreeMap<
            String,
            Vec<std::collections::BTreeMap<String, serde_json::Value>>,
        >,
    ),
}

impl RecordsConfig {
    /// The records, read from their file if they are in one.
    pub async fn read(
        &self,
        base: &std::path::Path,
    ) -> crate::Result<crate::core::world::store::Records> {
        let name = match self {
            Self::Inline(records) => return Ok(records.clone()),
            Self::File(name) => name,
        };
        let path = base.join(name);
        if !super::is_records_path(&path) {
            return Err(crate::mp_err!(
                "world.records: `{name}` has to end in one of {}, so that it is not read as mocks",
                super::RECORDS_SUFFIXES.join(", ")
            ));
        }
        let content = crate::fs::read_to_string(&path)
            .await
            .map_err(|e| crate::mp_err!("Could not read {}: {e}", path.display()))?;
        let is_json = path.extension().is_some_and(|ext| ext == "json");
        if is_json {
            serde_json::from_str(&content).map_err(|e| crate::mp_err!("{}: {e}", path.display()))
        } else {
            crate::yaml::from_str(&content).map_err(|e| crate::mp_err!("{}: {e}", path.display()))
        }
    }
}

/// What an override says a field holds.
///
/// A bare string is either a generator name (`email`) or, when it looks like
/// one, a Tera template (`"{{ fake_word() | upper }}"`). The template is the
/// escape hatch: it costs a render per value and only the fields that ask for
/// it pay, which is why the named form exists at all.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FieldOverride {
    /// `email`, or `"{{ ... }}"`.
    Named(String),
    /// A shape with parameters.
    Shaped(ShapedOverride),
}

/// The parameterised overrides.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShapedOverride {
    /// `{ int: { min: 1, max: 10 } }`
    Int(NumberRange),
    /// `{ float: { min: 1.0, max: 99.99 } }`
    Float(NumberRange),
    /// `{ one_of: [pending, shipped] }`
    OneOf(Vec<String>),
    /// `{ constant: "ADD_METADATA" }`
    Constant(serde_json::Value),
    /// `{ pattern: "^[A-Z]{3}$" }`
    Pattern(String),
}

/// Bounds on a generated number.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NumberRange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

impl WorldConfig {
    /// What the store has to know of it, with these records.
    pub fn settings(
        &self,
        records: crate::core::world::store::Records,
        directory: &std::path::Path,
        machines: Option<&std::collections::BTreeMap<String, MachineConfig>>,
    ) -> crate::Result<crate::core::WorldSettings> {
        let required = CascadeDelete::Some(CascadeWhere::Required);
        Ok(crate::core::WorldSettings {
            records,
            seed: self.seed,
            default_count: self.count,
            scale: self.scale,
            counts: self
                .counts
                .iter()
                .flatten()
                .map(|(entity, count)| (LeanString::from(entity.as_str()), *count))
                .collect(),
            cascade_delete: self
                .cascade_delete
                .map(|cascade| cascade != CascadeDelete::All(false)),
            keep_loose: self.cascade_delete.map(|cascade| cascade == required),
            viewer: self.viewer.as_deref().map(LeanString::from),
            // Relative to the collection that named it, like every other path
            // a collection carries.
            persistence: self.persistence.as_ref().map(|name| directory.join(name)),
            overrides: self.field_rules(machines)?,
        })
    }

    /// Read the `fields:` and `scalars:` blocks into rules the world applies.
    ///
    /// A name nothing answers to is an error rather than a field that quietly
    /// keeps whatever was inferred — a typo in a mapping file should be found
    /// when the file is read, not from a payload that looks almost right.
    pub fn field_rules(
        &self,
        machines: Option<&std::collections::BTreeMap<String, MachineConfig>>,
    ) -> crate::Result<crate::core::world::overrides::FieldRules> {
        use crate::core::world::overrides::{FieldRules, RuleKey};

        let mut rules = FieldRules::default();
        for (target, stated) in self.fields.iter().flatten() {
            rules.insert(parse_target(target), resolve(target, stated)?);
        }
        for (declared, stated) in self.scalars.iter().flatten() {
            rules.insert(
                RuleKey::Declared(LeanString::from(declared.as_str())),
                resolve(declared, stated)?,
            );
        }
        for name in machines.iter().flat_map(|declared| declared.keys()) {
            // An instance is addressed as `machine#key`, so a name carrying the
            // separator would make that split ambiguous.
            if name.contains('#') {
                return Err(crate::mp_err!(
                    "machine `{name}` cannot have `#` in its name: an instance is addressed as \
                     `machine#key`"
                ));
            }
        }
        for (target, stated) in self.states.iter().flatten() {
            let (states, global) = match stated {
                StatesConfig::Inline(states) => (&**states, None),
                StatesConfig::Named(name) => {
                    let declared = machines
                        .and_then(|declared| declared.get(name))
                        .ok_or_else(|| {
                            crate::mp_err!(
                                "`{target}` names the machine `{name}`, and no `machines:` block \
                                 declares one"
                            )
                        })?;
                    (&*declared.states, declared.on.as_ref())
                }
            };
            rules.insert(parse_target(target), lifecycle_of(target, states, global)?);
        }
        Ok(rules)
    }
}

/// One state, and what being in it means for everything else.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StateConfig {
    pub name: String,

    /// How much of the population sits here.
    #[serde(default = "one")]
    pub weight: f64,

    /// Fields a record in this state does not have. An order that has not
    /// shipped has no `shipped_at`, and a payload carrying one is a
    /// contradiction rather than an unlikely value.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub empty: Vec<String>,

    /// The moves out of this state, by the event that causes them.
    ///
    /// Naming any of them turns the whole machine from an ordering into a
    /// graph: `paid` reaching both `shipped` and `refunded` has no position to
    /// sort into, and an order can only ever say "not backwards". Naming none
    /// keeps the ordering, which is what every `states` block written before
    /// this meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<std::collections::BTreeMap<String, EdgeConfig>>,

    /// Moves that happen on their own, keyed by how long an instance sits here
    /// first: `{ "5s": done }`.
    ///
    /// A job that finishes after five seconds is closer to what a real one does
    /// than a job that finishes after three polls, and a poll count is what a
    /// mock is reduced to without this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<std::collections::BTreeMap<String, String>>,
}

/// Where one event leads, and what has to hold for it to.
///
/// A bare string is the target. The shaped form adds a guard, which is a
/// *name* rather than a condition: whether it holds is answered outside the
/// config, and the edge stays visible to anything counting edges either way.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum EdgeConfig {
    /// `pay: paid`
    Target(String),
    /// `pay: { target: paid, guard: has_stock }`
    Guarded {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        guard: Option<String>,
    },
}

impl EdgeConfig {
    #[must_use]
    pub fn target(&self) -> &str {
        match self {
            Self::Target(name) | Self::Guarded { target: name, .. } => name,
        }
    }

    #[must_use]
    pub fn guard(&self) -> Option<&str> {
        match self {
            Self::Target(_) => None,
            Self::Guarded { guard, .. } => guard.as_deref(),
        }
    }
}

/// A machine declared once and referred to by name.
///
/// Named because a lifecycle whose only identity was the field it hung off
/// could not be shared between two entities, and could not be reached at all
/// by anything that is not a field.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MachineConfig {
    /// In order, because a machine that names no edge *is* its order.
    pub states: States,

    /// Moves available from every state unless a state names the same event.
    ///
    /// `cancel` working from anywhere active is what nesting is usually reached
    /// for, and this buys the concision without the transition resolution and
    /// entry/exit ordering that make coverage hard to answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<std::collections::BTreeMap<String, EdgeConfig>>,

    /// Declarative Tera boolean guard expressions keyed by guard name
    /// (e.g. `has_stock: "body_json.qty <= 10"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guards: Option<std::collections::BTreeMap<String, String>>,
}

/// The machine that a mock goes by.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MachineUse {
    pub name: String,
    /// Which instance: `{{ captures.id }}`, or any text. Without it there is one
    /// for all requests, which is what a rate limiter or a circuit breaker is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The event to fire before answering. Without it nothing moves: a `GET` that
    /// advances an order would be lying about being safe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fire: Option<String>,
}

/// What a `states:` entry says: a machine's name, or the states themselves.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum StatesConfig {
    /// `Order.status: order`, naming an entry under `machines:`.
    Named(String),
    /// The states written where they are used.
    Inline(States),
}

/// The states of a machine, the first of which is where one starts.
///
/// They are a list, or only where each leads:
/// `{ open: { pay: paid }, paid: {} }`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct States(pub Vec<StateConfig>);

impl std::ops::Deref for States {
    type Target = [StateConfig];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'de> Deserialize<'de> for States {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        type Moves = std::collections::BTreeMap<String, EdgeConfig>;

        struct Reader;

        impl<'de> serde::de::Visitor<'de> for Reader {
            type Value = States;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a list of states, or the events that lead out of each: `{ open: { pay: paid }, paid: {} }`")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut list: A,
            ) -> Result<States, A::Error> {
                let mut states = Vec::new();
                while let Some(state) = list.next_element()? {
                    states.push(state);
                }
                Ok(States(states))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<States, A::Error> {
                let mut states = Vec::new();
                while let Some((name, on)) = map.next_entry::<String, Option<Moves>>()? {
                    states.push(StateConfig {
                        name,
                        weight: one(),
                        empty: Vec::new(),
                        on: on.filter(|on| !on.is_empty()),
                        after: None,
                    });
                }
                Ok(States(states))
            }
        }

        deserializer.deserialize_any(Reader)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for States {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "States".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let state = generator.subschema_for::<StateConfig>();
        let edge = generator.subschema_for::<EdgeConfig>();
        schemars::json_schema!({
            "description": "The states of a machine, the first of which is where one starts",
            "anyOf": [
                { "type": "array", "items": state },
                {
                    "type": "object",
                    "description": "Only where each leads: `{ open: { pay: paid }, paid: {} }`",
                    "additionalProperties": {
                        "type": ["object", "null"],
                        "additionalProperties": edge,
                    },
                },
            ],
        })
    }
}

/// A machine that code has written, as `machines:` has it or only its states.
///
/// # Errors
///
/// Returns an error where it is no machine.
pub fn machine_from_code(
    written: serde_json::Value,
) -> crate::Result<crate::core::machine::Machine> {
    let is_whole = written
        .get("states")
        .is_some_and(|held| held.is_array() || held.is_object());
    let declared = if is_whole {
        super::from_code(written, &[])?
    } else {
        MachineConfig {
            states: serde_json::from_value(written)?,
            on: None,
            guards: None,
        }
    };
    machine_of(&declared)
}

const fn one() -> f64 {
    1.0
}

/// `User.email`, `*.email` or a bare `email` — all three name a place.
fn parse_target(target: &str) -> crate::core::world::overrides::RuleKey {
    use crate::core::world::overrides::RuleKey;

    match target.split_once('.') {
        Some(("*", field)) => RuleKey::AnyEntity(LeanString::from(field)),
        Some((entity, field)) => RuleKey::Field {
            entity: LeanString::from(entity),
            field: LeanString::from(field),
        },
        None => RuleKey::AnyEntity(LeanString::from(target)),
    }
}

/// Build the machine a `machines:` entry describes.
///
/// The same construction a `states:` block goes through, exposed because the
/// engine installs machines for routes to read and must not grow a second
/// version of this.
pub fn machine_of(declared: &MachineConfig) -> crate::Result<crate::core::machine::Machine> {
    match lifecycle_of("machine", &declared.states, declared.on.as_ref())? {
        crate::core::world::overrides::FieldRule::Lifecycle(mut machine) => {
            if let Some(guards) = &declared.guards {
                machine = machine.with_guards(guards.iter().map(|(name, expr)| {
                    (
                        LeanString::from(name.as_str()),
                        LeanString::from(expr.as_str()),
                    )
                }));
            }
            Ok(machine)
        }
        _ => Err(crate::mp_err!("a machine is states")),
    }
}

fn lifecycle_of(
    target: &str,
    states: &[StateConfig],
    global: Option<&std::collections::BTreeMap<String, EdgeConfig>>,
) -> crate::Result<crate::core::world::overrides::FieldRule> {
    use crate::core::machine::{Edge, Machine, State, Timer};
    use crate::core::world::overrides::FieldRule;

    if states.len() < 2 {
        return Err(crate::mp_err!(
            "`{target}` is a lifecycle, so it needs at least two states"
        ));
    }
    let machine = Machine::new(
        states
            .iter()
            .map(|state| -> crate::Result<State> {
                Ok(State {
                    name: LeanString::from(state.name.as_str()),
                    weight: state.weight,
                    empty: state
                        .empty
                        .iter()
                        .map(|name| LeanString::from(name.as_str()))
                        .collect(),
                    on: state
                        .on
                        .iter()
                        .flatten()
                        .map(|(event, edge)| Edge {
                            event: LeanString::from(event.as_str()),
                            target: LeanString::from(edge.target()),
                            guard: edge.guard().map(LeanString::from),
                        })
                        .collect(),
                    after: state
                        .after
                        .iter()
                        .flatten()
                        .map(|(delay, target)| {
                            parse_duration(delay).map(|after| Timer {
                                after,
                                target: LeanString::from(target.as_str()),
                            })
                        })
                        .collect::<crate::Result<Vec<_>>>()?,
                })
            })
            .collect::<crate::Result<Vec<_>>>()?,
    )
    .with_global(
        global
            .into_iter()
            .flat_map(|declared| declared.iter())
            .map(|(event, edge)| Edge {
                event: LeanString::from(event.as_str()),
                target: LeanString::from(edge.target()),
                guard: edge.guard().map(LeanString::from),
            })
            .collect(),
    );

    // An edge to nowhere is a typo that would otherwise surface as a refused
    // write much later, blamed on the caller rather than on the declaration.
    for state in machine.states() {
        for edge in &state.on {
            if machine.get(edge.target.as_str()).is_none() {
                return Err(crate::mp_err!(
                    "`{target}` moves from `{}` to `{}` on `{}`, and has no state `{}`",
                    state.name,
                    edge.target,
                    edge.event,
                    edge.target
                ));
            }
        }
    }
    Ok(FieldRule::Lifecycle(machine))
}

fn resolve(
    target: &str,
    stated: &FieldOverride,
) -> crate::Result<crate::core::world::overrides::FieldRule> {
    use crate::core::world::overrides::{FieldRule, generator_named, generator_names};

    match stated {
        // A template is recognised by looking like one. Nothing else has to be
        // declared, and a generator name can never contain `{{`.
        FieldOverride::Named(named) if named.contains("{{") => {
            Ok(FieldRule::Template(LeanString::from(named.as_str())))
        }
        FieldOverride::Named(named) => generator_named(named).ok_or_else(|| {
            let nearest = generator_names()
                .iter()
                .map(|candidate| {
                    (
                        crate::core::levenshtein_distance(candidate, named),
                        candidate,
                    )
                })
                .filter(|(distance, _)| *distance <= 3)
                .min_by_key(|(distance, _)| *distance)
                .map(|(_, candidate)| *candidate);
            match nearest {
                Some(nearest) => crate::mp_err!(
                    "`world.fields` for `{target}`: no generator called `{named}` — did you mean \
                     `{nearest}`?"
                ),
                None => crate::mp_err!(
                    "`world.fields` for `{target}`: no generator called `{named}`. Known: {}",
                    generator_names().join(", ")
                ),
            }
        }),
        FieldOverride::Shaped(ShapedOverride::Int(range)) => Ok(FieldRule::Number {
            float: false,
            min: range.min,
            max: range.max,
        }),
        FieldOverride::Shaped(ShapedOverride::Float(range)) => Ok(FieldRule::Number {
            float: true,
            min: range.min,
            max: range.max,
        }),
        FieldOverride::Shaped(ShapedOverride::OneOf(options)) => Ok(FieldRule::OneOf(
            options
                .iter()
                .map(|o| LeanString::from(o.as_str()))
                .collect(),
        )),
        FieldOverride::Shaped(ShapedOverride::Constant(value)) => {
            Ok(FieldRule::Constant(value.clone()))
        }
        FieldOverride::Shaped(ShapedOverride::Pattern(pattern)) => {
            Ok(FieldRule::Pattern(LeanString::from(pattern.as_str())))
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

fn json_telling(
    content: &str,
    unknown: &mut Vec<String>,
) -> Result<MockCollectionConfig, serde_json::Error> {
    let mut reader = serde_json::Deserializer::from_str(content);
    let mut tell = |path: serde_ignored::Path<'_>| unknown.push(written_at(&path));
    let read = crate::yaml::read_erased(serde_ignored::Deserializer::new(&mut reader, &mut tell))?;
    reader.end()?;
    Ok(read)
}

impl MockCollectionConfig {
    /// Parse from JSON string
    pub fn from_json(content: &str) -> crate::Result<Self> {
        let mut unknown = Vec::new();
        whole(json_telling(content, &mut unknown)?, &unknown)
    }

    /// Parse from YAML string
    pub fn from_yaml(content: &str) -> crate::Result<Self> {
        let mut unknown = Vec::new();
        whole(Self::yaml_telling(content, &mut unknown)?, &unknown)
    }

    fn yaml_telling(content: &str, unknown: &mut Vec<String>) -> crate::Result<Self> {
        let tell = |path: serde_ignored::Path<'_>| unknown.push(written_at(&path));
        Ok(crate::yaml::from_str_telling(content, tell)?)
    }

    /// Parse the text of a file with this `extension`: `json`, `yaml` or `yml`.
    /// Passes over the keys that no mock file has.
    pub fn from_text(content: &str, extension: &str) -> crate::Result<Self> {
        let mut unknown = Vec::new();
        match extension {
            "json" => json_telling(content, &mut unknown)
                .map_err(|e| crate::mp_err!("JSON parse error: {e}")),
            "yaml" | "yml" => crate::yaml::from_str_telling(content, |_| {})
                .map_err(|e| crate::mp_err!("YAML parse error: {e}")),
            _ => Err(crate::mp_err!("Unsupported format: {extension}")),
        }
    }

    /// Whether a document is a mock file, and not one that lies beside them,
    /// such as a body.
    #[must_use]
    pub fn is_one(document: &serde_json::Value) -> bool {
        const OURS: [&str; 7] = [
            "mocks",
            "world",
            "machines",
            "vars",
            "chaos",
            "invariants",
            "conformance",
        ];
        OURS.iter().any(|key| document.get(key).is_some())
    }

    /// Parse from file (supports JSON, YAML, HAR, `.har.gz`, `.har.zip` based on extension)
    ///
    /// HAR files are automatically converted to static mocks with exact URL matching.
    pub async fn from_file(path: impl Into<PathBuf>) -> crate::Result<Self> {
        let mut unknown = Vec::new();
        let read = Self::from_file_telling(path, &mut unknown).await?;
        whole(read, &unknown)
    }

    /// [`Self::from_file`], which passes over a key that no mock file has and
    /// adds where it is to `unknown`, for what reports every mistake at once.
    pub async fn from_file_telling(
        path: impl Into<PathBuf>,
        unknown: &mut Vec<String>,
    ) -> crate::Result<Self> {
        let path = path.into();

        if super::is_har_path(&path) {
            #[cfg(feature = "har")]
            {
                let raw = crate::fs::read(&path).await?;
                let content = super::har_archive::extract_har_json_from_bytes(&raw, Some(&path))?;
                return Self::from_har(&content).await;
            }
            #[cfg(not(feature = "har"))]
            return Err(super::har_is_off(&path));
        }

        let content = crate::fs::read_to_string(&path).await?;
        match path.extension().and_then(|s| s.to_str()) {
            Some("json") => {
                #[cfg(feature = "har")]
                if is_har(&content) {
                    return Self::from_har(&content).await;
                }
                Ok(json_telling(&content, unknown)?)
            }
            Some("yaml" | "yml") => Self::yaml_telling(&content, unknown),
            Some(extension) => Err(crate::mp_err!("Unsupported file format: {extension}")),
            None => Err(crate::mp_err!("File has no extension")),
        }
    }

    #[cfg(feature = "har")]
    /// Parse from HAR (HTTP Archive) file content
    ///
    /// Converts HAR entries to static mocks with exact URL matching.
    /// Use consolidator afterwards for pattern detection and optimization.
    pub async fn from_har(content: &str) -> Result<Self, crate::FerrimockError> {
        let har = crate::config::har::parse_har(content)?;
        let loader = super::har::HarLoader::new();
        let mocks = loader.convert_har_to_mocks(har).await?;

        Ok(Self {
            name: Some("Mocks from HAR file".to_string()),
            description: Some(
                "Auto-converted from HAR file - all entries loaded as static mocks".to_string(),
            ),
            enabled: true,
            vars: None,
            mocks,
            world: None,
            machines: None,
            chaos: None,
            invariants: Vec::new(),
            conformance: std::collections::BTreeMap::new(),
        })
    }

    /// Convert to mock definitions
    pub async fn into_mock_definitions(self) -> crate::Result<Vec<MockDefinition>> {
        self.into_mock_definitions_with_dir(None, None).await
    }

    /// Convert to mock definitions with config directory for resolving relative file paths
    /// and optional global vars to merge with collection-level and mock-level vars.
    ///
    /// A collection carrying `serve:` needs the world those mocks serve; use
    /// [`Self::into_mock_definitions_in`] for that. Without one, a `serve:`
    /// mock is an error rather than a silently dropped route.
    pub async fn into_mock_definitions_with_dir(
        self,
        config_dir: Option<&std::path::Path>,
        global_vars: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> crate::Result<Vec<MockDefinition>> {
        self.into_mock_definitions_in(config_dir, global_vars, None)
            .await
    }

    /// [`Self::into_mock_definitions_with_dir`] against a world, so `serve:`
    /// mocks can expand into the routes that serve it.
    pub async fn into_mock_definitions_in(
        self,
        config_dir: Option<&std::path::Path>,
        global_vars: Option<&serde_json::Map<String, serde_json::Value>>,
        world: Option<&std::sync::Arc<crate::core::World>>,
    ) -> crate::Result<Vec<MockDefinition>> {
        self.into_mock_definitions_with_context(CollectionLowerContext {
            config_dir,
            global_vars,
            world,
            #[cfg(feature = "mcp")]
            mcp_sessions: None,
            template_runtime: None,
        })
        .await
    }

    /// Lower this collection into [`MockDefinition`]s with full registry context
    /// (`world`, `mcp_sessions`, `template_runtime`).
    pub async fn into_mock_definitions_with_context(
        self,
        ctx: CollectionLowerContext<'_>,
    ) -> crate::Result<Vec<MockDefinition>> {
        // Merge: global <- collection
        let collection_merged = merge_vars(ctx.global_vars, self.vars.as_ref());
        // Lower collection-level chaos once so invalid configs are caught eagerly.
        let collection_chaos = self
            .chaos
            .map(super::chaos::ChaosConfig::into_chaos_profile)
            .transpose()?;

        // Share one fallback McpSessionStore across all mocks in this collection
        // when the caller did not supply a registry-owned store.
        #[cfg(feature = "mcp")]
        let fallback_mcp_sessions: Option<std::sync::Arc<crate::mcp::McpSessionStore>> =
            if ctx.mcp_sessions.is_none() {
                Some(std::sync::Arc::new(crate::mcp::McpSessionStore::new()))
            } else {
                None
            };
        #[cfg(feature = "mcp")]
        let mcp_sessions = ctx.mcp_sessions.or(fallback_mcp_sessions.as_ref());

        let mut definitions = Vec::new();
        for mut config in self.mocks {
            // Merge: collection_merged <- mock
            let final_vars = merge_vars(collection_merged.as_ref(), config.vars.as_ref());

            // Lifted before lowering: `serve` is a mode, not a body, so the
            // ordinary response path must not see it.
            config.lower_machine_bindings()?;
            let serve = config.serve.take();
            if let Some(serve) = &serve {
                config.check_serve_is_alone(serve)?;
                config.priority = super::serve::priority_for(config.priority);
                config
                    .match_config
                    .get_or_insert_default()
                    .urls
                    .push(serve.at.clone());
            }

            let mut def = Box::pin(config.into_mock_definition_with_context(
                ctx.config_dir,
                #[cfg(feature = "mcp")]
                if serve.is_some() { None } else { mcp_sessions },
                ctx.template_runtime.clone(),
            ))
            .await?;
            def.vars.clone_from(&final_vars);
            if def.chaos.is_none()
                && let Some(ref inherited) = collection_chaos
            {
                def.chaos = Some(inherited.clone());
            }

            match serve {
                None => {
                    definitions.push(def);
                }
                Some(serve) => {
                    let chaos_for_served = def.chaos.clone();
                    for mut served in super::serve::expand_with_context(
                        def,
                        &serve,
                        ctx.world,
                        #[cfg(feature = "mcp")]
                        mcp_sessions,
                        ctx.template_runtime.as_ref(),
                    )? {
                        served.vars.clone_from(&final_vars);
                        if served.chaos.is_none() {
                            served.chaos.clone_from(&chaos_for_served);
                        }
                        definitions.push(served);
                    }
                }
            }
        }
        Ok(definitions)
    }
}

/// Optional registry-scoped context threaded into [`MockCollectionConfig::into_mock_definitions_with_context`].
#[derive(Default)]
pub struct CollectionLowerContext<'a> {
    pub config_dir: Option<&'a std::path::Path>,
    pub global_vars: Option<&'a serde_json::Map<String, serde_json::Value>>,
    pub world: Option<&'a std::sync::Arc<crate::core::World>>,
    #[cfg(feature = "mcp")]
    pub mcp_sessions: Option<&'a std::sync::Arc<crate::mcp::McpSessionStore>>,
    pub template_runtime: Option<crate::template::TemplateRuntime>,
}

/// Whether a JSON document is a recording, whatever its file is called.
#[cfg(feature = "har")]
fn is_har(content: &str) -> bool {
    #[derive(Deserialize)]
    struct Log {
        #[serde(rename = "entries")]
        _entries: Vec<serde::de::IgnoredAny>,
    }
    #[derive(Deserialize)]
    struct Har {
        #[serde(rename = "log")]
        _log: Log,
    }
    content.contains("\"entries\"") && serde_json::from_str::<Har>(content).is_ok()
}

/// `read`, unless the file says something that no mock file has.
///
/// To leave such a key out would change what a mock matches or answers, and
/// whatever writes the file again would lose it.
fn whole<T>(read: T, unknown: &[String]) -> crate::Result<T> {
    whole_of("a mock file", read, unknown)
}

/// A `key:` as a Tera expression.
///
/// `{{ captures.id }}` is what a reader writes and what every other key-ish
/// field in a mock looks like, but it cannot be nested inside a function call,
/// so the expression is lifted out of it. Anything else is a literal.
fn key_expression(key: Option<&str>) -> String {
    let Some(key) = key.map(str::trim) else {
        return "\"\"".to_string();
    };
    key.strip_prefix("{{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .map_or_else(
            || format!("\"{}\"", key.replace('"', "\\\"")),
            |expr| expr.trim().to_string(),
        )
}

/// One state's response, as the `{status, headers, body}` a structured
/// template emits.
fn fragment_of(id: &str, response: &ResponseConfig, default_status: u16) -> crate::Result<String> {
    let mut headers = response.headers.clone();
    let mut say = |name: &str, value: &str| {
        if !headers.keys().any(|held| held.eq_ignore_ascii_case(name)) {
            headers.insert(name.to_string(), value.to_string());
        }
    };
    let body = match &response.body {
        Body::Text(text) => serde_json::to_string(text)?,
        Body::Json(value) => {
            // As it is in a mock without a machine.
            say("content-type", "application/json");
            value.to_string()
        }
        // The author makes this valid JSON, as in any structured template.
        Body::Template(text) => text.clone(),
        Body::Unsaid => "{}".to_string(),
        Body::Mcp(mcp) => {
            say("x-ferrimock-mcp-response", "1");
            serde_json::to_string(mcp)?
        }
        Body::TemplateFile(_)
        | Body::File(_)
        | Body::Stream(_)
        | Body::Sse(_)
        | Body::Ws(_)
        | Body::Ai(_)
        | Body::Error(_) => {
            return Err(crate::mp_err!(
                "mock `{id}`: with a machine a response is `json`, `text`, `template` or `mcp`"
            ));
        }
    };
    let status = response.status.unwrap_or(default_status);
    let headers = serde_json::to_string(&headers)?;
    Ok(format!(
        "{{\"status\": {status}, \"headers\": {headers}, \"body\": {body}}}"
    ))
}

impl Default for MockCollectionConfig {
    /// So a caller can write the two fields they care about and leave the rest.
    ///
    /// Adding one field to this struct broke roughly thirty-five literals
    /// across two repositories, three times in one day. A struct that grows is
    /// a struct callers should not have to spell in full.
    fn default() -> Self {
        Self {
            name: None,
            description: None,
            enabled: true,
            vars: None,
            mocks: Vec::new(),
            world: None,
            machines: None,
            chaos: None,
            invariants: Vec::new(),
            conformance: std::collections::BTreeMap::new(),
        }
    }
}

fn default_enabled() -> bool {
    true
}

// These functions take references because serde's skip_serializing_if requires &T -> bool
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_true(v: &bool) -> bool {
    *v
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_priority(v: &u32) -> bool {
    *v == 100
}

/// Merge two optional variable maps. Lower-level (overlay) values shadow higher-level (base) values.
fn merge_vars(
    base: Option<&serde_json::Map<String, serde_json::Value>>,
    overlay: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    match (base, overlay) {
        (None, None) => None,
        (Some(b), None) => Some(b.clone()),
        (None, Some(o)) => Some(o.clone()),
        (Some(b), Some(o)) => {
            let mut merged = b.clone();
            for (k, v) in o {
                merged.insert(k.clone(), v.clone());
            }
            Some(merged)
        }
    }
}

/// One mock: what it is for, and what it answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "MockWritten", into = "MockWritten")]
pub struct MockConfig {
    pub id: LeanString,
    pub description: Option<String>,
    /// The higher one answers where two could.
    pub priority: u32,
    pub enabled: bool,
    /// Who it is for, where tests share a server.
    pub scope: Option<LeanString>,
    pub vars: Option<serde_json::Map<String, serde_json::Value>>,
    pub match_config: Option<MatchConfig>,
    pub request: Option<RequestTransformConfig>,
    pub response_config: Option<ResponseConfig>,
    pub patch: Option<ResponsePatchesConfig>,
    pub delay: Option<String>,
    /// The JSON that the recorded request carried, while a recording is consolidated.
    /// What answers it may repeat any of it, also what no matcher needed to pin.
    pub recorded_body: Option<std::sync::Arc<serde_json::Value>>,
    pub times: Option<u32>,
    pub chaos: Option<super::chaos::ChaosConfig>,
    pub machine: Option<MachineUse>,
    pub responses: Option<std::collections::BTreeMap<String, ResponseConfig>>,
    pub refused: Option<ResponseConfig>,
    pub serve: Option<Box<ServeConfig>>,
}

/// A mock as a file has it.
#[derive(Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "MockConfig"))]
struct MockWritten {
    /// Unique identifier
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    id: LeanString,

    /// What this mock is for
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,

    /// Priority for matching (higher = matched first)
    #[serde(
        default = "default_priority",
        skip_serializing_if = "is_default_priority"
    )]
    priority: u32,

    #[serde(default = "default_enabled", skip_serializing_if = "is_true")]
    enabled: bool,

    /// Optional scope for test isolation
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    scope: Option<LeanString>,

    /// Variables of its templates, as `{{ vars.key }}`. They win over those of the
    /// collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<std::collections::HashMap<String, serde_json::Value>>")
    )]
    vars: Option<serde_json::Map<String, serde_json::Value>>,

    /// Which requests it is for: `GET /users/:id`, or all that there is to say
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    match_config: Option<MatchConfig>,

    /// What it answers
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response: Option<ResponseConfig>,

    /// How long it takes to answer, such as `100ms` or `2s`. Without a `response`,
    /// the real server is that much slower.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delay: Option<String>,

    /// How many requests it answers. After that the next mock does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    times: Option<u32>,

    /// Faults and latency, in place of those of the collection
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chaos: Option<super::chaos::ChaosConfig>,

    /// The state machine that decides what is answered
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine: Option<MachineUse>,

    /// An answer for each state of the `machine`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    responses: Option<std::collections::BTreeMap<String, ResponseConfig>>,

    /// The answer where the machine does not allow the event. It is a `409` with
    /// the reason, where nothing is said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refused: Option<ResponseConfig>,

    /// Change the request, and send it to the real server
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<RequestTransformConfig>,

    /// Change the answer of the real server
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch: Option<ResponsePatchesConfig>,

    /// Serve the records of the world: `rest`, `graphql` or `mcp` for a schema,
    /// or the name of one of its `types`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    serve: Option<String>,

    /// With `serve`: the path or URL that it is at
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<String>,

    /// With `serve`: which schema, where the world has several
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schema: Option<String>,

    /// With `serve`: what a real server does that a schema does not say
    #[serde(default, skip_serializing_if = "is_default_behaviour")]
    behaviour: Behaviour,

    /// With `serve: mcp`: the server, its tools and its resources
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mcp: Option<Box<super::mcp::McpServeOptions>>,

    /// With `serve: uploads`: which files are taken, and what goes wrong
    #[cfg(feature = "uploads")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uploads: Option<Box<crate::storage::UploadsConfig>>,

    /// With `serve` of a type: what can be done. Everything, where nothing is said
    #[serde(default, skip_serializing_if = "Option::is_none")]
    only: Option<Vec<Does>>,

    /// With `serve` of a type: the field that a path has of a record, where that is
    /// not its key
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<String>,

    /// With `serve` of a type: the key of the one record that `at` is about, as
    /// `/me` is about one user
    #[serde(default, skip_serializing_if = "Option::is_none")]
    record: Option<serde_json::Value>,

    /// With `serve` of a type: what is done to a record besides, such as
    /// `POST /orders/7/pay` with `[pay]`
    #[serde(default, skip_serializing_if = "Actions::is_empty")]
    actions: Actions,

    /// With `serve` of a type: how a list is asked for and what is around it
    #[serde(default, skip_serializing_if = "OperationOptions::is_usual")]
    list: OperationOptions,
    #[serde(default, skip_serializing_if = "OperationOptions::is_usual")]
    get: OperationOptions,
    #[serde(default, skip_serializing_if = "OperationOptions::is_usual")]
    create: OperationOptions,
    #[serde(default, skip_serializing_if = "OperationOptions::is_usual")]
    update: OperationOptions,
    #[serde(default, skip_serializing_if = "OperationOptions::is_usual")]
    replace: OperationOptions,
    #[serde(default, skip_serializing_if = "OperationOptions::is_usual")]
    delete: OperationOptions,

    /// With `serve` of a type: how errors look, by status
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::BTreeMap<String, serde_json::Value>")
    )]
    errors: std::collections::BTreeMap<String, serde_json::Value>,
}

impl TryFrom<MockWritten> for MockConfig {
    type Error = String;

    fn try_from(written: MockWritten) -> Result<Self, String> {
        let id = written.id;
        let routes = RouteOptions {
            only: written.only,
            by: written.by,
            record: written.record,
            actions: written.actions,
            list: written.list,
            get: written.get,
            create: written.create,
            update: written.update,
            replace: written.replace,
            delete: written.delete,
            errors: written.errors,
        };
        #[cfg(feature = "uploads")]
        let has_uploads = written.uploads.is_some();
        #[cfg(not(feature = "uploads"))]
        let has_uploads = false;
        let serve = match (written.serve, written.at) {
            (Some(what), Some(at)) => Some(Box::new(ServeConfig {
                what,
                at,
                schema: written.schema,
                behaviour: written.behaviour,
                mcp: written.mcp,
                #[cfg(feature = "uploads")]
                uploads: written.uploads,
                routes,
            })),
            (Some(what), None) => {
                return Err(format!(
                    "mock `{id}`: `serve: {what}` needs to know where: add `at: /path`"
                ));
            }
            (None, None)
                if written.schema.is_none()
                    && written.behaviour == Behaviour::default()
                    && written.mcp.is_none()
                    && !has_uploads
                    && routes == RouteOptions::default() =>
            {
                None
            }
            (None, _) => {
                return Err(format!(
                    "mock `{id}`: it says how to serve something, and not what: add `serve`"
                ));
            }
        };
        Ok(Self {
            id,
            description: written.description,
            priority: written.priority,
            enabled: written.enabled,
            scope: written.scope,
            vars: written.vars,
            match_config: written.match_config,
            request: written.request,
            response_config: written.response,
            patch: written.patch,
            delay: written.delay,
            recorded_body: None,
            times: written.times,
            chaos: written.chaos,
            machine: written.machine,
            responses: written.responses,
            refused: written.refused,
            serve,
        })
    }
}

impl From<MockConfig> for MockWritten {
    fn from(mock: MockConfig) -> Self {
        let is_served = mock.serve.is_some();
        let serve = *mock.serve.unwrap_or_default();
        Self {
            id: mock.id,
            description: mock.description,
            priority: mock.priority,
            enabled: mock.enabled,
            scope: mock.scope,
            vars: mock.vars,
            match_config: mock.match_config,
            request: mock.request,
            response: mock.response_config,
            patch: mock.patch,
            delay: mock.delay,
            times: mock.times,
            chaos: mock.chaos,
            machine: mock.machine,
            responses: mock.responses,
            refused: mock.refused,
            serve: is_served.then_some(serve.what),
            at: is_served.then_some(serve.at),
            schema: serve.schema,
            behaviour: serve.behaviour,
            mcp: serve.mcp,
            #[cfg(feature = "uploads")]
            uploads: serve.uploads,
            only: serve.routes.only,
            by: serve.routes.by,
            record: serve.routes.record,
            actions: serve.routes.actions,
            list: serve.routes.list,
            get: serve.routes.get,
            create: serve.routes.create,
            update: serve.routes.update,
            replace: serve.routes.replace,
            delete: serve.routes.delete,
            errors: serve.routes.errors,
        }
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for MockConfig {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "MockConfig".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        MockWritten::json_schema(generator)
    }
}

/// Left out when writing, so that `validate: off` is not.
fn is_default_behaviour(behaviour: &Behaviour) -> bool {
    *behaviour == Behaviour::default()
}

/// Written out rather than derived so a constructed mock and a deserialized
/// one start from the same place: `derive(Default)` would give `priority: 0`
/// and `enabled: false`, contradicting the serde defaults above.
impl Default for MockConfig {
    fn default() -> Self {
        Self {
            id: LeanString::default(),
            description: None,
            priority: default_priority(),
            enabled: default_enabled(),
            scope: None,
            vars: None,
            match_config: None,
            request: None,
            response_config: None,
            patch: None,
            delay: None,
            recorded_body: None,
            times: None,
            chaos: None,
            machine: None,
            responses: None,
            refused: None,
            serve: None,
        }
    }
}

impl MockConfig {
    /// Lower `machine` and `responses` into the structured template they mean.
    ///
    /// Sugar, deliberately. `machine_state` and `machine_fire` already work and
    /// a structured template already chooses its own status, so this adds no
    /// runtime concept and nothing new can fail at request time. What it adds
    /// is that the states are data a reader can see rather than a branch they
    /// have to execute.
    fn lower_machine_bindings(&mut self) -> crate::Result<()> {
        use std::fmt::Write as _;

        let Some(machine) = self.machine.take() else {
            let said = [
                ("responses", self.responses.is_some()),
                ("refused", self.refused.is_some()),
            ];
            return match said.iter().find(|(_, is_said)| *is_said) {
                Some((name, _)) => Err(crate::mp_err!(
                    "mock `{}`: `{name}` is about a state machine: say which with `machine: {{ name }}`",
                    self.id
                )),
                None => Ok(()),
            };
        };
        if self.responses.is_some() && self.response_config.is_some() {
            return Err(crate::mp_err!(
                "mock `{}`: it has `responses` for the states, so `response` is never used",
                self.id
            ));
        }
        if self.responses.is_none() && machine.fire.is_none() {
            return Err(crate::mp_err!(
                "mock `{}`: the machine changes nothing here: add `responses` for its states, or an \
                 event to `fire`",
                self.id
            ));
        }
        if self.refused.is_some() && machine.fire.is_none() {
            return Err(crate::mp_err!(
                "mock `{}`: `refused` answers for an event, and none is fired",
                self.id
            ));
        }

        let mut success_body = String::new();
        if let Some(responses) = self.responses.take() {
            let _ = writeln!(
                success_body,
                "{{%- set _at = machine_state(machine=\"{}\", key={}) -%}}",
                machine.name.replace('\\', "\\\\").replace('"', "\\\""),
                key_expression(machine.key.as_deref())
            );
            let mut first = true;
            for (at, response) in &responses {
                success_body.push_str(if first { "{%- if " } else { "{%- elif " });
                first = false;
                let escaped_at = at.replace('\\', "\\\\").replace('"', "\\\"");
                let _ = writeln!(success_body, "_at == \"{escaped_at}\" -%}}");
                success_body.push_str(&fragment_of(&self.id, response, 200)?);
                success_body.push('\n');
            }
            // A state with no response is the declaration disagreeing with
            // itself; saying so beats answering an arbitrary one.
            let _ = write!(
                success_body,
                "{{%- else -%}}\n{{\"status\": 501, \"body\": {{\"error\": \"mock `{}` has no \
                     response for this state\", \"state\": \"{{{{ _at }}}}\"}}}}\n{{%- endif -%}}",
                self.id
            );
        } else {
            // An event alone keeps the response that is there.
            let held = self
                .response_config
                .take()
                .unwrap_or_else(|| ResponseConfig::of(Body::Json(serde_json::json!({}))));
            success_body.push_str(&fragment_of(&self.id, &held, 200)?);
        }

        let body = if let Some(event) = &machine.fire {
            let escaped_machine = machine.name.replace('\\', "\\\\").replace('"', "\\\"");
            let escaped_event = event.replace('\\', "\\\\").replace('"', "\\\"");
            let machine_json = serde_json::to_string(&machine.name)?;
            let event_json = serde_json::to_string(event)?;

            let conflict_fragment = match self.refused.take() {
                Some(conflict_response) => fragment_of(&self.id, &conflict_response, 409)?,
                None => format!(
                    "{{\"status\": 409, \"headers\": {{\"content-type\": \"application/json\"}}, \
                     \"body\": {{\"error\": \"{{%- if _fire_result.status == 'refused' -%}}\
                     machine `{escaped_machine}` refused `{escaped_event}` from `{{{{ _fire_result.from }}}}`: \
                     guard `{{{{ _fire_result.guard }}}}`\
                     {{%- else -%}}\
                     machine `{escaped_machine}` has no `{escaped_event}` transition from `{{{{ _fire_result.from }}}}`\
                     {{%- endif -%}}\", \
                     \"machine\": {machine_json}, \
                     \"event\": {event_json}, \
                     \"from\": {{{{ _fire_result.from | json_encode }}}}, \
                     \"reason\": {{{{ _fire_result.status | json_encode }}}}, \
                     \"guard\": {{%- if _fire_result.status == 'refused' -%}}{{{{ _fire_result.guard | json_encode }}}}{{%- else -%}}null{{%- endif -%}}, \
                     \"allowed\": {{%- if _fire_result.status == 'no_edge' -%}}{{{{ _fire_result.allowed | json_encode }}}}{{%- else -%}}[]{{%- endif -%}}}}}}"
                ),
            };

            let mut wrapped = String::new();
            let _ = writeln!(
                wrapped,
                "{{%- set _fire_result = machine_try_fire(machine=\"{escaped_machine}\", key={}, event=\"{escaped_event}\") -%}}",
                key_expression(machine.key.as_deref()),
            );
            let _ = writeln!(wrapped, "{{%- if not _fire_result.ok -%}}");
            let _ = writeln!(wrapped, "{{%- set _fired = _fire_result -%}}");
            wrapped.push_str(&conflict_fragment);
            wrapped.push('\n');
            let _ = writeln!(wrapped, "{{%- else -%}}");
            let _ = writeln!(wrapped, "{{%- set _fired = _fire_result.to -%}}");
            wrapped.push_str(&success_body);
            wrapped.push('\n');
            wrapped.push_str("{%- endif -%}");
            wrapped
        } else {
            success_body
        };

        self.response_config = Some(ResponseConfig::of(Body::Template(body)));
        Ok(())
    }

    fn check_serve_is_alone(&self, serve: &ServeConfig) -> crate::Result<()> {
        let conflict = if self.patch.is_some() {
            "patch"
        } else if self.request.is_some() {
            "request"
        } else if self
            .response_config
            .as_ref()
            .is_some_and(ResponseConfig::has_body)
        {
            "a body in `response`"
        } else {
            return Ok(());
        };

        Err(crate::mp_err!(
            "mock `{}`: cannot combine `serve: {}` with {conflict}: what is served is the answer. \
             To change a part of it, write another mock for that path, which wins.",
            self.id,
            serve.what
        ))
    }

    /// Convert to a MockDefinition
    pub async fn into_mock_definition(self) -> crate::Result<MockDefinition> {
        self.into_mock_definition_with_dir(None).await
    }

    /// Convert to a MockDefinition with config directory for resolving relative file paths
    pub async fn into_mock_definition_with_dir(
        self,
        config_dir: Option<&std::path::Path>,
    ) -> crate::Result<MockDefinition> {
        self.into_mock_definition_with_context(
            config_dir,
            #[cfg(feature = "mcp")]
            None,
            None,
        )
        .await
    }

    /// Convert to a MockDefinition with optional config directory, MCP session store,
    /// and template runtime.
    pub async fn into_mock_definition_with_context(
        self,
        config_dir: Option<&std::path::Path>,
        #[cfg(feature = "mcp")] mcp_sessions: Option<&std::sync::Arc<crate::mcp::McpSessionStore>>,
        template_runtime: Option<crate::template::TemplateRuntime>,
    ) -> crate::Result<MockDefinition> {
        let match_config = self
            .match_config
            .ok_or_else(|| crate::mp_err!("mock `{}`: `match` is missing", self.id))?;
        if self.times == Some(0) {
            return Err(crate::mp_err!(
                "mock `{}`: with `times: 0` it never answers: use `enabled: false`",
                self.id
            ));
        }
        let chaos = self
            .chaos
            .map(super::chaos::ChaosConfig::into_chaos_profile)
            .transpose()?;
        let has_request_transforms = self.request.as_ref().is_some_and(|r| !r.is_empty());

        let mut response_config = self.response_config.unwrap_or_default();
        let answers = response_config.has_body();
        if answers && (has_request_transforms || self.patch.is_some()) {
            return Err(crate::mp_err!(
                "mock `{}`: `request` and `patch` change what a real server is asked and answers, \
                 and this mock answers by itself",
                self.id
            ));
        }
        #[cfg(feature = "mcp")]
        let network_error = matches!(
            response_config.body,
            Body::Error(super::response::ErrorConfig::Network)
        );
        let body = std::mem::take(&mut response_config.body);
        let mut handler = None;
        let mut response_mcp = None;
        #[cfg_attr(not(feature = "mcp"), allow(unused_mut))]
        let mut streaming = match body {
            Body::Sse(sse) => Some(crate::types::StreamingResponse::Sse(std::sync::Arc::new(
                sse.into_script()?,
            ))),
            Body::Ws(ws) => Some(crate::types::StreamingResponse::Ws(std::sync::Arc::new(
                ws.into_script()?,
            ))),
            Body::Ai(ai) => Some(crate::types::StreamingResponse::DynamicStream(
                crate::ai::build_ai_handler(*ai),
            )),
            Body::Mcp(mcp) => {
                response_mcp = Some(*mcp);
                None
            }
            Body::Stream(pieces) => {
                handler = Some(super::streaming::stream_handler(pieces)?);
                None
            }
            body => {
                response_config.body = body;
                None
            }
        };
        if self.delay.is_some() && (streaming.is_some() || response_mcp.is_some()) {
            return Err(crate::mp_err!(
                "mock `{}`: `sse`, `ws`, `ai` and `mcp` say when each part comes, so `delay` belongs \
                 there",
                self.id
            ));
        }
        let mut request = match_config.into_request_matcher()?;

        // Build the resolved response
        let resolved_response = response_config.into_resolved_response();

        // Build response generator
        let mut response = resolved_response
            .into_response_generator_with_dir(config_dir)
            .await?;
        if let Some(handler) = handler {
            response.set_body(crate::types::BodySource::handler_with_needs(
                handler,
                crate::types::ContextNeeds::ALL,
            ));
        }
        if let crate::types::BodySource::Folder(folder) = &mut response.body {
            folder.mount(&request.url_patterns);
        }

        // Machine transition/guard functions evaluate declarative and callback
        // guards against the live HTTP request (`body_json`, `headers`, etc.),
        // even when the template itself does not reference those variables.
        if let crate::types::BodySource::Template { ref source, .. } = response.body
            && (source.contains("machine_try_fire")
                || source.contains("machine_fire")
                || source.contains("machine_can"))
        {
            response.context_uses_headers = true;
            response.context_uses_body = true;
        }

        // Wrap `response.mcp` OR any `match.mcp` override mock with the shared
        // `McpInvocationDriver` so overrides share sessions, OAuth, protocol
        // validation, SSE progress/logs/elicitation/sampling, and dynamic
        // `*/list` catalog merge!
        #[cfg(feature = "mcp")]
        if streaming.is_none()
            && !network_error
            && (response_mcp.is_some() || request.mcp_matcher.is_some())
            && self.patch.is_none()
            && !has_request_transforms
        {
            let sessions = match mcp_sessions {
                Some(store) => std::sync::Arc::clone(store),
                None => std::sync::Arc::new(crate::mcp::McpSessionStore::new()),
            };
            let (endpoint_key, mcp_path) = crate::mcp::http::extract_mcp_endpoint_key(&request);
            let catalog_guard = request.mcp_matcher.as_ref().and_then(|matcher| {
                let contrib = crate::mcp::http::catalog_contribution_from_mock(
                    &self.id,
                    matcher,
                    response_mcp.as_ref(),
                )?;
                Some(std::sync::Arc::new(
                    sessions.register_catalog(endpoint_key, contrib),
                ))
            });

            let driver = if let Some(mcp_cfg) = response_mcp {
                let schema = mcp_cfg.input_schema.clone();
                crate::mcp::http::McpInvocationDriver::declarative(
                    sessions,
                    mcp_path,
                    mcp_cfg,
                    schema,
                    template_runtime,
                    catalog_guard,
                )
            } else {
                // Keep a clean ResponseGenerator clone for headers on MockDefinition
                // and move the body-producing generator into McpInvocationDriver.
                let inner_gen = response.clone();
                crate::mcp::http::McpInvocationDriver::inner_generator(
                    sessions,
                    mcp_path,
                    inner_gen,
                    template_runtime,
                    catalog_guard,
                )
            };
            streaming = Some(crate::types::StreamingResponse::DynamicStream(
                driver.into_handler(),
            ));
        }

        #[cfg(not(feature = "mcp"))]
        {
            let _ = template_runtime;
            if response_mcp.is_some() {
                return Err(crate::mp_err!(
                    "mock `{}`: `response.mcp` requires the `mcp` feature",
                    self.id
                ));
            }
        }

        // Apply top-level delay
        if let Some(ref delay_str) = self.delay {
            let delay = parse_duration(delay_str)
                .map_err(|e| crate::mp_err!("Invalid top-level delay: {e}"))?;
            response = response.with_delay(delay);
        }

        // Apply top-level patches if configured
        if let Some(patches_config) = self.patch {
            let patch_ops = parse_patches_config(patches_config)?;
            if !patch_ops.is_empty() {
                response = response.with_mode(crate::types::ResponseMode::Patch {
                    operations: patch_ops,
                });
            }
        }

        // Delay-only passthrough: if top-level delay is set but no full mock body and no patches,
        // enter PatchUpstream mode with empty operations for upstream passthrough
        let entered_patch_mode = matches!(response.mode, crate::types::ResponseMode::Patch { .. });
        if self.delay.is_some() && !answers && !entered_patch_mode && !has_request_transforms {
            response = response.with_mode(crate::types::ResponseMode::Patch { operations: vec![] });
        }

        // Build request transforms if present
        let request_transforms = if has_request_transforms {
            let rt = self
                .request
                .ok_or_else(|| crate::mp_err!("request transforms missing"))?;
            Some(build_request_transforms(rt)?)
        } else {
            None
        };

        if streaming
            .as_ref()
            .is_some_and(super::super::types::StreamingResponse::is_ws)
        {
            if request.methods.is_empty() {
                request.methods.push(http::Method::GET);
            } else if request.methods.iter().any(|m| m != http::Method::GET) {
                return Err(crate::mp_err!(
                    "`ws` mocks must match GET (the WebSocket handshake method)"
                ));
            }
            // Scope the mock to upgrade handshakes so plain GETs on the
            // same path fall through to other mocks.
            let upgrade_matcher =
                crate::types::HeaderMatcher::regex(http::header::UPGRADE, "(?i)^websocket$")
                    .map_err(|e| crate::mp_err!("internal upgrade matcher: {e}"))?;
            request.header_matchers.push(upgrade_matcher);
        }

        Ok(MockDefinition {
            id: self.id,
            priority: self.priority,
            enabled: self.enabled,
            times: self.times,
            chaos,
            scope: self.scope,
            source_file: None,
            request_transforms,
            request,
            response,
            vars: None,
            streaming,
        })
    }
}

/// Priority a mock takes when its config does not name one.
pub const DEFAULT_PRIORITY: u32 = 100;

const fn default_priority() -> u32 {
    DEFAULT_PRIORITY
}

/// Convert RequestTransformConfig into ResolvedRequestTransforms
fn build_request_transforms(
    config: RequestTransformConfig,
) -> crate::Result<crate::types::ResolvedRequestTransforms> {
    use crate::types::{RequestPatch, ResolvedRequestTransforms, UpstreamOptions};

    let mut patches = Vec::new();

    // Header patches
    for (name, value) in config.headers.add {
        patches.push(RequestPatch::HeaderAdd { name, value });
    }
    for name in config.headers.remove {
        patches.push(RequestPatch::HeaderRemove { name });
    }

    // Query patches
    for (name, value) in config.query.add {
        patches.push(RequestPatch::QueryAdd { name, value });
    }
    for name in config.query.remove {
        patches.push(RequestPatch::QueryRemove { name });
    }

    // Body patches - JSONPath
    for (path, value) in config.body.jsonpath {
        patches.push(RequestPatch::JsonPath { path, value });
    }

    // Body patches - RFC 6902
    if !config.body.operations.is_empty() {
        let json_patch_str = serde_json::to_string(&config.body.operations)
            .map_err(|e| crate::mp_err!("Failed to serialize JSON Patch operations: {e}"))?;
        let json_patch: json_patch::Patch = serde_json::from_str(&json_patch_str)
            .map_err(|e| crate::mp_err!("Failed to parse JSON Patch operations: {e}"))?;
        patches.push(RequestPatch::JsonPatch(json_patch));
    }

    // Body patches - Regex
    for regex_config in config.body.regex {
        let pattern = regex::Regex::new(&regex_config.pattern).map_err(|e| {
            crate::mp_err!("Invalid regex pattern '{}': {}", regex_config.pattern, e)
        })?;
        patches.push(RequestPatch::RegexReplace {
            pattern,
            replacement: regex_config.replacement,
        });
    }

    // Parse durations
    let timeout = config.timeout.map(|t| parse_duration(&t)).transpose()?;

    Ok(ResolvedRequestTransforms {
        patches,
        upstream_options: UpstreamOptions {
            timeout,
            forward_to: config.forward_to,
        },
        rewrite_path: config.rewrite_path,
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::needless_collect
)]
mod tests {
    use super::*;

    /// A machine declared once and named from a `states:` entry, which is the
    /// point of naming it: the same declaration is what a field's lifecycle
    /// reads and what a route will read.
    #[test]
    fn a_states_entry_names_a_machine_or_carries_its_own() {
        let yaml = r"
machines:
  order:
    states:
      - name: created
        on: { pay: paid, cancel: cancelled }
      - name: paid
        on:
          ship: shipped
          refund: { target: created, guard: within_window }
      - name: shipped
      - name: cancelled

world:
  states:
    Order.status: order
    Invoice.status:
      - name: draft
      - name: issued
";
        let config = MockCollectionConfig::from_yaml(yaml).expect("parses");
        let machines = config.machines.as_ref().expect("a machines block");
        let world = config.world.as_ref().expect("a world block");
        let rules = world.field_rules(Some(machines)).expect("resolves");

        // The named one is a graph, and the guard rode along with the edge.
        let ordered = matches!(
            world.states.as_ref().and_then(|s| s.get("Invoice.status")),
            Some(StatesConfig::Inline(_))
        );
        assert!(ordered, "an inline list is still a list");
        assert!(matches!(
            world.states.as_ref().and_then(|s| s.get("Order.status")),
            Some(StatesConfig::Named(name)) if name == "order"
        ));
        assert!(!rules.is_empty());

        // A name nothing declares is caught where it is written, not later as
        // a refused write blamed on whoever made it.
        let orphan = r"
world:
  states:
    Order.status: nowhere
";
        let config = MockCollectionConfig::from_yaml(orphan).expect("parses");
        let failed = config
            .world
            .as_ref()
            .expect("a world block")
            .field_rules(None)
            .expect_err("a machine nothing declares is an error");
        assert!(
            failed.to_string().contains("nowhere"),
            "the error names the machine: {failed}"
        );
    }

    /// An edge to a state the machine does not have is a typo, and it surfaces
    /// where it was written.
    #[test]
    fn an_edge_to_nowhere_is_refused_when_it_is_read() {
        let yaml = r"
machines:
  order:
    states:
      - name: created
        on: { pay: pahd }
      - name: paid

world:
  states:
    Order.status: order
";
        let config = MockCollectionConfig::from_yaml(yaml).expect("parses");
        let failed = config
            .world
            .as_ref()
            .expect("a world block")
            .field_rules(config.machines.as_ref())
            .expect_err("`pahd` is not a state");
        assert!(failed.to_string().contains("pahd"), "{failed}");
    }

    /// The pattern that stops the next field from breaking every caller.
    #[test]
    fn a_collection_can_be_built_from_the_fields_that_matter() {
        let collection = MockCollectionConfig {
            name: Some("two fields".to_string()),
            ..MockCollectionConfig::default()
        };
        assert!(collection.enabled, "a collection is on unless it says not");
        assert!(collection.mocks.is_empty());
        assert!(collection.machines.is_none());
    }

    #[test]
    fn test_simple_mock_config() {
        let yaml = r#"
mocks:
  - id: test-mock
    priority: 100
    match: GET /api/users
    response:
      status: 200
      text: '{"success": true}'
"#;

        let config = MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        assert_eq!(config.mocks.len(), 1);
        assert_eq!(config.mocks[0].id, "test-mock");
        assert_eq!(config.mocks[0].priority, 100);
    }

    #[tokio::test]
    async fn test_mock_config_with_headers() {
        let yaml = r#"
mocks:
  - id: test-mock
    match:
      method: "POST"
      url: /api/users
      headers:
        content-type: application/json
    response:
      status: 201
      text: "{}"
"#;

        let config = MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        let mock_def = config.mocks[0]
            .clone()
            .into_mock_definition()
            .await
            .expect("Failed to convert to mock definition");

        assert_eq!(mock_def.request.header_matchers.len(), 1);
    }

    #[tokio::test]
    async fn test_mock_config_with_delay() {
        let yaml = r#"
mocks:
  - id: test-mock
    match:
      url: /api/users
    delay: 100ms
    response:
      status: 200
      text: "{}"
"#;

        let config = MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        let mock_def = config.mocks[0]
            .clone()
            .into_mock_definition()
            .await
            .expect("Failed to convert to mock definition");

        assert_eq!(
            mock_def.response.delay,
            Some(std::time::Duration::from_millis(100))
        );
    }

    #[test]
    fn test_mock_collection_metadata() {
        let yaml = r#"
name: User API Mocks
description: Mock responses for user endpoints
enabled: true
mocks:
  - id: test-mock
    match:
      url: /test
    response:
      status: 200
      text: "{}"
"#;

        let config = MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        assert_eq!(config.name, Some("User API Mocks".to_string()));
        assert_eq!(
            config.description,
            Some("Mock responses for user endpoints".to_string())
        );
        assert!(config.enabled);
    }

    #[test]
    fn test_mock_config_default_priority() {
        let yaml = r#"
id: test
match:
  url: /test
response:
  text: "{}"
"#;

        let config: MockConfig = crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        assert_eq!(config.priority, 100);
    }

    #[test]
    fn test_mock_config_default_enabled() {
        let yaml = r#"
id: test
match:
  url: /test
response:
  text: "{}"
"#;

        let config: MockConfig = crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        assert!(config.enabled);
    }

    #[tokio::test]
    async fn test_complete_mock_with_matchers_and_query() {
        let yaml = r#"
mocks:
  - id: advanced-mock
    priority: 100
    match:
      method: "POST"
      url: /api/data
      body:
        "@important": true
      query:
        auth: "true"
    response:
      status: 200
      text: '{"success": true}'
"#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        assert_eq!(collection.mocks.len(), 1);

        let mock_def = collection
            .into_mock_definitions()
            .await
            .expect("Failed to convert to mock definitions");
        assert_eq!(mock_def.len(), 1);
        assert!(mock_def[0].request.body_matcher.is_some());
        assert_eq!(mock_def[0].request.query_matchers.len(), 1);
    }

    // ============================================================================
    // Ultra-flat syntax tests
    // ============================================================================

    #[tokio::test]
    async fn test_ultra_flat_string_match() {
        let yaml = r#"
mocks:
  - id: ultra-flat
    match: "GET /api/users"
    response:
      status: 200
      text: '{"users": []}'
"#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        assert_eq!(collection.mocks.len(), 1);

        let mock_def = collection
            .into_mock_definitions()
            .await
            .expect("Failed to convert to mock definitions");
        assert_eq!(mock_def.len(), 1);
        assert_eq!(mock_def[0].request.methods.len(), 1);
        assert_eq!(mock_def[0].request.methods[0], http::Method::GET);
        assert_eq!(mock_def[0].request.url_patterns.len(), 1);
    }

    #[tokio::test]
    async fn test_method_as_key_syntax() {
        let yaml = r#"
mocks:
  - id: method-key
    match: GET /api/health
    response:
      status: 200
      text: '{"healthy": true}'
"#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        assert_eq!(collection.mocks.len(), 1);

        let mock_def = collection
            .into_mock_definitions()
            .await
            .expect("Failed to convert to mock definitions");
        assert_eq!(mock_def.len(), 1);
        assert_eq!(mock_def[0].request.methods.len(), 1);
        assert_eq!(mock_def[0].request.methods[0], http::Method::GET);
        assert_eq!(mock_def[0].request.url_patterns.len(), 1);
    }

    #[tokio::test]
    async fn test_multiple_method_shortcuts() {
        let yaml = r#"
mocks:
  - id: multi-methods
    match:
      method: [POST, PUT]
      url:
        - /api/users
        - /api/users/:id
    response:
      status: 200
      text: "{}"
"#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        let mock_def = collection
            .into_mock_definitions()
            .await
            .expect("Failed to convert to mock definitions");

        // Should have 2 methods and 2 URLs
        assert_eq!(mock_def[0].request.methods.len(), 2);
        assert!(mock_def[0].request.methods.contains(&http::Method::POST));
        assert!(mock_def[0].request.methods.contains(&http::Method::PUT));
        assert_eq!(mock_def[0].request.url_patterns.len(), 2);
    }

    #[tokio::test]
    async fn test_status_as_key_syntax() {
        let yaml = r#"
mocks:
  - id: status-key
    match: "GET /api/simple"
    response:
      status: 200
      text: '{"success": true}'
"#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        assert_eq!(collection.mocks.len(), 1);

        let mock_def = collection
            .into_mock_definitions()
            .await
            .expect("Failed to convert to mock definitions");
        assert_eq!(mock_def.len(), 1);
        assert_eq!(mock_def[0].response.status.as_u16(), 200);
    }

    #[tokio::test]
    async fn test_status_404_as_key() {
        let yaml = r#"
mocks:
  - id: not-found
    match: "GET /api/missing"
    response:
      status: 404
      text: '{"error": "not found"}'
"#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        let mock_def = collection
            .into_mock_definitions()
            .await
            .expect("Failed to convert to mock definitions");

        assert_eq!(mock_def[0].response.status.as_u16(), 404);
    }

    // ============================================================================
    // merge_vars tests
    // ============================================================================

    #[test]
    fn test_merge_vars_both_none() {
        assert!(merge_vars(None, None).is_none());
    }

    #[test]
    fn test_merge_vars_base_only() {
        let mut base = serde_json::Map::new();
        base.insert("key".to_string(), serde_json::json!("value"));
        let result = merge_vars(Some(&base), None);
        assert_eq!(result, Some(base));
    }

    #[test]
    fn test_merge_vars_overlay_only() {
        let mut overlay = serde_json::Map::new();
        overlay.insert("key".to_string(), serde_json::json!("value"));
        let result = merge_vars(None, Some(&overlay));
        assert_eq!(result, Some(overlay));
    }

    #[test]
    fn test_merge_vars_overlay_shadows() {
        let mut base = serde_json::Map::new();
        base.insert("color".to_string(), serde_json::json!("red"));
        let mut overlay = serde_json::Map::new();
        overlay.insert("color".to_string(), serde_json::json!("blue"));

        let result = merge_vars(Some(&base), Some(&overlay)).unwrap();
        assert_eq!(result.get("color").unwrap(), &serde_json::json!("blue"));
    }

    #[test]
    fn test_merge_vars_disjoint_keys() {
        let mut base = serde_json::Map::new();
        base.insert("a".to_string(), serde_json::json!(1));
        let mut overlay = serde_json::Map::new();
        overlay.insert("b".to_string(), serde_json::json!(2));

        let result = merge_vars(Some(&base), Some(&overlay)).unwrap();
        assert_eq!(result.get("a").unwrap(), &serde_json::json!(1));
        assert_eq!(result.get("b").unwrap(), &serde_json::json!(2));
    }

    #[test]
    fn test_collection_vars_parsed() {
        let yaml = r#"
vars:
  api_base: "https://api.example.com"
  version: 2
mocks:
  - id: test
    match:
      url: /test
    response:
      text: "{}"
"#;

        let config = MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML");
        let vars = config.vars.unwrap();
        assert_eq!(
            vars.get("api_base").unwrap(),
            &serde_json::json!("https://api.example.com")
        );
        assert_eq!(vars.get("version").unwrap(), &serde_json::json!(2));
    }

    #[tokio::test]
    async fn test_mock_level_vars_shadow_collection() {
        let yaml = r#"
vars:
  color: red
  size: 10
mocks:
  - id: test
    vars:
      color: blue
    match:
      url: /test
    response:
      text: "{}"
"#;

        let config = MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML");
        let defs = config
            .into_mock_definitions()
            .await
            .expect("Failed to convert");
        let vars = defs[0].vars.as_ref().unwrap();
        // Mock-level "color" should shadow collection-level
        assert_eq!(vars.get("color").unwrap(), &serde_json::json!("blue"));
        // Collection-level "size" should be inherited
        assert_eq!(vars.get("size").unwrap(), &serde_json::json!(10));
    }

    #[tokio::test]
    async fn test_global_vars_cascade() {
        let yaml = r#"
vars:
  from_collection: true
  shared: "collection"
mocks:
  - id: test
    vars:
      shared: "mock"
      from_mock: true
    match:
      url: /test
    response:
      text: "{}"
"#;

        let config = MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML");
        let mut global_vars = serde_json::Map::new();
        global_vars.insert("from_global".to_string(), serde_json::json!(true));
        global_vars.insert("shared".to_string(), serde_json::json!("global"));

        let defs = config
            .into_mock_definitions_with_dir(None, Some(&global_vars))
            .await
            .expect("Failed to convert");
        let vars = defs[0].vars.as_ref().unwrap();

        // Mock-level wins for "shared"
        assert_eq!(vars.get("shared").unwrap(), &serde_json::json!("mock"));
        // Collection-level "from_collection" inherited
        assert_eq!(
            vars.get("from_collection").unwrap(),
            &serde_json::json!(true)
        );
        // Global-level "from_global" inherited
        assert_eq!(vars.get("from_global").unwrap(), &serde_json::json!(true));
        // Mock-level "from_mock" present
        assert_eq!(vars.get("from_mock").unwrap(), &serde_json::json!(true));
    }

    #[test]
    fn test_invalid_match_string_format() {
        let yaml = r#"
mocks:
  - id: invalid
    match: "GET"
    response:
      text: "{}"
"#;

        let result = crate::yaml::from_str::<MockCollectionConfig>(yaml);
        assert!(result.is_err());
    }

    #[test]
    fn test_invalid_http_method() {
        let yaml = r#"
mocks:
  - id: invalid
    match: "INVALID /api/test"
    response:
      text: "{}"
"#;

        let result = crate::yaml::from_str::<MockCollectionConfig>(yaml);
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_combined_ultra_flat_syntax() {
        let yaml = r#"
mocks:
  - id: combined
    match: "POST /api/users/:id"
    response:
      status: 201
      text: '{"id": "{{ captures.id }}", "created": true}'
"#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        let mock_def = collection
            .into_mock_definitions()
            .await
            .expect("Failed to convert to mock definitions");

        assert_eq!(mock_def[0].request.methods[0], http::Method::POST);
        assert_eq!(mock_def[0].response.status.as_u16(), 201);
        // URL pattern should be parsed as Express-style
        assert_eq!(mock_def[0].request.url_patterns.len(), 1);
    }

    /// A whole collection, with something of every kind that is read in a way
    /// of its own: numbers, durations, enums, and what is flattened or untagged.
    const EVERY_KIND: &str = r#"
name: orders
vars: { region: eu, limit: 3 }
world:
  seed: 42
  counts: { Order: 5 }
  types:
    Order: { id: integer, status: [open, paid], total: 12.5 }
mocks:
  - id: list
    match: GET /orders
    priority: 120
    response: { json: [{ id: 1, total: 1.25 }], headers: { x-a: b } }
  - id: one
    match: { method: [GET, HEAD], url: "/orders/:id", query: { full: "true" }, body: { $.a: 1 } }
    delay: 20ms
    times: 2
    response: { status: 201, template: "{{ captures.id }}" }
  - id: stream
    match: GET /events
    response: { sse: { events: [{ data: one }, { data: two, delay: 5ms }] } }
"#;

    fn directly(yaml: &str) -> Result<MockCollectionConfig, String> {
        let options = serde_saphyr::options! {
            strict_booleans: true,
            null_as_string: true,
            leading_zero_numbers_as_strings: true,
            allow_numeric_underscores: false,
            lowercase_radix_prefixes_only: true,
        };
        serde_saphyr::from_str_with_options(yaml, options)
            .map_err(|e| e.without_snippet().to_string())
    }

    /// Put something wrong in place of each value, and compare what is said.
    #[test]
    fn a_mistake_is_told_as_the_reader_of_the_format_tells_it() {
        let shown = |read: &Result<MockCollectionConfig, String>| match read {
            Ok(read) => serde_json::to_string(read).unwrap(),
            Err(error) => error.clone(),
        };
        let mut compared = 0;
        let lines: Vec<&str> = EVERY_KIND.lines().collect();
        for (at, line) in lines.iter().enumerate() {
            let places = line.match_indices(": ").map(|(place, _)| place + 2);
            for place in places {
                for wrong in [
                    "[1, { a: b }]",
                    "{ no: { such: 70000 } }",
                    "-70000",
                    "~",
                    "x y",
                ] {
                    let changed = line.get(..place).unwrap().to_string() + wrong;
                    let mut all = lines.clone();
                    all[at] = &changed;
                    let yaml = all.join("\n");
                    let read = crate::yaml::from_str::<MockCollectionConfig>(&yaml)
                        .map_err(|e| e.to_string());
                    let expected = directly(&yaml);
                    assert_eq!(shown(&read), shown(&expected), "{yaml}");
                    let telling =
                        crate::yaml::from_str_telling(&yaml, |_| {}).map_err(|e| e.to_string());
                    assert_eq!(shown(&telling), shown(&expected), "{yaml}");

                    if let Ok(value) = crate::yaml::from_str::<serde_json::Value>(&yaml) {
                        let json = serde_json::to_string_pretty(&value).unwrap();
                        let read = json_telling(&json, &mut Vec::new()).map_err(|e| e.to_string());
                        let expected = serde_json::from_str(&json).map_err(|e| e.to_string());
                        assert_eq!(shown(&read), shown(&expected), "{json}");
                    }
                    compared += 1;
                }
            }
        }
        assert!(compared > 100, "{compared}");
    }

    #[test]
    fn a_nested_mistake_has_one_place() {
        let yaml = "mocks:\n  - id: a\n    match: GET /a\n    response:\n      status: 70000\n";
        let error = MockCollectionConfig::from_yaml(yaml)
            .unwrap_err()
            .to_string();
        assert!(error.ends_with("at line 5, column 15"), "{error}");
        assert_eq!(error.matches("at line").count(), 1, "{error}");
        let json =
            r#"{ "mocks": [{ "id": "a", "match": "GET /a", "response": { "status": 70000 } }] }"#;
        let error = MockCollectionConfig::from_json(json)
            .unwrap_err()
            .to_string();
        assert_eq!(error.matches("at line").count(), 1, "{error}");
    }
}
