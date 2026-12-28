//! Forward HTTP/HTTPS proxy listener (`Method::CONNECT` MITM & blind TCP
//! tunneling + absolute-form HTTP forwarding).
//!
//! Runs directly on Hyper's `auto::Builder` so `CONNECT authority:port`
//! upgrades and absolute-form `GET http://host/path` request lines reach our
//! handler intact without being rewritten or rejected by a path router.

use super::ca::normalize_cert_host;
use super::config::{MitmPolicy, Target, VcrMode};
use super::forward::{self, ClientInfo};
use super::state::ProxyState;
use super::websocket;
use axum::body::Body;
use axum::response::{IntoResponse, Response};
use http::header::{self, HeaderName, HeaderValue};
use http::{Method, Request, StatusCode, Uri};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};

const PROXY_CONNECTION: HeaderName = HeaderName::from_static("proxy-connection");

/// Run the forward-capable Hyper listener until `shutdown`.
pub(super) async fn serve(
    listener: TcpListener,
    state: Arc<ProxyState>,
    outer_tls: Option<Arc<rustls::ServerConfig>>,
    shutdown: impl Future<Output = ()>,
) {
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        let accepted = tokio::select! {
            result = listener.accept() => result,
            () = &mut shutdown => break,
        };

        let (stream, peer) = match accepted {
            Ok(pair) => pair,
            Err(error) => {
                tracing::debug!("forward proxy accept error: {error}");
                continue;
            }
        };

        let _ = stream.set_nodelay(true);
        let state = Arc::clone(&state);
        let outer_tls = outer_tls.as_ref().map(Arc::clone);

        tokio::spawn(async move {
            serve_outer_connection(stream, peer, state, outer_tls).await;
        });
    }
}

async fn serve_outer_connection(
    stream: TcpStream,
    peer: SocketAddr,
    state: Arc<ProxyState>,
    outer_tls: Option<Arc<rustls::ServerConfig>>,
) {
    let is_tls = outer_tls.is_some();
    let service = service_fn(move |req: Request<Incoming>| {
        let state = Arc::clone(&state);
        async move {
            let response = handle_outer_request(&state, req, peer, is_tls).await;
            Ok::<_, Infallible>(response)
        }
    });

    let builder = auto::Builder::new(TokioExecutor::new());

    if let Some(tls_config) = outer_tls {
        let acceptor = tokio_rustls::TlsAcceptor::from(tls_config);
        let tls_stream = match acceptor.accept(stream).await {
            Ok(s) => s,
            Err(error) => {
                tracing::debug!("proxy listener TLS handshake failed from {peer}: {error}");
                return;
            }
        };
        if let Err(error) = builder
            .serve_connection_with_upgrades(TokioIo::new(tls_stream), service)
            .await
        {
            tracing::debug!("proxy TLS connection error from {peer}: {error}");
        }
    } else if let Err(error) = builder
        .serve_connection_with_upgrades(TokioIo::new(stream), service)
        .await
    {
        tracing::debug!("proxy connection error from {peer}: {error}");
    }
}

/// Handle one request arriving on the outer proxy port:
/// - `CONNECT host:port`: selective/all/off TLS MITM vs blind TCP tunnel
/// - Absolute-form HTTP (`GET http://host/path`): normalize to origin-form and forward
/// - Origin-form HTTP (`GET /path`): regular reverse-proxy path
async fn handle_outer_request(
    state: &Arc<ProxyState>,
    req: Request<Incoming>,
    peer: SocketAddr,
    outer_tls: bool,
) -> Response {
    if req.method() == Method::CONNECT {
        return handle_connect(state, req, peer).await;
    }

    let (mut parts, incoming) = req.into_parts();
    parts.headers.remove(&PROXY_CONNECTION);

    let forward_target = if parts.uri.scheme().is_some() && parts.uri.authority().is_some() {
        match extract_absolute_target(&parts.uri) {
            Ok((target, origin_uri)) => {
                if !parts.headers.contains_key(header::HOST)
                    && let Ok(val) = HeaderValue::from_str(target.authority.as_str())
                {
                    parts.headers.insert(header::HOST, val);
                }
                parts.uri = origin_uri;
                Some(target)
            }
            Err(message) => return plain_error(StatusCode::BAD_REQUEST, &message),
        }
    } else {
        None
    };

    let axum_req = Request::from_parts(parts, Body::new(incoming));
    let client = ClientInfo {
        ip: Some(peer.ip()),
        tls: outer_tls,
    };
    dispatch_request(state, axum_req, client, forward_target).await
}

/// Handle an HTTP `CONNECT authority:port` tunnel request.
async fn handle_connect(
    state: &Arc<ProxyState>,
    req: Request<Incoming>,
    peer: SocketAddr,
) -> Response {
    let Some(authority) = parse_connect_authority(req.uri()) else {
        return plain_error(
            StatusCode::BAD_REQUEST,
            "CONNECT request requires a valid host:port authority",
        );
    };

    let host = normalize_cert_host(authority.host());
    let port = authority.port_u16().unwrap_or(443);

    if should_mitm(state, &host, authority.as_str()) {
        handle_connect_mitm(state, req, peer, authority, &host)
    } else {
        handle_connect_tunnel(state, req, &host, port).await
    }
}

/// Decide whether a `CONNECT` tunnel to `host`/`authority` should be TLS
/// MITM-decrypted or blindly TCP-relayed.
pub fn should_mitm(state: &ProxyState, host: &str, authority: &str) -> bool {
    if state.is_mitm_bypassed(host) || state.is_mitm_bypassed(authority) {
        return false;
    }

    match state.config.forward.mitm {
        MitmPolicy::Off => false,
        MitmPolicy::All => true,
        MitmPolicy::Selective => {
            if state.recorder().is_some()
                || matches!(
                    state.config.vcr,
                    VcrMode::ReplayStrict | VcrMode::RecordNew | VcrMode::RecordAll
                )
            {
                return true;
            }
            state.matcher.as_ref().is_some_and(|matcher| {
                let scope = matcher.registry().intercept_scope();
                scope.matches_host(authority) || scope.matches_host(host)
            })
        }
    }
}

/// Respond `200 OK`, upgrade, terminate TLS with a minted leaf cert from
/// [`super::ca::MitmCa`], and serve inner HTTP/1.1 + HTTP/2 + SSE + WS into
/// the proxy pipeline.
fn handle_connect_mitm(
    state: &Arc<ProxyState>,
    req: Request<Incoming>,
    peer: SocketAddr,
    authority: http::uri::Authority,
    host: &str,
) -> Response {
    let Some(ca) = state.mitm_ca() else {
        return plain_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "MITM requested but no Root CA is initialized",
        );
    };

    let server_config = match ca.cert_for_host(host) {
        Ok(cfg) => cfg,
        Err(error) => {
            return plain_error(
                StatusCode::BAD_GATEWAY,
                &format!("failed to mint MITM certificate for '{host}': {error}"),
            );
        }
    };

    let forward_target = Target {
        scheme: http::uri::Scheme::HTTPS,
        authority: authority.clone(),
        base_path: String::new(),
    };
    let state = Arc::clone(state);

    tokio::spawn(async move {
        let upgraded = match hyper::upgrade::on(req).await {
            Ok(upgraded) => upgraded,
            Err(error) => {
                tracing::debug!("CONNECT MITM upgrade failed for {authority}: {error}");
                return;
            }
        };

        let acceptor = tokio_rustls::TlsAcceptor::from(server_config);
        let tls_stream = match acceptor.accept(TokioIo::new(upgraded)).await {
            Ok(stream) => stream,
            Err(error) => {
                tracing::debug!("CONNECT MITM TLS handshake failed for {authority}: {error}");
                return;
            }
        };

        let inner_service = service_fn(move |inner_req: Request<Incoming>| {
            let state = Arc::clone(&state);
            let forward_target = forward_target.clone();
            async move {
                let response =
                    handle_mitm_inner_request(&state, inner_req, peer, forward_target).await;
                Ok::<_, Infallible>(response)
            }
        });

        let builder = auto::Builder::new(TokioExecutor::new());
        if let Err(error) = builder
            .serve_connection_with_upgrades(TokioIo::new(tls_stream), inner_service)
            .await
        {
            tracing::debug!("CONNECT MITM inner HTTP error for {authority}: {error}");
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::OK.into_response())
}

/// Normalize one decrypted inner request (HTTP/1.1 or HTTP/2) arriving inside
/// a MITM TLS tunnel and dispatch it into the proxy pipeline.
async fn handle_mitm_inner_request(
    state: &Arc<ProxyState>,
    req: Request<Incoming>,
    peer: SocketAddr,
    forward_target: Target,
) -> Response {
    let (mut parts, incoming) = req.into_parts();

    // HTTP/2 carries the host in `:authority` (populated on `parts.uri`) rather
    // than a `Host` header. Ensure `Host` is always present so host matchers,
    // `matcher.explain()`, templates, and recordings see the real authority.
    let authority_str = parts
        .uri
        .authority()
        .map_or_else(
            || forward_target.authority.as_str(),
            http::uri::Authority::as_str,
        )
        .to_string();

    if !parts.headers.contains_key(header::HOST)
        && let Ok(val) = HeaderValue::from_str(&authority_str)
    {
        parts.headers.insert(header::HOST, val);
    }

    // Normalize absolute/h2 URI to origin-form path + query while preserving
    // the full destination in `forward_target`.
    if parts.uri.scheme().is_some() || parts.uri.authority().is_some() {
        let pq = parts
            .uri
            .path_and_query()
            .map_or("/", http::uri::PathAndQuery::as_str);
        if let Ok(origin_uri) = pq.parse::<Uri>() {
            parts.uri = origin_uri;
        }
    }

    let axum_req = Request::from_parts(parts, Body::new(incoming));
    let client = ClientInfo {
        ip: Some(peer.ip()),
        tls: true,
    };
    dispatch_request(state, axum_req, client, Some(forward_target)).await
}

/// Blind TCP tunnel: connect directly to `(host, port)`, answer `200 OK`, and
/// copy encrypted bytes bidirectionally with ZERO TLS inspection.
async fn handle_connect_tunnel(
    state: &Arc<ProxyState>,
    req: Request<Incoming>,
    host: &str,
    port: u16,
) -> Response {
    let connect_fut = TcpStream::connect((host, port));
    let upstream = match state.config.upstream.connect_timeout {
        Some(limit) => match tokio::time::timeout(limit, connect_fut).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                return plain_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("CONNECT tunnel to {host}:{port} failed: {error}"),
                );
            }
            Err(_) => {
                return plain_error(
                    StatusCode::GATEWAY_TIMEOUT,
                    &format!("CONNECT tunnel to {host}:{port} timed out"),
                );
            }
        },
        None => match connect_fut.await {
            Ok(stream) => stream,
            Err(error) => {
                return plain_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("CONNECT tunnel to {host}:{port} failed: {error}"),
                );
            }
        },
    };

    let _ = upstream.set_nodelay(true);

    let host_owned = host.to_string();
    tokio::spawn(async move {
        let mut upstream = upstream;
        let upgraded = match hyper::upgrade::on(req).await {
            Ok(upgraded) => upgraded,
            Err(error) => {
                tracing::debug!("CONNECT tunnel upgrade failed for {host_owned}:{port}: {error}");
                return;
            }
        };
        let mut client_io = TokioIo::new(upgraded);
        if let Err(error) = tokio::io::copy_bidirectional(&mut client_io, &mut upstream).await {
            tracing::debug!("CONNECT tunnel closed for {host_owned}:{port}: {error}");
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::OK.into_response())
}

async fn dispatch_request(
    state: &Arc<ProxyState>,
    request: Request<Body>,
    client: ClientInfo,
    forward_target: Option<Target>,
) -> Response {
    if websocket::is_upgrade(&request) {
        websocket::handle(state, request, client.tls, forward_target).await
    } else {
        forward::handle(state, request, client, forward_target).await
    }
}

fn parse_connect_authority(uri: &Uri) -> Option<http::uri::Authority> {
    if let Some(authority) = uri.authority() {
        return Some(authority.clone());
    }
    uri.to_string().parse::<http::uri::Authority>().ok()
}

fn extract_absolute_target(uri: &Uri) -> Result<(Target, Uri), String> {
    let scheme = uri
        .scheme()
        .cloned()
        .ok_or_else(|| "missing URI scheme in forward proxy request".to_string())?;
    if scheme != http::uri::Scheme::HTTP && scheme != http::uri::Scheme::HTTPS {
        return Err(format!(
            "unsupported forward proxy scheme '{scheme}'; only http and https are supported"
        ));
    }
    let authority = uri
        .authority()
        .cloned()
        .ok_or_else(|| "missing URI authority in forward proxy request".to_string())?;
    let origin_str = uri
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str);
    let origin_uri = origin_str
        .parse::<Uri>()
        .map_err(|e| format!("invalid request path '{origin_str}': {e}"))?;

    Ok((
        Target {
            scheme,
            authority,
            base_path: String::new(),
        },
        origin_uri,
    ))
}

fn plain_error(status: StatusCode, message: &str) -> Response {
    forward::error_json(status, &serde_json::json!({ "error": message }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::engine::{MockMatcher, MockRegistry};
    use crate::proxy::config::{ForwardProxyConfig, ProxyConfig};

    #[tokio::test]
    async fn selective_mitm_only_decrypts_hosts_in_intercept_scope() {
        let registry = MockRegistry::new();
        registry
            .load_yaml_str(
                r"
mocks:
  - id: openai
    match:
      method: POST
      host: api.nonexistent.invalid
      url: /v1/chat/completions
    response:
      json: { ok: true }
",
            )
            .await
            .unwrap();

        let config = ProxyConfig {
            forward: ForwardProxyConfig {
                enabled: true,
                mitm: MitmPolicy::Selective,
                ca_dir: None,
                bypass_hosts: vec!["*.bypassed.local".to_string()],
            },
            ..ProxyConfig::default()
        };
        let state = ProxyState::new(config, Some(MockMatcher::new(registry))).unwrap();

        assert!(should_mitm(
            &state,
            "api.nonexistent.invalid",
            "api.nonexistent.invalid:443"
        ));
        assert!(!should_mitm(&state, "127.0.0.1", "127.0.0.1:8443"));
        assert!(!should_mitm(
            &state,
            "other.example.com",
            "other.example.com:443"
        ));
        assert!(!should_mitm(
            &state,
            "sub.bypassed.local",
            "sub.bypassed.local:443"
        ));
    }

    #[test]
    fn bypass_hosts_override_mitm_all() {
        let config = ProxyConfig {
            forward: ForwardProxyConfig {
                enabled: true,
                mitm: MitmPolicy::All,
                ca_dir: None,
                bypass_hosts: vec!["bank.example.com".to_string(), "*.corp.local".to_string()],
            },
            ..ProxyConfig::default()
        };
        let state = ProxyState::new(config, None).unwrap();

        assert!(should_mitm(
            &state,
            "api.example.com",
            "api.example.com:443"
        ));
        assert!(!should_mitm(
            &state,
            "bank.example.com",
            "bank.example.com:443"
        ));
        assert!(!should_mitm(
            &state,
            "auth.corp.local",
            "auth.corp.local:443"
        ));
    }

    #[test]
    fn mitm_off_never_decrypts() {
        let config = ProxyConfig {
            forward: ForwardProxyConfig {
                enabled: true,
                mitm: MitmPolicy::Off,
                ca_dir: None,
                bypass_hosts: Vec::new(),
            },
            ..ProxyConfig::default()
        };
        let state = ProxyState::new(config, None).unwrap();
        assert!(!should_mitm(
            &state,
            "api.example.com",
            "api.example.com:443"
        ));
    }
}
