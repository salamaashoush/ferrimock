//! JS-scripted mock handlers on the ferrijs QuickJS runtime.
//!
//! Lets `.js`/`.mjs`/`.ts`/`.mts` files in a mocks directory define
//! MSW-style handlers (`http.get('/api/users/:id', handler)`) that run
//! without Node: the CLI server, the library, and any Rust embedder
//! execute them on an in-process realm.
//!
//! Matching never touches JS -- a scripted mock is a normal
//! [`crate::types::MockDefinition`] whose body is
//! [`crate::types::BodySource::Handler`]; only response generation for
//! an already-matched request crosses into the realm.

mod bindings;
mod bridge;
mod bridge_streaming;
mod build;
mod engine;
mod host;
mod loader;
mod realm;
mod slots;

pub use engine::{FerrimockExtension, ScriptEngine, ScriptEngineConfig};
pub use host::ScriptHost;

use std::sync::Arc;

use ferrijs::VmHandle;
use ferrijs::js::{Ctx, Object, Value};

use crate::Result;
use crate::engine::MockRegistry;
use crate::types::MockDefinition;

use self::build::build_mock;
use self::realm::Realm;
use self::slots::{HandlerSlots, with_slots};

/// Bind a specific [`crate::core::machine::Machines`] instance to an embedder's
/// QuickJS context so `machine.*` globals operate on that instance rather than
/// the process-global singleton.
pub fn bind_machines(ctx: &Ctx<'_>, machines: Arc<crate::core::machine::Machines>) {
    bindings::machine::bind_machines(ctx, machines);
}

/// Have the global `world` of an embedder's QuickJS context be `world` instead of
/// the one of the process. Bind it before a script runs.
pub fn bind_world(ctx: &Ctx<'_>, world: Arc<crate::core::World>) {
    bindings::world::bind_world(ctx, world);
}

/// A `world` object that reads and writes `world`, whatever the realm is bound to.
///
/// For an embedder with several worlds in one realm: put it on the object that
/// stands for one of them, such as a browser context.
pub fn world_object<'js>(
    ctx: &Ctx<'js>,
    world: Arc<crate::core::World>,
) -> ferrijs::js::Result<Object<'js>> {
    bindings::world::world_object(ctx, world)
}

/// A `machine` object that works on `machines`, whatever the realm is bound to.
///
/// The counterpart of [`world_object`]. Guards set on it are for these machines
/// only.
pub fn machine_object<'js>(
    ctx: &Ctx<'js>,
    machines: Arc<crate::core::machine::Machines>,
) -> ferrijs::js::Result<Object<'js>> {
    bindings::machine::machine_object(ctx, machines)
}

/// Drain every handler registered in `ctx` (by a script
/// running in an embedder's own [`ferrijs::Runtime`] with [`FerrimockExtension`])
/// and install them as live [`MockDefinition`]s in `registry`.
///
/// Also binds `registry.machines()` to `ctx` so `machine.*` calls in that VM
/// share the registry's state machines, and `registry.world()` unless the realm
/// has a world already ([`bind_world`]).
///
/// Returns the number of mocks added to `registry`.
#[allow(clippy::needless_pass_by_value)]
pub fn drain_registered_mocks(
    ctx: &Ctx<'_>,
    vm: VmHandle,
    registry: &MockRegistry,
) -> Result<usize> {
    bind_machines(ctx, Arc::clone(registry.machines()));
    bindings::world::bind_registry_world(ctx, registry.world());
    let specs = with_slots(ctx, HandlerSlots::drain_specs);
    let realm = Realm::Embedded(vm);

    let mut count = 0usize;
    for spec in specs {
        let mock = build_mock(&realm, spec)?;
        registry.add_mock(mock);
        count += 1;
    }
    Ok(count)
}

/// Drop the pending mock specs and the JS handlers that [`FerrimockExtension`]
/// keeps in `ctx`.
///
/// Call it between tests that share a [`ferrijs::Runtime`], so that old handler
/// closures are released. The next registry that is filled then gives the realm
/// its world, unless [`bind_world`] chose one.
pub fn clear_registered_mocks(ctx: &Ctx<'_>) -> Result<()> {
    bindings::world::release_registry_world(ctx);
    with_slots(ctx, |slots| {
        *slots = HandlerSlots::default();
    });
    Ok(())
}

/// One that [`take_handlers`] gives.
#[derive(Debug, Clone)]
pub struct TakenMock {
    pub mock: MockDefinition,
    /// Whether its URL is a path. The mock answers it at any host. In MSW it is
    /// one of the page that asks, which only the embedder knows: it can exclude
    /// the mock where that is another.
    pub is_relative: bool,
}

/// The mocks of `handlers`, which `http.get()`, `graphql.query()`, `ws.link()`
/// and the others returned to a script of `ctx`.
///
/// For an embedder whose scripts say which handlers to use, as MSW's
/// `server.use(handler)` does. [`drain_registered_mocks`] no longer gives these.
/// The same handler can be taken again, also after [`clear_registered_mocks`].
///
/// # Errors
///
/// Returns an error where a value is no handler, or a pattern of one is invalid.
#[allow(clippy::needless_pass_by_value)]
pub fn take_handlers<'js>(
    ctx: &Ctx<'js>,
    vm: VmHandle,
    handlers: &[Value<'js>],
) -> Result<Vec<TakenMock>> {
    use ferrijs::JsResultExt as _;

    let specs = bindings::handler::take(ctx, handlers).or_script_error(ctx)?;
    let realm = Realm::Embedded(vm);
    specs
        .into_iter()
        .map(|spec| {
            let is_relative = spec.kind.is_relative();
            build_mock(&realm, spec).map(|mock| TakenMock { mock, is_relative })
        })
        .collect()
}
