//! The realm that a scripted mock calls back into.

use std::sync::{Arc, Weak};

use ferrijs::{ScriptError, VmHandle};
use ferrijs_bundle::CompiledModule;

use super::engine::{ScriptEngine, poisoned_error, remap_error};
use crate::{FerrimockError, Result};

/// Where the handler of a mock runs.
#[derive(Clone)]
pub(super) enum Realm {
    /// One of ours, which has evaluated a mock file.
    ///
    /// Held weakly, so that unloading the file, or replacing it on reload,
    /// tears the realm down even while stale mocks linger in a registry.
    File {
        engine: Weak<ScriptEngine>,
        bundle: Arc<CompiledModule>,
        source_file: Arc<str>,
    },
    /// The one of an embedder, which ends when the embedder ends it.
    Embedded(VmHandle),
}

/// A realm that is there, for as long as this is held.
pub(super) struct LiveRealm {
    pub(super) vm: VmHandle,
    pub(super) engine: Option<Arc<ScriptEngine>>,
}

impl Realm {
    pub(super) fn live(&self) -> Result<LiveRealm> {
        match self {
            Self::Embedded(vm) => Ok(LiveRealm {
                vm: vm.clone(),
                engine: None,
            }),
            Self::File { engine, .. } => {
                let engine = engine.upgrade().ok_or_else(|| {
                    FerrimockError::Script(
                        "script engine is gone; the script file was unloaded".to_string(),
                    )
                })?;
                if engine.is_poisoned() {
                    return Err(poisoned_error());
                }
                Ok(LiveRealm {
                    vm: engine.runtime().handle(),
                    engine: Some(engine),
                })
            }
        }
    }

    /// A failure as ferrimock reports it, at its place in the original source.
    /// An embedder maps the places of its own sources.
    pub(super) fn explain(&self, error: ScriptError) -> FerrimockError {
        match self {
            Self::File { bundle, .. } => remap_error(error, bundle),
            Self::Embedded(_) => error.into(),
        }
    }

    pub(super) fn source_file(&self) -> Option<&str> {
        match self {
            Self::File { source_file, .. } => Some(source_file),
            Self::Embedded(_) => None,
        }
    }
}
