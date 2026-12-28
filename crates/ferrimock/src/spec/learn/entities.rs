//! What an API is about: its entities, what is done to them, and which of them
//! belong together.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value as JsonValue;

use super::traffic::{
    Exchange, Object, Part, Place, flatten, identity, looks_like_key, records_in, singular_of,
    type_name,
};
use crate::core::world::store::values::key_text;

/// How much of an object has to be known of an entity for it to be one.
const ALIKE: f64 = 0.6;

/// Words that name whom a record belongs to, when they hold a number that could
/// as well be an amount.
const ROLES: [&str; 17] = [
    "owner",
    "author",
    "creator",
    "manager",
    "assignee",
    "reporter",
    "reviewer",
    "sender",
    "recipient",
    "customer",
    "buyer",
    "seller",
    "user",
    "created",
    "updated",
    "approved",
    "assigned",
];

/// Whom these words name.
const PEOPLE: [&str; 9] = [
    "user", "person", "member", "account", "customer", "employee", "contact", "profile", "author",
];

/// What an operation does.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Role {
    List,
    Get,
    Create,
    Update,
    Delete,
    /// Changes a record in the same way each time, as `/orders/{id}/ship` does.
    Action(Object),
    /// About one record that the path has no key of, as `/me` is, with its key.
    Single(String),
    /// Something that is about no entity, or not in a way that can be told.
    Other,
}

/// All requests of one method to one kind of path.
#[derive(Debug, Clone)]
pub(super) struct Operation {
    pub method: String,
    pub template: Vec<Part>,
    /// Places in the exchanges.
    pub asked: Vec<usize>,
    pub role: Role,
    /// The entity it is about, by its place among them.
    pub entity: Option<usize>,
    pub place: Option<Place>,
    /// Whether a `PUT` kept what it was not sent.
    pub merges: bool,
    /// Fields that identify what is listed here, as asking for one showed.
    pub keys: Vec<String>,
}

impl Operation {
    /// The literal that names what the path is of.
    pub fn resource(&self) -> Option<&str> {
        self.template.iter().rev().find_map(|part| match part {
            Part::Literal(name) => Some(name.as_str()),
            Part::Key => None,
        })
    }

    pub fn asks_for_one(&self) -> bool {
        matches!(self.template.last(), Some(Part::Key))
    }

    /// The path of the record that this is an action on, or a collection of.
    pub fn owner(&self) -> Option<&[Part]> {
        match self.template.split_last() {
            Some((Part::Literal(_), rest)) if rest.last() == Some(&Part::Key) => Some(rest),
            _ => None,
        }
    }
}

/// How a field refers to another entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Link {
    /// It holds the key.
    Key(usize),
    /// It holds the record, or these fields of it.
    Record(usize, Vec<String>),
}

#[derive(Debug, Clone, Default)]
pub(super) struct Entity {
    pub name: String,
    pub key: String,
    /// Other fields that one was asked for by.
    pub aliases: Vec<String>,
    /// The path that one is asked for by.
    pub item: Option<Vec<Part>>,
    /// Every field that was seen, in the order they came.
    pub fields: Vec<String>,
    /// All that was said of each record, by key. What it was at the start of
    /// the recording is what counts, not what became of it.
    pub records: BTreeMap<String, Object>,
    /// The order they are listed in.
    pub order: Vec<String>,
    pub links: BTreeMap<String, Link>,
    /// Fields that no answer has. They hold what a path says of a record.
    pub hidden: BTreeSet<String>,
    /// How many there are, where a list says more than it shows.
    pub total: usize,
}

impl Entity {
    fn has_field(&self, name: &str) -> bool {
        self.fields.iter().any(|field| field == name)
    }

    fn learn_fields(&mut self, record: &Object) {
        for name in record.keys() {
            if !self.has_field(name) {
                self.fields.push(name.clone());
            }
        }
    }

    /// Go by the field that a list has too, of those that one was asked for by.
    fn settle_key(&mut self, listed: &[&Object]) {
        let is_in_all = |key: &str| listed.iter().all(|record| record.contains_key(key));
        if is_in_all(&self.key) {
            return;
        }
        let Some(alias) = self
            .aliases
            .iter_mut()
            .find(|alias| is_in_all(alias.as_str()))
        else {
            return;
        };
        std::mem::swap(&mut self.key, alias);
        let held = std::mem::take(&mut self.records);
        self.records = held
            .into_values()
            .filter_map(|record| Some((record.get(&self.key).and_then(key_text)?, record)))
            .collect();
    }

    /// Whether these are records of this entity: known ones, that agree.
    fn includes(&self, records: &[&Object]) -> bool {
        let mut known = 0_usize;
        for record in records {
            let Some(key) = record.get(&self.key).and_then(key_text) else {
                return false;
            };
            if !self.resembles(record) {
                return false;
            }
            let Some(held) = self.records.get(&key) else {
                continue;
            };
            // Two things with the number 1 may both be of user 1.
            let told = record.iter().filter(|(name, _)| **name != self.key);
            let told = told.filter_map(|(name, value)| Some(held.get(name)? == value));
            let (agree, differ) = told.fold((0, 0), |(agree, differ), same| {
                (agree + usize::from(same), differ + usize::from(!same))
            });
            if (agree > differ) || record.len() == 1 {
                known += 1;
            }
        }
        known * 2 >= records.len() && known > 0
    }

    #[allow(clippy::cast_precision_loss, reason = "numbers of fields")]
    fn resembles(&self, record: &Object) -> bool {
        let shared = record.keys().filter(|name| self.has_field(name)).count();
        shared as f64 >= record.len() as f64 * ALIKE
    }
}

/// An API as its traffic shows it.
#[derive(Debug, Default)]
pub(super) struct Api {
    pub operations: Vec<Operation>,
    pub entities: Vec<Entity>,
}

/// The records of an exchange that `operation` is.
fn records_of<'v>(
    operation: &Operation,
    exchange: &'v Exchange<'_>,
) -> Option<(Place, Vec<&'v Object>)> {
    if !exchange.succeeded() {
        return None;
    }
    let asked = operation
        .asks_for_one()
        .then(|| exchange.last_segment())
        .or_else(|| {
            operation.owner()?;
            let before = exchange.segments.len().checked_sub(2)?;
            exchange.segments.get(before).map(String::as_str)
        });
    let resource = match operation.owner() {
        Some(_) if operation.method != "GET" => None,
        _ => operation.resource(),
    };
    records_in(exchange.answer.as_ref()?, resource, asked, &operation.keys)
}

/// Which records an operation lists below which parent, by their keys.
fn belonging(
    operation: &Operation,
    key: &str,
    exchanges: &[Exchange<'_>],
) -> Vec<(String, String)> {
    let mut belongs = Vec::new();
    for exchange in operation.asked.iter().filter_map(|at| exchanges.get(*at)) {
        let place = exchange.segments.len().checked_sub(2);
        let Some(parent) = place.and_then(|at| exchange.segments.get(at)) else {
            continue;
        };
        for record in records_of(operation, exchange).map_or_default(|(_, held)| held) {
            if let Some(key) = record.get(key).and_then(key_text) {
                belongs.push((key, parent.clone()));
            }
        }
    }
    belongs
}

impl Api {
    pub fn read(exchanges: &[Exchange<'_>], templates: &[Vec<Part>]) -> Self {
        let mut api = Self {
            operations: operations(exchanges, templates),
            entities: Vec::new(),
        };
        api.find_items(exchanges);
        api.find_lists(exchanges);
        api.assign_the_rest(exchanges);
        api.name_apart();
        api.collect_records(exchanges);
        api.link_by_path(exchanges);
        api.link_by_value();
        api.count(exchanges);
        api
    }

    pub fn entity(&self, at: Option<usize>) -> Option<&Entity> {
        self.entities.get(at?)
    }

    fn by_item(&self, item: &[Part]) -> Option<usize> {
        self.entities
            .iter()
            .position(|entity| entity.item.as_deref() == Some(item))
    }

    /// Paths that end in a key are of what the key is of.
    fn find_items(&mut self, exchanges: &[Exchange<'_>]) {
        for at in 0..self.operations.len() {
            let Some(operation) = self.operations.get(at) else {
                continue;
            };
            if !operation.asks_for_one() {
                continue;
            }
            let resource = operation.resource().unwrap_or("item").to_string();
            let mut keys: BTreeMap<String, usize> = BTreeMap::new();
            let mut fields = Entity::default();
            let mut place = None;
            for exchange in operation.asked.iter().filter_map(|at| exchanges.get(*at)) {
                let Some((found, records)) = records_of(operation, exchange) else {
                    continue;
                };
                let [record] = records.as_slice() else {
                    continue;
                };
                // The orders of customer 7 are not a customer, also if there is
                // one of them and it has the number 7.
                if found.is_list {
                    continue;
                }
                let asked = exchange.last_segment();
                let Some((key, _)) = identity(record, Some(&resource), Some(asked)) else {
                    continue;
                };
                *keys.entry(key).or_default() += 1;
                fields.learn_fields(record);
                place.get_or_insert(found);
            }
            let mut keys: Vec<(String, usize)> = keys.into_iter().collect();
            keys.sort_by_key(|(_, times)| std::cmp::Reverse(*times));
            let mut keys = keys.into_iter().map(|(key, _)| key);
            let Some(key) = keys.next() else {
                continue;
            };
            let aliases: Vec<String> = keys.collect();
            let template = operation.template.clone();
            let entity = self.by_item(&template).unwrap_or_else(|| {
                self.entities.push(Entity {
                    name: type_name(&resource),
                    key,
                    aliases,
                    item: Some(template),
                    ..Entity::default()
                });
                self.entities.len() - 1
            });
            if let Some(entity) = self.entities.get_mut(entity) {
                for field in fields.fields {
                    if !entity.has_field(&field) {
                        entity.fields.push(field);
                    }
                }
            }
            if let Some(operation) = self.operations.get_mut(at) {
                operation.entity = Some(entity);
                operation.place = place;
            }
        }
        // The same thing at two paths, such as `/orders/{id}` and
        // `/customers/{id}/orders/{id}`: it is at the shorter one.
        let mut same: BTreeMap<usize, usize> = BTreeMap::new();
        for (at, entity) in self.entities.iter().enumerate() {
            let length = |entity: &Entity| entity.item.as_ref().map_or(0, Vec::len);
            let first = self.entities.iter().enumerate().find(|(other, known)| {
                *other != at
                    && known.name == entity.name
                    && known.key == entity.key
                    && (length(known), *other) < (length(entity), at)
            });
            if let Some((first, _)) = first {
                same.insert(at, first);
            }
        }
        let mut place = BTreeMap::new();
        let mut kept: Vec<Entity> = Vec::new();
        for (at, entity) in std::mem::take(&mut self.entities).into_iter().enumerate() {
            // The one that is kept may come later, and has these fields as well then.
            let home = same.get(&at).copied().unwrap_or(at);
            if let Some(known) = place.get(&home).and_then(|at: &usize| kept.get_mut(*at)) {
                for field in entity.fields {
                    if !known.has_field(&field) {
                        known.fields.push(field);
                    }
                }
                if home == at {
                    known.item = entity.item;
                }
            } else {
                place.insert(home, kept.len());
                kept.push(entity);
            }
        }
        self.entities = kept;
        for operation in &mut self.operations {
            operation.entity = operation
                .entity
                .and_then(|at| place.get(same.get(&at).unwrap_or(&at)).copied());
        }
        // What was found so far says which records there are, for the rest to
        // be compared with.
        for operation in &self.operations {
            let Some(entity) = operation.entity.and_then(|at| self.entities.get_mut(at)) else {
                continue;
            };
            for exchange in operation.asked.iter().filter_map(|at| exchanges.get(*at)) {
                for record in records_of(operation, exchange).map_or_default(|(_, held)| held) {
                    if let Some(key) = record.get(&entity.key).and_then(key_text) {
                        entity.records.entry(key).or_insert_with(|| record.clone());
                    }
                }
            }
        }
    }

    /// Lists of what is known already, and of what is only ever listed.
    fn find_lists(&mut self, exchanges: &[Exchange<'_>]) {
        for operation in &mut self.operations {
            let item = operation.template.iter().chain(std::iter::once(&Part::Key));
            let known = self.entities.iter().find(|entity| {
                let path = entity.item.as_ref();
                path.is_some_and(|path| path.iter().eq(item.clone()))
            });
            if let Some(entity) = known {
                operation.keys = std::iter::once(&entity.key)
                    .chain(&entity.aliases)
                    .cloned()
                    .collect();
            }
        }
        for at in 0..self.operations.len() {
            let Some(operation) = self.operations.get(at) else {
                continue;
            };
            if operation.method != "GET" || operation.asks_for_one() {
                continue;
            }
            let resource = operation.resource().unwrap_or("item").to_string();
            let mut place = None;
            let mut records: Vec<&Object> = Vec::new();
            for exchange in operation.asked.iter().filter_map(|at| exchanges.get(*at)) {
                if let Some((found, held)) = records_of(operation, exchange)
                    && found.is_list
                    && *place.get_or_insert_with(|| found.clone()) == found
                {
                    records.extend(held);
                }
            }
            if place.is_none() {
                continue;
            }
            let mut item = operation.template.clone();
            item.push(Part::Key);
            let name = type_name(&resource);
            let entity = self
                .by_item(&item)
                .or_else(|| {
                    self.entities
                        .iter()
                        .position(|entity| entity.includes(&records))
                })
                .or_else(|| {
                    self.entities.iter().position(|entity| {
                        entity.name == name && records.iter().all(|held| entity.resembles(held))
                    })
                })
                .or_else(|| {
                    let mut keys = BTreeSet::new();
                    for record in &records {
                        keys.insert(identity(record, Some(&resource), None)?.0);
                    }
                    let key = keys.pop_first().filter(|_| keys.is_empty())?;
                    self.entities.push(Entity {
                        name,
                        key,
                        ..Entity::default()
                    });
                    Some(self.entities.len() - 1)
                });
            if let Some(held) = entity.and_then(|at| self.entities.get_mut(at)) {
                held.settle_key(&records);
                for record in &records {
                    held.learn_fields(record);
                    if let Some(key) = record.get(&held.key).and_then(key_text) {
                        held.records.entry(key).or_insert_with(|| (*record).clone());
                    }
                }
            }
            if let Some(operation) = self.operations.get_mut(at) {
                operation.entity = entity;
                operation.place = place.filter(|_| entity.is_some());
            }
        }
    }

    /// What is done to the entities, and which operations are about none.
    fn assign_the_rest(&mut self, exchanges: &[Exchange<'_>]) {
        for at in 0..self.operations.len() {
            let Some(operation) = self.operations.get(at) else {
                continue;
            };
            let (method, one) = (operation.method.as_str(), operation.asks_for_one());
            let held = operation.asked.iter().filter_map(|at| {
                let (place, records) = records_of(operation, exchanges.get(*at)?)?;
                (!place.is_list).then_some((place, records))
            });
            let mut single: Vec<(Place, Vec<&Object>)> = held.collect();
            let place = single.first().map(|(place, _)| place.clone());
            single.retain(|(found, _)| Some(found) == place.as_ref());
            let records: Vec<&Object> = single.into_iter().flat_map(|(_, held)| held).collect();

            let mut entity = operation.entity;
            let mut found = operation.place.clone();
            let role = if method == "GET" && one && entity.is_some() {
                Role::Get
            } else if method == "GET" && entity.is_some() {
                Role::List
            } else if one && matches!(method, "PUT" | "PATCH" | "POST") && entity.is_some() {
                Role::Update
            } else if one {
                entity = entity.or_else(|| {
                    self.by_item(&operation.template)
                        .or_else(|| self.by_list(&operation.template))
                });
                match (method, entity) {
                    ("DELETE", Some(_)) => Role::Delete,
                    ("PUT" | "PATCH", Some(_)) => Role::Update,
                    _ => Role::Other,
                }
            } else if records.is_empty() {
                Role::Other
            } else if let Some((about, key)) = self.always_one(&operation.template, &records) {
                entity = Some(about);
                found = place;
                Role::Single(key)
            } else if method == "GET" {
                Role::Other
            } else {
                let mut item = operation.template.clone();
                item.push(Part::Key);
                let listed = self
                    .operations
                    .iter()
                    .find(|other| other.method == "GET" && other.template == operation.template)
                    .and_then(|other| other.entity);
                let acted_on = operation.owner().and_then(|owner| {
                    let at = self.by_item(owner)?;
                    let entity = self.entities.get(at)?;
                    records
                        .iter()
                        .all(|record| entity.resembles(record))
                        .then_some(at)
                });
                found = place;
                if let Some(made) = listed.or_else(|| self.by_item(&item)) {
                    entity = Some(made);
                    if method == "POST" {
                        Role::Create
                    } else {
                        Role::Other
                    }
                } else if acted_on.is_some() {
                    entity = acted_on;
                    Role::Action(Object::new())
                } else if method == "POST" && operation.owner().is_none() {
                    // Made, and never seen again.
                    let resource = operation.resource().unwrap_or("item").to_string();
                    records
                        .first()
                        .and_then(|record| identity(record, Some(&resource), None))
                        .map_or(Role::Other, |(key, _)| {
                            self.entities.push(Entity {
                                name: type_name(&resource),
                                key,
                                item: Some(item),
                                ..Entity::default()
                            });
                            entity = Some(self.entities.len() - 1);
                            Role::Create
                        })
                } else {
                    Role::Other
                }
            };
            if let Some(held) = entity.and_then(|at| self.entities.get_mut(at)) {
                for record in &records {
                    held.learn_fields(record);
                }
            }
            if let Some(operation) = self.operations.get_mut(at) {
                operation.entity = entity.filter(|_| role != Role::Other);
                operation.place = found.filter(|_| role != Role::Other);
                operation.role = role;
            }
        }
        // One is asked for at the path of the list, and by its key.
        for operation in &self.operations {
            if operation.role != Role::List || operation.owner().is_some() {
                continue;
            }
            if let Some(entity) = operation.entity.and_then(|at| self.entities.get_mut(at))
                && entity.item.is_none()
                && operation
                    .resource()
                    .is_some_and(|resource| type_name(resource) == entity.name)
            {
                let mut item = operation.template.clone();
                item.push(Part::Key);
                entity.item = Some(item);
            }
        }
    }

    /// The record that a path without a key is about, if it is the same each
    /// time and there is another way to get at it.
    fn always_one(&self, template: &[Part], records: &[&Object]) -> Option<(usize, String)> {
        let at = self
            .entities
            .iter()
            .position(|entity| entity.includes(records))?;
        let is_read = self.operations.iter().any(|other| {
            other.method == "GET"
                && other.template == template
                && !other.place.as_ref().is_some_and(|place| place.is_list)
        });
        let entity = self.entities.get(at)?;
        let mut keys: BTreeSet<String> = records
            .iter()
            .filter_map(|record| record.get(&entity.key).and_then(key_text))
            .collect();
        let key = keys.pop_first()?;
        (is_read && keys.is_empty()).then_some((at, key))
    }

    /// The entity that is listed where an item path has its key.
    fn by_list(&self, item: &[Part]) -> Option<usize> {
        let (_, list) = item.split_last()?;
        self.operations
            .iter()
            .find(|other| other.method == "GET" && other.template == list)?
            .entity
    }

    /// Two entities do not share a name.
    fn name_apart(&mut self) {
        let mut taken: BTreeSet<String> = BTreeSet::new();
        for entity in &mut self.entities {
            let mut name = entity.name.clone();
            if taken.contains(&name)
                && let Some(Part::Literal(owner)) = entity
                    .item
                    .as_ref()
                    .and_then(|item| item.iter().find(|part| matches!(part, Part::Literal(_))))
            {
                name = format!("{}{name}", type_name(owner));
            }
            let mut number = 2;
            while taken.contains(&name) {
                name = format!("{}{number}", entity.name);
                number += 1;
            }
            taken.insert(name.clone());
            entity.name = name;
        }
    }

    /// What each record was when the recording began, and what actions do.
    /// The same API with the records that there were when a recording began.
    pub fn during(&self, session: usize, exchanges: &[Exchange<'_>]) -> Self {
        let is_of_it = |at: &usize| {
            exchanges
                .get(*at)
                .is_some_and(|exchange| exchange.session == session)
        };
        let mut then = Self {
            operations: self.operations.clone(),
            entities: self.entities.clone(),
        };
        for operation in &mut then.operations {
            operation.asked.retain(is_of_it);
        }
        for entity in &mut then.entities {
            entity.order.clear();
            entity.total = 0;
        }
        then.gather(exchanges);
        then.order_as_listed(exchanges);
        then.note_owners(exchanges);
        then.keep_embedded();
        then.count(exchanges);
        then
    }

    /// Have the records of all of these, where the first to know one decides.
    pub fn unite(&mut self, sessions: &[Self]) {
        for (at, entity) in self.entities.iter_mut().enumerate() {
            entity.records.clear();
            entity.order.clear();
            entity.total = 0;
            for then in sessions.iter().filter_map(|then| then.entities.get(at)) {
                entity.total = entity.total.max(then.total);
                for key in &then.order {
                    let Some(record) = then.records.get(key) else {
                        continue;
                    };
                    if !entity.records.contains_key(key) {
                        entity.order.push(key.clone());
                    }
                    let held = entity.records.entry(key.clone()).or_default();
                    for (name, value) in record {
                        held.entry(name.clone()).or_insert_with(|| value.clone());
                    }
                }
            }
        }
    }

    /// Whose the records are of which only the path says it.
    fn note_owners(&mut self, exchanges: &[Exchange<'_>]) {
        let mut noted = Vec::new();
        for operation in &self.operations {
            let (Some(owner), Some(child)) = (
                operation.owner().and_then(|owner| self.by_item(owner)),
                operation.entity,
            ) else {
                continue;
            };
            let Some(entity) = self.entities.get(child) else {
                continue;
            };
            let hidden = entity
                .hidden
                .iter()
                .find(|field| entity.links.get(*field) == Some(&Link::Key(owner)));
            if let Some(field) = hidden.filter(|_| operation.role == Role::List) {
                let belongs = belonging(operation, &entity.key, exchanges);
                noted.push((child, field.clone(), belongs));
            }
        }
        for (child, field, belongs) in noted {
            let Some(entity) = self.entities.get_mut(child) else {
                continue;
            };
            for (key, parent) in belongs {
                if let Some(record) = entity.records.get_mut(&key) {
                    record.insert(field.clone(), key_value(&parent));
                }
            }
        }
    }

    fn collect_records(&mut self, exchanges: &[Exchange<'_>]) {
        let mut done = self.gather(exchanges);

        for operation in &mut self.operations {
            let Some(entity) = operation.entity.and_then(|at| self.entities.get(at)) else {
                continue;
            };
            operation.merges = operation.method == "PUT"
                && operation
                    .asked
                    .iter()
                    .filter_map(|at| exchanges.get(*at))
                    .any(|exchange| {
                        let sent = exchange.sent.as_ref();
                        records_of(operation, exchange).is_some_and(|(_, records)| {
                            records
                                .iter()
                                .flat_map(|record| record.iter())
                                .any(|(name, value)| {
                                    *name != entity.key
                                        && !value.is_null()
                                        && !is_time(value)
                                        && sent.is_some_and(|sent| sent.get(name).is_none())
                                })
                        })
                    });
        }

        for (at, operation) in self.operations.iter_mut().enumerate() {
            if let Role::Action(sets) = &mut operation.role {
                *sets = always(&done.remove(&at).unwrap_or_default());
                // It changes nothing that anybody saw, so what it does is not known.
                if sets.is_empty() {
                    operation.role = Role::Other;
                    operation.entity = None;
                    operation.place = None;
                }
            }
        }
        self.order_as_listed(exchanges);
    }

    /// Read the records off the answers. Gives what each action has changed.
    fn gather<'v>(
        &mut self,
        exchanges: &'v [Exchange<'_>],
    ) -> BTreeMap<usize, Vec<(Object, &'v Object)>> {
        for entity in &mut self.entities {
            entity.records.clear();
        }
        let mut turns: Vec<(usize, usize)> = self
            .operations
            .iter()
            .enumerate()
            .flat_map(|(operation, held)| held.asked.iter().map(move |at| (*at, operation)))
            .collect();
        turns.sort_unstable();

        // What came into being while recording is not there at its start.
        let mut made: BTreeSet<(usize, String)> = BTreeSet::new();
        let mut now: BTreeMap<(usize, String), Object> = BTreeMap::new();
        let mut done: BTreeMap<usize, Vec<(Object, &Object)>> = BTreeMap::new();
        let mut session = None;

        for (at, turn) in turns {
            let (Some(exchange), Some(operation)) = (exchanges.get(at), self.operations.get(turn))
            else {
                continue;
            };
            // Nobody saw what happened between two recordings.
            if session.replace(exchange.session) != Some(exchange.session) {
                made.clear();
                now.clear();
            }
            let Some(about) = operation.entity.filter(|_| exchange.succeeded()) else {
                continue;
            };
            let Some(entity) = self.entities.get_mut(about) else {
                continue;
            };
            if operation.role == Role::Delete {
                let key = exchange.last_segment().to_string();
                if !made.contains(&(about, key.clone())) && !entity.records.contains_key(&key) {
                    let mut stub = Object::new();
                    stub.insert(entity.key.clone(), key_value(&key));
                    entity.records.insert(key.clone(), stub);
                    entity.order.push(key.clone());
                }
                now.remove(&(about, key));
                continue;
            }
            let Some((_, records)) = records_of(operation, exchange) else {
                continue;
            };
            for record in records {
                let Some(key) = record.get(&entity.key).and_then(key_text) else {
                    continue;
                };
                let slot = (about, key.clone());
                if operation.role == Role::Create && !entity.records.contains_key(&key) {
                    made.insert(slot.clone());
                }
                if matches!(operation.role, Role::Action(_)) {
                    let changes = now
                        .get(&slot)
                        .map(|before| changes_of(before, record, exchange.sent.as_ref()));
                    if let Some(changes) = changes {
                        done.entry(turn).or_default().push((changes, record));
                    }
                }
                let held = now.entry(slot.clone()).or_default();
                for (name, value) in record {
                    held.insert(name.clone(), value.clone());
                }
                if made.contains(&slot) {
                    continue;
                }
                if !entity.records.contains_key(&key) {
                    entity.order.push(key.clone());
                }
                let start = entity.records.entry(key).or_default();
                for (name, value) in record {
                    if !start.contains_key(name) {
                        start.insert(name.clone(), value.clone());
                    }
                }
            }
        }

        done
    }

    /// Records come in the order of the list they are in.
    fn order_as_listed(&mut self, exchanges: &[Exchange<'_>]) {
        for operation in &self.operations {
            if operation.role != Role::List || operation.owner().is_some() {
                continue;
            }
            let Some(entity) = operation.entity.and_then(|at| self.entities.get_mut(at)) else {
                continue;
            };
            let mut pages: Vec<&Exchange<'_>> = operation
                .asked
                .iter()
                .filter_map(|at| exchanges.get(*at))
                .collect();
            // The pages with the fewest conditions first: they show the most.
            pages.sort_by_key(|page| (page.query.len(), page.at));
            let mut order: Vec<String> = Vec::new();
            let mut seen = BTreeSet::new();
            for page in pages {
                for record in records_of(operation, page).map_or_default(|(_, held)| held) {
                    if let Some(key) = record.get(&entity.key).and_then(key_text)
                        && entity.records.contains_key(&key)
                        && seen.insert(key.clone())
                    {
                        order.push(key);
                    }
                }
            }
            let rest = std::mem::take(&mut entity.order);
            order.extend(rest.into_iter().filter(|key| seen.insert(key.clone())));
            entity.order = order;
        }
    }

    /// `/customers/7/orders` are the orders of customer 7, also where the
    /// orders themselves do not say so.
    fn link_by_path(&mut self, exchanges: &[Exchange<'_>]) {
        for at in 0..self.operations.len() {
            let Some(operation) = self.operations.get(at) else {
                continue;
            };
            let (Some(owner), Some(child)) = (
                operation.owner().and_then(|owner| self.by_item(owner)),
                operation.entity,
            ) else {
                continue;
            };
            if operation.role != Role::List || owner == child {
                continue;
            }
            let Some(key) = self.entities.get(child).map(|entity| entity.key.clone()) else {
                continue;
            };
            let belongs = belonging(operation, &key, exchanges);
            let Some((owner_key, owner_name)) = self
                .entities
                .get(owner)
                .map(|entity| (entity.key.clone(), flatten(&entity.name)))
            else {
                continue;
            };
            let Some(entity) = self.entities.get_mut(child) else {
                continue;
            };
            let says_so = |field: &String| {
                let mut any = false;
                let all = belongs.iter().all(|(key, parent)| {
                    let held = entity.records.get(key).and_then(|record| record.get(field));
                    let said = held.and_then(|value| match value {
                        JsonValue::Object(object) => object.get(&owner_key).and_then(key_text),
                        value => key_text(value),
                    });
                    any |= said.is_some();
                    said.is_none_or(|said| said == *parent)
                });
                any && all
            };
            let mut stated: Vec<String> = entity
                .fields
                .iter()
                .filter(|f| says_so(f))
                .cloned()
                .collect();
            stated.sort_by_key(|field| !flatten(field).contains(&owner_name));
            if let Some(field) = stated.into_iter().next() {
                let link = entity
                    .records
                    .values()
                    .find_map(|record| match record.get(&field)? {
                        JsonValue::Object(held) => {
                            Some(Link::Record(owner, held.keys().cloned().collect()))
                        }
                        JsonValue::Null => None,
                        _ => Some(Link::Key(owner)),
                    });
                if let Some(link) = link {
                    entity.links.entry(field).or_insert(link);
                }
                continue;
            }
            // One that is in the lists of two belongs to neither.
            let mut parents: BTreeMap<&str, &str> = BTreeMap::new();
            if belongs
                .iter()
                .any(|(key, parent)| parents.insert(key, parent).is_some_and(|had| had != parent))
            {
                continue;
            }
            let field = format!("{}_{}", singular_of(&owner_name), flatten(&owner_key));
            if entity.has_field(&field) {
                continue;
            }
            for (key, parent) in &belongs {
                if let Some(record) = entity.records.get_mut(key) {
                    record.insert(field.clone(), key_value(parent));
                }
            }
            entity.fields.push(field.clone());
            entity.hidden.insert(field.clone());
            entity.links.insert(field, Link::Key(owner));
        }
    }

    /// Fields that hold keys of other records, or the records.
    fn link_by_value(&mut self) {
        let mut links: Vec<(usize, String, Link)> = Vec::new();
        for (at, entity) in self.entities.iter().enumerate() {
            for field in &entity.fields {
                if *field == entity.key || entity.links.contains_key(field) {
                    continue;
                }
                let held: Vec<&JsonValue> = entity
                    .records
                    .values()
                    .filter_map(|record| record.get(field))
                    .filter(|value| !value.is_null())
                    .collect();
                if held.is_empty() {
                    continue;
                }
                let link = self
                    .record_link(field, &held)
                    .or_else(|| self.key_link(at, field, &held));
                if let Some(link) = link {
                    links.push((at, field.clone(), link));
                }
            }
        }
        for (at, field, link) in links {
            if let Some(entity) = self.entities.get_mut(at) {
                entity.links.insert(field, link);
            }
        }
        self.keep_embedded();
    }

    fn record_link(&self, field: &str, held: &[&JsonValue]) -> Option<Link> {
        let objects: Vec<&Object> = held.iter().filter_map(|value| value.as_object()).collect();
        if objects.len() != held.len() {
            return None;
        }
        let target = self.entities.iter().position(|entity| {
            let is_one = objects
                .iter()
                .all(|object| object.contains_key(&entity.key) && entity.resembles(object));
            is_one
                && (entity.includes(&objects)
                    || flatten(&entity.name) == flatten(&singular_of(field)))
        })?;
        let mut shown: Vec<String> = Vec::new();
        for name in objects.iter().flat_map(|object| object.keys()) {
            if !shown.contains(name) {
                shown.push(name.clone());
            }
        }
        Some(Link::Record(target, shown))
    }

    /// The entity whose keys these are.
    ///
    /// A number is in any list of numbers by chance, so there the name of the
    /// field has to say what it is of. Something that nobody can read, such as
    /// `usr_8Kq2Lm`, is a key of one thing only.
    fn key_link(&self, about: usize, field: &str, held: &[&JsonValue]) -> Option<Link> {
        let keys: Vec<String> = held.iter().filter_map(|value| key_text(value)).collect();
        if keys.len() != held.len() {
            return None;
        }
        let stem = ["_id", "Id", "_by", "By", "_ID", "ID"]
            .iter()
            .find_map(|ending| field.strip_suffix(ending))
            .unwrap_or(field);
        let stem = flatten(stem);
        let is_opaque = keys
            .iter()
            .all(|key| looks_like_key(key) && key.contains(|c: char| c.is_ascii_alphabetic()));
        let is_role = ROLES.iter().any(|role| stem.ends_with(role));
        let names = |entity: &Entity| {
            let name = flatten(&entity.name);
            stem == name || stem == format!("{name}{}", flatten(&entity.key)) || {
                // `parent_folder_id`, `billing_address_id`
                name.len() > 3 && stem.ends_with(&name)
            }
        };
        let known = |entity: &Entity| {
            keys.iter()
                .filter(|key| entity.records.contains_key(*key))
                .count()
        };
        let candidates = || self.entities.iter().enumerate();
        candidates()
            .find(|(_, entity)| names(entity) && known(entity) > 0)
            .or_else(|| {
                let of_itself = stem.starts_with("parent");
                candidates().find(|(at, entity)| {
                    let is_told = is_opaque
                        || (of_itself && *at == about)
                        || (is_role && PEOPLE.contains(&flatten(&entity.name).as_str()));
                    is_told && known(entity) * 2 > keys.len()
                })
            })
            .map(|(at, _)| Link::Key(at))
    }

    /// An embedded record is one of its entity too, and is known from there on.
    fn keep_embedded(&mut self) {
        let mut found: Vec<(usize, Object)> = Vec::new();
        for entity in &mut self.entities {
            for (field, link) in &entity.links {
                let Link::Record(target, _) = link else {
                    continue;
                };
                for record in entity.records.values_mut() {
                    if let Some(JsonValue::Object(held)) = record.get(field) {
                        found.push((*target, held.clone()));
                    }
                }
            }
        }
        for (target, object) in found {
            let Some(entity) = self.entities.get_mut(target) else {
                continue;
            };
            let Some(key) = object.get(&entity.key).and_then(key_text) else {
                continue;
            };
            entity.learn_fields(&object);
            if !entity.records.contains_key(&key) {
                entity.order.push(key.clone());
            }
            let record = entity.records.entry(key).or_default();
            for (name, value) in object {
                if !record.contains_key(&name) {
                    record.insert(name, value);
                }
            }
        }
        // In the record itself is the key, and the rest is where it belongs.
        let keys: Vec<String> = self.entities.iter().map(|held| held.key.clone()).collect();
        for entity in &mut self.entities {
            for (field, link) in &entity.links {
                let Link::Record(target, _) = link else {
                    continue;
                };
                let Some(key) = keys.get(*target) else {
                    continue;
                };
                for record in entity.records.values_mut() {
                    if let Some(held) = record.get_mut(field)
                        && let Some(own) = held.get(key).cloned()
                    {
                        *held = own;
                    }
                }
            }
        }
    }

    /// How many records there are of each, going by what lists say.
    fn count(&mut self, exchanges: &[Exchange<'_>]) {
        const TOTALS: [&str; 6] = [
            "total",
            "totalcount",
            "totalitems",
            "totalresults",
            "count",
            "size",
        ];
        // What was made and removed by then is not what it was at the start.
        let mut made: Vec<(usize, usize)> = Vec::new();
        let mut gone: Vec<(usize, usize)> = Vec::new();
        for operation in &self.operations {
            let changed = match operation.role {
                Role::Create => &mut made,
                Role::Delete => &mut gone,
                _ => continue,
            };
            let Some(about) = operation.entity else {
                continue;
            };
            let done = operation
                .asked
                .iter()
                .filter(|at| exchanges.get(**at).is_some_and(Exchange::succeeded));
            changed.extend(done.map(|at| (about, *at)));
        }
        let session = |at: usize| exchanges.get(at).map(|exchange| exchange.session);
        let before = |changed: &[(usize, usize)], about: usize, at: usize| {
            changed
                .iter()
                .filter(|(of, when)| *of == about && *when < at && session(*when) == session(at))
                .count()
        };
        for operation in &self.operations {
            if operation.role != Role::List || operation.owner().is_some() {
                continue;
            }
            let Some(about) = operation.entity else {
                continue;
            };
            let Some(entity) = self.entities.get_mut(about) else {
                continue;
            };
            let asked = operation.asked.iter();
            for (at, exchange) in asked.filter_map(|at| Some((*at, exchanges.get(*at)?))) {
                let is_narrowed = exchange
                    .query
                    .iter()
                    .any(|(name, _)| entity.has_field(name) || flatten(name) == "q");
                let Some(answer) = exchange.answer.as_ref().and_then(JsonValue::as_object) else {
                    continue;
                };
                if is_narrowed || !exchange.succeeded() {
                    continue;
                }
                let around = answer.values().filter_map(JsonValue::as_object);
                for (name, value) in std::iter::once(answer).chain(around).flatten() {
                    if TOTALS.contains(&flatten(name).as_str())
                        && let Some(total) = value.as_u64().and_then(|n| usize::try_from(n).ok())
                    {
                        let start = (total + before(&gone, about, at))
                            .saturating_sub(before(&made, about, at));
                        entity.total = entity.total.max(start);
                    }
                }
            }
        }
    }
}

fn operations(exchanges: &[Exchange<'_>], templates: &[Vec<Part>]) -> Vec<Operation> {
    let mut found: BTreeMap<(&[Part], &str), Vec<usize>> = BTreeMap::new();
    for (at, (exchange, template)) in exchanges.iter().zip(templates).enumerate() {
        let asked = found.entry((template, &exchange.method)).or_default();
        asked.push(at);
    }
    found
        .into_iter()
        .map(|((template, method), asked)| Operation {
            method: method.to_string(),
            template: template.to_vec(),
            asked,
            role: Role::Other,
            entity: None,
            place: None,
            merges: false,
            keys: Vec::new(),
        })
        .collect()
}

/// A key as JSON has it, when only a path said it.
pub(super) fn key_value(key: &str) -> JsonValue {
    match key.parse::<i64>() {
        Ok(number) if number.to_string() == key => number.into(),
        _ => key.into(),
    }
}

/// What a record has now that it did not have, and was not sent.
fn changes_of(before: &Object, after: &Object, sent: Option<&JsonValue>) -> Object {
    after
        .iter()
        .filter(|(name, value)| {
            before.get(*name) != Some(*value)
                && before.contains_key(*name)
                && sent.is_none_or(|sent| sent.get(name.as_str()) != Some(*value))
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// What an action leaves behind each time, of all that it was seen to change.
///
/// A ticket that is closed already does not change when it is closed.
fn always(done: &[(Object, &Object)]) -> Object {
    let mut same = Object::new();
    for (changes, _) in done {
        for (name, value) in changes {
            same.entry(name.clone()).or_insert_with(|| value.clone());
        }
    }
    same.retain(|name, value| {
        done.iter().all(|(_, after)| {
            after
                .get(name)
                .is_some_and(|left| left == value || (is_time(left) && is_time(value)))
        })
    });
    // Only the time it was changed says that something was done, and not what.
    if same.values().all(is_time) {
        return Object::new();
    }
    same
}

pub(super) fn is_time(value: &JsonValue) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.parse::<jiff::Timestamp>().is_ok())
}
