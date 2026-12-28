//! VM-side storage for script handler functions and the mock specs a
//! script file registers while it evaluates.
//!
//! JS handler functions never leave the VM: `http.get(path, fn)` persists
//! the function here and records a [`ScriptMockSpec`] carrying its slot
//! id. The loader drains the specs after module evaluation and builds
//! [`crate::types::MockDefinition`]s whose bridge closures re-enter the
//! VM by slot id.
//!
//! Single-threaded VM, so never a `Mutex`.

use ferrijs::host::Saved;
use ferrijs::js::{Ctx, Function, Object, Value};
use rustc_hash::FxHashMap;

/// URL pattern a script registered: an Express-style/glob/exact string,
/// or a JS RegExp (carried as source + the flags relevant to matching).
#[derive(Debug, Clone)]
pub enum ScriptPath {
    Pattern(String),
    Regex {
        source: String,
        /// JS RegExp flags, filtered to the ones the regex crate can
        /// honor as inline flags (`i`, `m`, `s`).
        flags: String,
    },
}

/// GraphQL operation-name predicate: exact string or JS RegExp.
#[derive(Debug, Clone)]
pub enum ScriptGraphQLName {
    Exact(String),
    Regex { source: String, flags: String },
}

/// MCP capability target registered by `mcp.tool`, `mcp.resource`, `mcp.prompt`, `mcp.method`.
#[derive(Debug, Clone)]
pub enum ScriptMcpTarget {
    Tool(ScriptGraphQLName),
    Resource(String),
    Prompt(ScriptGraphQLName),
    Method(ScriptGraphQLName),
}

/// Optional MCP capability metadata passed in the 3rd options argument of `mcp.*`.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ScriptMcpCatalogMeta {
    pub description: Option<String>,
    pub title: Option<String>,
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub input_schema: Option<serde_json::Value>,
    pub output_schema: Option<serde_json::Value>,
    pub arguments: Option<serde_json::Value>,
}

/// Optional AI request matcher filters passed to `ai.openai.chat`, `ai.anthropic.messages`, etc.
#[derive(Debug, Clone, Default)]
pub struct ScriptAiFilter {
    pub model: Option<String>,
    pub prompt: Option<String>,
    pub system: Option<String>,
    pub tool_result: Option<String>,
    pub has_tool_result: Option<bool>,
    pub stream: Option<bool>,
}

/// How a registered handler should be matched.
#[derive(Debug, Clone)]
pub enum ScriptMockKind {
    /// HTTP method (None = all methods) + path pattern.
    Http {
        method: Option<String>,
        path: ScriptPath,
    },
    /// GraphQL query/mutation by operation name, optionally scoped to an
    /// endpoint URL (`graphql.link`).
    GraphQL {
        operation_type: ScriptGraphQLOp,
        operation_name: Option<ScriptGraphQLName>,
        endpoint: Option<String>,
    },
    /// First-class MCP capability handler (`mcp.tool`, `mcp.resource`, `mcp.prompt`, `mcp.method`).
    Mcp {
        target: ScriptMcpTarget,
        endpoint: Option<String>,
        meta: Option<Box<ScriptMcpCatalogMeta>>,
        id: Option<String>,
    },
    /// First-class AI / LLM protocol handler (`ai.openai.{chat,responses}`, `ai.anthropic.messages`, `ai.gemini.generate`).
    Ai {
        protocol: crate::config::ai::AiProtocol,
        filter: Box<ScriptAiFilter>,
        endpoint: Option<String>,
        id: Option<String>,
    },
    /// Server-Sent Events resolver (`sse(path, resolver)`).
    Sse { path: ScriptPath },
    /// Mocks that need no function of the script (`serve`).
    Ready(std::sync::Arc<crate::types::MockDefinition>),
    /// WebSocket link (`ws.link(url | RegExp)`); the slot id is the link
    /// id whose connection listeners live in the link table.
    Ws { path: ScriptPath },
}

impl ScriptMockKind {
    /// Whether its URL is a path, which says nothing of the host.
    pub(super) fn is_relative(&self) -> bool {
        match self {
            Self::Http { path, .. } | Self::Sse { path } | Self::Ws { path } => {
                matches!(path, ScriptPath::Pattern(url) if url.starts_with('/'))
            }
            Self::Ready(mock) => mock.request.host.is_none(),
            Self::GraphQL { .. } | Self::Mcp { .. } | Self::Ai { .. } => false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ScriptGraphQLOp {
    Query,
    Mutation,
    Any,
}

/// One `http.*`/`graphql.*` registration made during module evaluation.
#[derive(Debug, Clone)]
pub struct ScriptMockSpec {
    pub kind: ScriptMockKind,
    pub slot: u64,
    /// After how many answers it is used up.
    pub times: Option<u32>,
    /// Resolver is a (async) generator function: each request advances
    /// its iterator; after exhaustion the last value repeats (MSW).
    pub is_generator: bool,
}

/// Per-connection WebSocket event listeners (client + upstream server).
#[derive(Default)]
pub struct WsConnListeners {
    pub message: Vec<Saved<Function<'static>>>,
    pub close: Vec<Saved<Function<'static>>>,
    pub server_open: Vec<Saved<Function<'static>>>,
    pub server_message: Vec<Saved<Function<'static>>>,
    pub server_error: Vec<Saved<Function<'static>>>,
    pub server_close: Vec<Saved<Function<'static>>>,
}

/// One `ws.link(...)` registration: its URL predicate plus the
/// connection listeners attached so far.
pub struct WsLink {
    pub path: ScriptPath,
    listeners: Vec<Saved<Function<'static>>>,
    /// The link a script has, whose `clients` those of this one are.
    origin: u64,
}

/// A client that is connected to a link.
#[derive(Clone)]
pub struct WsLinkClient {
    pub connection: u64,
    pub outbound: tokio::sync::mpsc::UnboundedSender<crate::types::WsOutbound>,
    pub url: String,
}

#[derive(Default)]
pub struct HandlerSlots {
    handlers: FxHashMap<u64, Saved<Function<'static>>>,
    /// Live iterator per generator-resolver slot (created on first request).
    iterators: FxHashMap<u64, Saved<Object<'static>>>,
    /// Last non-undefined value a generator yielded (repeats after `done`).
    last_values: FxHashMap<u64, Saved<Value<'static>>>,
    /// Connection listeners per `ws.link` (keyed by link slot id).
    ws_links: FxHashMap<u64, WsLink>,
    /// Client/server event listeners per live WebSocket connection.
    ws_connections: FxHashMap<u64, WsConnListeners>,
    /// Upstream EventSource listeners per live SSE connection, keyed by
    /// event type (`open`, `error`, or a frame's event name).
    sse_connections: FxHashMap<u64, FxHashMap<String, Vec<Saved<Function<'static>>>>>,
    /// The connected clients of each link a script has, in the order they came.
    ws_clients: FxHashMap<u64, Vec<WsLinkClient>>,
    /// Bodies that a response has yet to read, by a number of their own.
    streams: FxHashMap<u64, Saved<Value<'static>>>,
    next_slot: u64,
    next_connection: u64,
    specs: Vec<ScriptMockSpec>,
}

impl HandlerSlots {
    pub fn insert(&mut self, handler: Saved<Function<'static>>) -> u64 {
        let slot = self.next_slot;
        self.next_slot += 1;
        self.handlers.insert(slot, handler);
        slot
    }

    pub fn get(&self, slot: u64) -> Option<Saved<Function<'static>>> {
        self.handlers.get(&slot).cloned()
    }

    pub fn iterator(&self, slot: u64) -> Option<Saved<Object<'static>>> {
        self.iterators.get(&slot).cloned()
    }

    pub fn set_iterator(&mut self, slot: u64, iterator: Saved<Object<'static>>) {
        self.iterators.insert(slot, iterator);
    }

    pub fn last_value(&self, slot: u64) -> Option<Saved<Value<'static>>> {
        self.last_values.get(&slot).cloned()
    }

    pub fn set_last_value(&mut self, slot: u64, value: Saved<Value<'static>>) {
        self.last_values.insert(slot, value);
    }

    /// A number for a mock that has no function.
    pub fn number(&mut self) -> u64 {
        let slot = self.next_slot;
        self.next_slot += 1;
        slot
    }

    pub fn push_spec(&mut self, spec: ScriptMockSpec) {
        self.specs.push(spec);
    }

    /// A handler that a host took is not to answer by itself as well.
    pub fn forget_spec(&mut self, slot: u64) {
        self.specs.retain(|spec| spec.slot != slot);
    }

    /// Have `handler` in `slot` again, where it was let go of.
    pub fn keep(&mut self, slot: u64, handler: &Saved<Function<'static>>) {
        self.handlers.entry(slot).or_insert_with(|| handler.clone());
        self.next_slot = self.next_slot.max(slot + 1);
    }

    pub fn drain_specs(&mut self) -> Vec<ScriptMockSpec> {
        std::mem::take(&mut self.specs)
    }

    /// Allocate a `ws.link` id (shares the slot counter so link ids and
    /// handler slots never collide in specs).
    pub fn new_ws_link(&mut self, path: ScriptPath) -> u64 {
        self.new_ws_link_of(path, self.next_slot)
    }

    /// A link whose clients are those of `origin`.
    pub fn new_ws_link_of(&mut self, path: ScriptPath, origin: u64) -> u64 {
        let id = self.next_slot;
        self.next_slot += 1;
        self.ws_links.insert(
            id,
            WsLink {
                path,
                listeners: Vec::new(),
                origin,
            },
        );
        id
    }

    pub fn ws_link_path(&self, link: u64) -> Option<ScriptPath> {
        self.ws_links.get(&link).map(|l| l.path.clone())
    }

    /// Returns true when this is the link's first connection listener
    /// (the caller registers the mock spec exactly once per link).
    pub fn add_ws_link_listener(&mut self, link: u64, listener: Saved<Function<'static>>) -> bool {
        let Some(entry) = self.ws_links.get_mut(&link) else {
            return false;
        };
        entry.listeners.push(listener);
        entry.listeners.len() == 1
    }

    pub fn ws_link_listeners(&self, link: u64) -> Vec<Saved<Function<'static>>> {
        self.ws_links
            .get(&link)
            .map_or_default(|l| l.listeners.clone())
    }

    /// A client has connected to `link`.
    pub fn join_ws_link(&mut self, link: u64, client: WsLinkClient) {
        let origin = self.ws_links.get(&link).map_or(link, |link| link.origin);
        self.ws_clients.entry(origin).or_default().push(client);
    }

    pub fn ws_link_clients(&self, link: u64) -> Vec<WsLinkClient> {
        self.ws_clients.get(&link).cloned().unwrap_or_default()
    }

    pub fn new_ws_connection(&mut self) -> u64 {
        let id = self.next_connection;
        self.next_connection += 1;
        self.ws_connections.insert(id, WsConnListeners::default());
        id
    }

    pub fn add_ws_connection_listener(
        &mut self,
        connection: u64,
        event: &str,
        listener: Saved<Function<'static>>,
    ) {
        if let Some(entry) = self.ws_connections.get_mut(&connection) {
            match event {
                "message" => entry.message.push(listener),
                "close" => entry.close.push(listener),
                "server-open" => entry.server_open.push(listener),
                "server-message" => entry.server_message.push(listener),
                "server-error" => entry.server_error.push(listener),
                "server-close" => entry.server_close.push(listener),
                _ => {}
            }
        }
    }

    pub fn ws_connection_listeners(
        &self,
        connection: u64,
        event: &str,
    ) -> Vec<Saved<Function<'static>>> {
        self.ws_connections
            .get(&connection)
            .map_or_default(|entry| match event {
                "message" => entry.message.clone(),
                "close" => entry.close.clone(),
                "server-open" => entry.server_open.clone(),
                "server-message" => entry.server_message.clone(),
                "server-error" => entry.server_error.clone(),
                "server-close" => entry.server_close.clone(),
                _ => Vec::new(),
            })
    }

    /// Drop a closed connection's listeners (Persistent leak guard).
    pub fn remove_ws_connection(&mut self, connection: u64) {
        self.ws_connections.remove(&connection);
        self.ws_clients.retain(|_, clients| {
            clients.retain(|client| client.connection != connection);
            !clients.is_empty()
        });
    }

    /// Keep the stream of a body until its response is on its way. What is kept here
    /// has a number that may go to another thread, and it has not.
    pub fn keep_stream(&mut self, stream: Saved<Value<'static>>) -> u64 {
        let id = self.next_connection;
        self.next_connection += 1;
        self.streams.insert(id, stream);
        id
    }

    pub fn take_stream(&mut self, id: u64) -> Option<Saved<Value<'static>>> {
        self.streams.remove(&id)
    }

    /// Allocate an SSE connection id (shared counter with WS connections).
    pub fn new_sse_connection(&mut self) -> u64 {
        let id = self.next_connection;
        self.next_connection += 1;
        self.sse_connections.insert(id, FxHashMap::default());
        id
    }

    /// Register a listener on an SSE connection's upstream source.
    /// `event` is `open`, `error`, or a frame's event name (`message`
    /// for unnamed frames) — EventSource dispatch semantics.
    pub fn add_sse_listener(
        &mut self,
        connection: u64,
        event: &str,
        listener: Saved<Function<'static>>,
    ) {
        if let Some(entry) = self.sse_connections.get_mut(&connection) {
            entry.entry(event.to_string()).or_default().push(listener);
        }
    }

    pub fn sse_listeners(&self, connection: u64, event: &str) -> Vec<Saved<Function<'static>>> {
        self.sse_connections
            .get(&connection)
            .and_then(|entry| entry.get(event).cloned())
            .unwrap_or_default()
    }

    /// Drop a closed SSE connection's listeners (Persistent leak guard).
    pub fn remove_sse_connection(&mut self, connection: u64) {
        self.sse_connections.remove(&connection);
    }
}

pub fn with_slots<R>(ctx: &Ctx<'_>, f: impl FnOnce(&mut HandlerSlots) -> R) -> R {
    ferrijs::host::with_or_default(ctx, f)
}
