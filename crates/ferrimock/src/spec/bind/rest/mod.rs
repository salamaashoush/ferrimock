//! REST binding: an OpenAPI document over the entity world.
//!
//! Unlike GraphQL, which mounts as one endpoint because the client chooses the
//! operation name, a document *designs* endpoints — so this produces one bound
//! operation per method and path, and the emitter turns each into its own
//! mock. That is what lets coverage name the endpoints, `verify()` assert on
//! one of them, and an override be an ordinary higher-priority mock.

pub mod answer;
pub mod classify;
pub mod paging;
pub mod protocol;

use lean_string::LeanString;
use rustc_hash::FxHashSet;
use std::sync::Arc;

use crate::config::serve::Behaviour;
use answer::{
    Acknowledgement, BoundOperation, Coverage, PageSize, ParentLink, Told, filterable_fields,
};
use classify::classify;
use paging::{Pagination, envelope_of};

use crate::core::World;
use crate::core::world::model::EntityGraph;
use crate::profile::{ConsolidationProfile, DefaultProfile};
use crate::spec::bind::plan::RootPlan;
use crate::spec::infer::openapi::document::{
    Operation, OperationTable, ParamIn, Parameter, SchemaKind, SchemaRef,
};
use crate::spec::infer::openapi::entities::{
    operation_target, owner_by_path, subresource_parent, target_of,
};
use crate::spec::infer::openapi::schema::{Lens, answer_spec_of};
use crate::spec::validate::ContractValidator;

/// Every operation of one document, bound to one world.
pub struct RestBackend {
    pub operations: Vec<Arc<BoundOperation>>,
    coverage: Arc<Coverage>,
}

impl RestBackend {
    /// Bind a document to a world.
    pub fn build(table: &Arc<OperationTable>, world: &Arc<World>) -> Self {
        Self::build_with(table, world, &DefaultProfile, Behaviour::none())
    }

    /// [`Self::build`] with a profile naming this API's pagination dialect and
    /// whatever behaviour the mount asked for beyond answering.
    pub fn build_with(
        table: &Arc<OperationTable>,
        world: &Arc<World>,
        profile: &dyn ConsolidationProfile,
        behaviour: Behaviour,
    ) -> Self {
        let graph = world.graph();
        let entity_names: FxHashSet<LeanString> =
            graph.entities().map(|entity| entity.name.clone()).collect();
        let pagination = Pagination::of(profile);

        let mut coverage = Coverage::default();
        let bound = world.viewer();
        let mut plans = Vec::with_capacity(table.operations.len());
        for operation in &table.operations {
            let plan = classify(table, operation, &graph);
            coverage.record(operation.id.as_str(), &plan, bound.as_ref());
            plans.push(plan);
        }
        let coverage = Arc::new(coverage);

        let lens = Lens {
            book: &table.schemas,
            entities: &entity_names,
            profile,
        };

        let validator = (!behaviour.validate.is_off())
            .then(|| Arc::new(ContractValidator::new(Arc::clone(table))));

        let operations = table
            .operations
            .iter()
            .enumerate()
            .zip(plans)
            .map(|((operation_index, operation), plan)| {
                Arc::new(bind_one(
                    operation_index,
                    operation,
                    plan,
                    table,
                    &graph,
                    &lens,
                    world,
                    &coverage,
                    &pagination,
                    behaviour,
                    validator.as_ref().map(Arc::clone),
                ))
            })
            .collect();

        Self {
            operations,
            coverage,
        }
    }

    /// How much of the document is answered from the store.
    #[must_use]
    pub fn coverage(&self) -> &Arc<Coverage> {
        &self.coverage
    }
}

#[allow(clippy::too_many_arguments)]
fn bind_one(
    operation_index: usize,
    operation: &Operation,
    plan: RootPlan,
    table: &Arc<OperationTable>,
    graph: &Arc<EntityGraph>,
    lens: &Lens<'_>,
    world: &Arc<World>,
    coverage: &Arc<Coverage>,
    pagination: &Pagination,
    behaviour: Behaviour,
    validator: Option<Arc<ContractValidator>>,
) -> BoundOperation {
    let response = operation.success();
    let status = response
        .and_then(|response| http::StatusCode::from_u16(response.status.status_code()).ok())
        .unwrap_or(http::StatusCode::OK);
    let content_type = response
        .and_then(|response| response.content_type.clone())
        .unwrap_or_else(|| LeanString::from("application/json"));

    // Only what the store cannot answer needs the declared shape, and building one for every
    // operation of a 500-operation document is wasted work.
    let declared = matches!(plan, RootPlan::Unclassified | RootPlan::Viewer { .. })
        .then(|| {
            response
                .and_then(|response| response.schema.as_ref())
                .map(|schema| Arc::new(answer_spec_of(lens, schema, operation.id.as_str())))
        })
        .flatten();

    let payload_field = plan
        .is_classified()
        .then(|| operation_target(table, operation, graph)?.payload_field)
        .flatten();
    let envelope = response
        .and_then(|response| response.schema.as_ref())
        .map_or_default(|schema| envelope_of(table, schema, payload_field.as_ref(), lens));

    let acknowledges = match (&plan, response.and_then(|r| r.schema.as_ref())) {
        (
            RootPlan::Create { .. } | RootPlan::Update { .. } | RootPlan::Delete { .. },
            Some(schema),
        ) if target_of(&table.schemas, schema, &|name| graph.contains(name)).is_none() => {
            let node = table.schemas.effective(schema);
            // A schema that says nothing leaves it open what comes back.
            node.filter(|node| node.effective_kind() != SchemaKind::Any)
                .map(|node| match node.examples.first() {
                    Some(example) => Acknowledgement::Example(example.clone()),
                    None => Acknowledgement::Shape(Arc::new(answer_spec_of(
                        lens,
                        schema,
                        operation.id.as_str(),
                    ))),
                })
        }
        _ => None,
    };

    let parent = match &plan {
        RootPlan::List { entity, .. } | RootPlan::Create { entity, .. } => {
            parent_link(operation, graph, entity)
        }
        _ => None,
    };

    // Only where the operation answers with a stored entity: the unclassified
    // rung already answers from its declared shape and has nothing to project.
    let projection = match (&plan, response.and_then(|r| r.schema.as_ref())) {
        (RootPlan::Unclassified, _) | (_, None) => None,
        (_, Some(schema)) => declared_properties(table, schema, payload_field.as_ref()),
    };

    let filterable = match (&plan, plan.entity()) {
        (RootPlan::List { .. }, Some(entity)) => {
            let declared: FxHashSet<&str> = operation
                .parameters
                .iter()
                .filter(|parameter| parameter.location == ParamIn::Query)
                .map(|parameter| parameter.name.as_str())
                .collect();
            graph.get(entity.as_str()).map_or_else(Vec::new, |entity| {
                let mut fields = filterable_fields(entity, graph);
                // A document that lists its query parameters has said which
                // ones it takes; one that lists none leaves every field open,
                // which is the useful default for a hand-written document.
                if !declared.is_empty() {
                    fields.retain(|(name, _)| declared.contains(name.as_str()));
                }
                fields
            })
        }
        _ => Vec::new(),
    };

    BoundOperation {
        id: operation.id.clone(),
        method: operation.method.clone(),
        path: operation.path.clone(),
        summary: operation.summary.clone(),
        plan,
        status,
        content_type,
        world: Arc::clone(world),
        coverage: Arc::clone(coverage),
        declared,
        projection,
        payload_field,
        replaces: classify::replaces(operation),
        acknowledges,
        record: classify::record_of(operation),
        sets: classify::sets_of(operation).cloned().unwrap_or_default(),
        envelope,
        parent,
        pagination: pagination.clone(),
        page_size: page_size(operation, pagination),
        table: Arc::clone(table),
        filterable,
        behaviour,
        replayed: dashmap::DashMap::new(),
        validator,
        operation_index,
    }
}

/// The properties this operation's own response schema declares for the entity.
///
/// Two schemas describing one `User` merge into one entity, because a store
/// serving both has to hold every field. What the *document* declares is a
/// narrower thing, and answering with the union means a response carrying
/// properties its own schema never mentioned — which a client validating
/// against that document rejects, and `additionalProperties: false` rejects
/// outright. GraphQL never had this problem: a selection set already projects.
///
/// `None` where the document did not describe an object, which is where there
/// is nothing to project onto and the whole record is the honest answer.
fn declared_properties(
    table: &OperationTable,
    schema: &SchemaRef,
    payload_field: Option<&LeanString>,
) -> Option<FxHashSet<LeanString>> {
    let node = table.schemas.effective(schema)?;

    let entity = match node.effective_kind() {
        SchemaKind::Array => table.schemas.effective(node.items.as_ref()?)?,
        SchemaKind::Object => match payload_field {
            Some(field) => {
                let property = node.properties.iter().find(|p| p.name == *field)?;
                let held = table.schemas.effective(&property.schema)?;
                match held.effective_kind() {
                    SchemaKind::Array => table.schemas.effective(held.items.as_ref()?)?,
                    _ => held,
                }
            }
            None => node,
        },
        _ => return None,
    };

    // A schema that names no properties describes an open object — `{}` or a
    // free-form map — and projecting onto nothing would empty every response.
    if entity.properties.is_empty() {
        return None;
    }
    Some(
        entity
            .properties
            .iter()
            .map(|property| property.name.clone())
            .collect(),
    )
}

/// The parent a nested list hangs off, when the graph says one does.
///
/// `/folders/{folder_id}/items` reads the children through the relation
/// inference already put on `Folder`, rather than filtering the world by a
/// foreign key that may not exist.
fn parent_link(
    operation: &Operation,
    graph: &EntityGraph,
    child: &LeanString,
) -> Option<ParentLink> {
    let (entity, param, told) =
        if let Some((entity, param, field)) = subresource_parent(graph, operation, Some(child)) {
            (entity, param, Told::ByParent(field))
        } else {
            let (entity, param, field) = owner_by_path(graph, operation, child)?;
            (entity, param, Told::ByChild(field))
        };
    Some(ParentLink {
        entity: entity.name.clone(),
        param,
        told,
    })
}

/// How long the pages of a list are that nobody asked a length for.
fn page_size(operation: &Operation, pagination: &Pagination) -> PageSize {
    let asked: Vec<&Parameter> = operation
        .parameters
        .iter()
        .filter(|held| held.location == ParamIn::Query && pagination.pages_by(&held.name))
        .collect();
    if asked.is_empty() {
        return PageSize::Unpaged;
    }
    asked
        .iter()
        .filter(|held| pagination.limits_by(&held.name))
        .find_map(|held| usize::try_from(held.default.as_ref()?.as_u64()?).ok())
        .map_or(PageSize::Usual, PageSize::Declared)
}
