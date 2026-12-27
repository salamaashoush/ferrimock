//! `ws.link(url | RegExp)` registration plus the native `client`/`server`
//! objects a connection listener drives (MSW WebSocket shapes).

// A function of a script's takes its arguments and `Ctx` by value.
#![allow(clippy::needless_pass_by_value)]

use ferrijs::host::Saved;
use ferrijs::js::{
    Accessor, Class, Ctx, Exception, FromJs, Func, Function, Object, Opt, This, Value,
};
use tokio::sync::mpsc;

use super::handler::Handler;
use crate::scripting::slots::{ScriptMockKind, ScriptMockSpec, WsLinkClient, with_slots};
use crate::streaming::WsUpstreamCmd;
use crate::types::{WsFrame, WsOutbound};

fn value_to_frame<'js>(ctx: &Ctx<'js>, data: &Value<'js>) -> ferrijs::js::Result<WsFrame> {
    if let Some(s) = data.as_string() {
        return Ok(WsFrame::Text(s.to_string()?));
    }
    let is_blob = data.as_object().is_some_and(
        |object| matches!(object.get::<_, Value<'_>>("arrayBuffer"), Ok(read) if read.is_function()),
    );
    if is_blob
        && let Some(body) = ferrijs::web::Body::of(ctx, data)?
        && let ferrijs::web::Content::Bytes(bytes) = body.content
    {
        return Ok(WsFrame::Binary(bytes));
    }
    match ferrijs::js::Bytes::from_js(ctx, data.clone()) {
        Ok(bytes) => Ok(WsFrame::Binary(bytes.0.into())),
        Err(_) => Err(ferrijs::value::type_error(
            ctx,
            "WebSocket frames must be strings, ArrayBuffers, TypedArrays, or Blobs",
        )),
    }
}

/// The intercepted client connection (`connection.client`).
#[ferrijs::class(rename = "WebSocketClientConnection")]
pub struct WsClient {
    conn_id: u64,
    outbound: mpsc::UnboundedSender<WsOutbound>,
    url: String,
}

impl WsClient {
    pub fn new(conn_id: u64, outbound: mpsc::UnboundedSender<WsOutbound>, url: String) -> Self {
        Self {
            conn_id,
            outbound,
            url,
        }
    }
}

#[ferrijs::methods]
impl WsClient {
    #[js(get)]
    pub fn url(&self) -> String {
        self.url.clone()
    }

    #[js(get)]
    pub fn id(&self) -> String {
        format!("ws:{:x}", self.conn_id)
    }

    /// Send text (string) or binary (TypedArray/ArrayBuffer) to the client.
    pub fn send<'js>(&self, ctx: Ctx<'js>, data: Value<'js>) -> ferrijs::js::Result<()> {
        let frame = value_to_frame(&ctx, &data)?;
        let _ = self.outbound.send(WsOutbound::Frame(frame));
        Ok(())
    }

    pub fn close(
        &self,
        ctx: Ctx<'_>,
        code: Opt<Option<u16>>,
        reason: Opt<Option<String>>,
    ) -> ferrijs::js::Result<()> {
        if let Some(code) = code.0.flatten()
            && !(1000..=4999).contains(&code)
        {
            return Err(Exception::throw_range(
                &ctx,
                &format!("Invalid WebSocket close code: {code}"),
            ));
        }
        let _ = self.outbound.send(WsOutbound::Close {
            code: code.0.flatten(),
            reason: reason.0.flatten(),
        });
        Ok(())
    }

    /// `client.addEventListener('message' | 'close', listener)`.
    #[js(rename = "addEventListener")]
    pub fn add_event_listener<'js>(
        &self,
        ctx: Ctx<'js>,
        event: String,
        listener: Function<'js>,
    ) -> ferrijs::js::Result<()> {
        if event != "message" && event != "close" {
            return Err(Exception::throw_type(
                &ctx,
                "client events are 'message' and 'close'",
            ));
        }
        let persistent = Saved::save(&ctx, listener);
        with_slots(&ctx, |slots| {
            slots.add_ws_connection_listener(self.conn_id, &event, persistent);
        });
        Ok(())
    }
}

/// The real upstream connection (`connection.server`), idle until
/// `connect()` is called.
#[ferrijs::class(rename = "WebSocketServerConnection")]
pub struct WsServer {
    conn_id: u64,
    cmd: mpsc::UnboundedSender<WsUpstreamCmd>,
    can_connect: bool,
}

impl WsServer {
    pub fn new(conn_id: u64, cmd: mpsc::UnboundedSender<WsUpstreamCmd>, can_connect: bool) -> Self {
        Self {
            conn_id,
            cmd,
            can_connect,
        }
    }
}

#[ferrijs::methods]
impl WsServer {
    /// Dial the real server (the link's absolute URL) and start
    /// forwarding: upstream frames flow to the client unless a server
    /// `message` listener calls `event.preventDefault()`; client frames
    /// flow upstream unless a client `message` listener prevents it.
    pub fn connect(&self, ctx: Ctx<'_>) -> ferrijs::js::Result<()> {
        if !self.can_connect {
            return Err(Exception::throw_type(
                &ctx,
                "ws server.connect() needs an absolute link URL (ws://host/path) to know the real server, and a host that can connect to it",
            ));
        }
        let _ = self.cmd.send(WsUpstreamCmd::Connect);
        Ok(())
    }

    /// Send to the real server.
    pub fn send<'js>(&self, ctx: Ctx<'js>, data: Value<'js>) -> ferrijs::js::Result<()> {
        let frame = value_to_frame(&ctx, &data)?;
        let _ = self.cmd.send(WsUpstreamCmd::Send(frame));
        Ok(())
    }

    pub fn close(&self) {
        let _ = self.cmd.send(WsUpstreamCmd::Close);
    }

    /// `server.addEventListener('open' | 'message' | 'error' | 'close', listener)`.
    #[js(rename = "addEventListener")]
    pub fn add_event_listener<'js>(
        &self,
        ctx: Ctx<'js>,
        event: String,
        listener: Function<'js>,
    ) -> ferrijs::js::Result<()> {
        if !matches!(event.as_str(), "open" | "message" | "error" | "close") {
            return Err(Exception::throw_type(
                &ctx,
                "server events are 'open', 'message', 'error', and 'close'",
            ));
        }
        let persistent = Saved::save(&ctx, listener);
        let key = format!("server-{event}");
        with_slots(&ctx, |slots| {
            slots.add_ws_connection_listener(self.conn_id, &key, persistent);
        });
        Ok(())
    }
}

/// Which link a method was called on.
fn link_of<'js>(ctx: &Ctx<'js>, this: &Object<'js>) -> ferrijs::js::Result<u64> {
    let link: Option<String> = this.get("__ferrimockWsLink")?;
    link.and_then(|link| link.parse().ok()).ok_or_else(|| {
        Exception::throw_type(
            ctx,
            "the methods of a ws link must be called on it (const chat = ws.link(url); chat.addEventListener(...))",
        )
    })
}

fn link_clients<'js>(ctx: &Ctx<'js>, this: &Object<'js>) -> ferrijs::js::Result<Vec<WsLinkClient>> {
    let link = link_of(ctx, this)?;
    Ok(with_slots(ctx, |slots| slots.ws_link_clients(link)))
}

/// `link.clients`: the connected clients, in a `Set` as in MSW.
fn link_client_set<'js>(ctx: Ctx<'js>, this: This<Object<'js>>) -> ferrijs::js::Result<Value<'js>> {
    let clients = ferrijs::js::Array::new(ctx.clone())?;
    for (index, client) in link_clients(&ctx, &this.0)?.into_iter().enumerate() {
        let client = WsClient::new(client.connection, client.outbound, client.url);
        clients.set(index, Class::instance(ctx.clone(), client)?)?;
    }
    let set: ferrijs::js::Constructor<'js> = ctx.globals().get("Set")?;
    set.construct((clients,))
}

/// `link.broadcast(data)`.
fn link_broadcast<'js>(
    ctx: Ctx<'js>,
    this: This<Object<'js>>,
    data: Value<'js>,
) -> ferrijs::js::Result<()> {
    let frame = value_to_frame(&ctx, &data)?;
    for client in link_clients(&ctx, &this.0)? {
        let _ = client.outbound.send(WsOutbound::Frame(frame.clone()));
    }
    Ok(())
}

/// `link.broadcastExcept(client | clients, data)`.
fn link_broadcast_except<'js>(
    ctx: Ctx<'js>,
    this: This<Object<'js>>,
    except: Value<'js>,
    data: Value<'js>,
) -> ferrijs::js::Result<()> {
    let except: Vec<Value<'js>> = match except.as_array() {
        Some(clients) => clients.iter().collect::<ferrijs::js::Result<_>>()?,
        None => vec![except],
    };
    let except = except
        .iter()
        .map(|client| Ok(Class::<WsClient>::from_value(client)?.borrow().conn_id))
        .collect::<ferrijs::js::Result<Vec<u64>>>()?;
    let frame = value_to_frame(&ctx, &data)?;
    for client in link_clients(&ctx, &this.0)? {
        if !except.contains(&client.connection) {
            let _ = client.outbound.send(WsOutbound::Frame(frame.clone()));
        }
    }
    Ok(())
}

fn link_add_event_listener<'js>(
    ctx: Ctx<'js>,
    this: This<Object<'js>>,
    event: String,
    listener: Function<'js>,
) -> ferrijs::js::Result<Class<'js, Handler>> {
    if event != "connection" {
        return Err(Exception::throw_type(
            &ctx,
            "ws links only emit the 'connection' event",
        ));
    }
    let link_id = link_of(&ctx, &this.0)?;
    let listener = Saved::save(&ctx, listener);
    let spec = with_slots(&ctx, |slots| {
        let is_first = slots.add_ws_link_listener(link_id, listener.clone());
        let spec = slots.ws_link_path(link_id).map(|path| ScriptMockSpec {
            kind: ScriptMockKind::Ws { path },
            slot: link_id,
            once: false,
            is_generator: false,
        });
        if is_first && let Some(spec) = &spec {
            slots.push_spec(spec.clone());
        }
        spec
    });
    let spec = spec.ok_or_else(|| Exception::throw_type(&ctx, "the ws link is gone"))?;
    Handler::instance(&ctx, spec, listener)
}

fn ws_link<'js>(ctx: Ctx<'js>, url: Value<'js>) -> ferrijs::js::Result<Object<'js>> {
    let path = super::register::parse_path(url)?;
    let link_id = with_slots(&ctx, |slots| slots.new_ws_link(path));
    let link = Object::new(ctx)?;
    link.set("__ferrimockWsLink", link_id.to_string())?;
    link.set("addEventListener", Func::from(link_add_event_listener))?;
    link.set("broadcast", Func::from(link_broadcast))?;
    link.set("broadcastExcept", Func::from(link_broadcast_except))?;
    link.prop("clients", Accessor::from(link_client_set))?;
    Ok(link)
}

pub fn install(ctx: &Ctx<'_>) -> ferrijs::js::Result<()> {
    Class::<WsClient>::define(&ctx.globals())?;
    Class::<WsServer>::define(&ctx.globals())?;
    let ws = Object::new(ctx.clone())?;
    ws.set("link", Func::from(ws_link))?;
    ctx.globals().set("ws", ws)?;
    Ok(())
}
