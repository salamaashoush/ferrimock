//! One [`ScriptEngine`] per script file.
//!
//! Per-file isolation makes hot reload and poison recovery trivial:
//! reloading (or recovering) a file drops its engine — the VM loop ends,
//! every `Persistent` handler frees with the runtime, and a fresh engine
//! re-evaluates just that file. No stale module cache, no cross-file
//! interference. Script state (`let counter = 0` at module scope) resets
//! on reload, matching dev-server restart semantics.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dashmap::DashMap;

use crate::template::TemplateRuntime;
use crate::types::MockDefinition;
use crate::{FerrimockError, Result};

use super::build::build_mock;
use super::engine::{ScriptEngine, ScriptEngineConfig};
use super::loader::evaluate_mock_module;
use super::realm::Realm;

struct LoadedScript {
    /// Never read: the only strong reference, so the realm (and every
    /// `Persistent` handler in it) lives exactly as long as this file's
    /// entry; the mocks themselves hold it weakly.
    _engine: Arc<ScriptEngine>,
    root: PathBuf,
}

/// Owns the script engines behind a registry's `.js`/`.mjs` mocks.
#[derive(Default)]
pub struct ScriptHost {
    config: parking_lot::RwLock<ScriptEngineConfig>,
    /// The registry's state that `world` and `machine` work on; those of the
    /// process where there is none.
    runtime: Option<TemplateRuntime>,
    scripts: DashMap<PathBuf, LoadedScript>,
}

impl ScriptHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// A host whose scripts work on `runtime`, as the templates of a registry do.
    #[must_use]
    pub fn with_runtime(runtime: TemplateRuntime) -> Self {
        Self {
            runtime: Some(runtime),
            ..Self::default()
        }
    }

    /// Replace the engine config used for subsequently (re)loaded files.
    pub fn set_config(&self, config: ScriptEngineConfig) {
        *self.config.write() = config;
    }

    /// Evaluate a script file on a fresh engine and return its mock
    /// definitions. Reloading an already-loaded path drops the previous
    /// engine first. `root` bounds what the file may import; pass the
    /// mocks directory (falls back to the file's parent for single-file
    /// loads).
    pub async fn load_file(&self, path: &Path, root: Option<&Path>) -> Result<Vec<MockDefinition>> {
        // dunce: Windows canonicalize returns \\?\-verbatim paths, which
        // module resolvers can fail to normalize as entry modules.
        let canonical = dunce::canonicalize(path)
            .map_err(|e| FerrimockError::Script(format!("{}: {e}", path.display())))?;
        let root = match root {
            Some(r) => dunce::canonicalize(r)
                .map_err(|e| FerrimockError::Script(format!("{}: {e}", r.display())))?,
            None => canonical.parent().map(Path::to_path_buf).ok_or_else(|| {
                FerrimockError::Script("script file has no parent dir".to_string())
            })?,
        };

        self.scripts.remove(&canonical);

        let config = self.config.read().clone();
        let engine = Arc::new(ScriptEngine::new(config).await?);
        if let Some(runtime) = &self.runtime {
            engine.bind(runtime.clone()).await?;
        }
        // An unchanged source tree skips both oxc transpilation and the QuickJS
        // compile through the bytecode disk cache.
        let module_name = canonical.to_string_lossy().into_owned();
        let bundle = engine
            .bundler()
            .compile(std::slice::from_ref(&canonical), &root, &module_name)
            .await?;
        let world = match &self.runtime {
            Some(runtime) => Arc::clone(&runtime.world),
            None => crate::core::world::global_world(),
        };
        let known = world.definitions();
        let specs = evaluate_mock_module(&engine, &bundle).await?;
        let bundle = Arc::new(bundle);
        // One that says what there is has done its part.
        if specs.is_empty() && world.definitions() == known {
            tracing::warn!(
                target: "ferrimock::script",
                "{} evaluated but registered no handlers (missing http.*/graphql.* calls?)",
                path.display()
            );
        }

        let realm = Realm::File {
            engine: Arc::downgrade(&engine),
            bundle,
            source_file: path.to_string_lossy().into(),
        };
        let defs = specs
            .into_iter()
            .map(|spec| {
                build_mock(&realm, spec).map_err(|e| match e {
                    FerrimockError::Script(message) => {
                        FerrimockError::Script(format!("{}: {message}", path.display()))
                    }
                    other => other,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        self.scripts.insert(
            canonical,
            LoadedScript {
                _engine: engine,
                root,
            },
        );
        Ok(defs)
    }

    /// Reload a previously loaded file with its recorded sandbox root.
    pub async fn reload_file(&self, path: &Path) -> Result<Vec<MockDefinition>> {
        let root = dunce::canonicalize(path)
            .ok()
            .and_then(|c| self.scripts.get(&c).map(|s| s.root.clone()));
        self.load_file(path, root.as_deref()).await
    }

    /// Drop the engine for a removed file (frees its handlers).
    pub fn unload_file(&self, path: &Path) {
        if let Ok(canonical) = dunce::canonicalize(path) {
            self.scripts.remove(&canonical);
        } else {
            // Deleted files can no longer canonicalize; match by suffix.
            self.scripts
                .retain(|loaded, _| !loaded.ends_with(path) && loaded != path);
        }
    }
}
