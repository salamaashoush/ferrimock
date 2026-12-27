//! Where a server of ferrimock listens.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use tokio::net::{TcpListener, lookup_host};

/// How often a port that the system chose may turn out to be taken on the other address.
const ATTEMPTS: usize = 8;

/// The sockets of one server, all on the same port.
///
/// A URL with `localhost` ends up at `127.0.0.1` or at `::1`, whichever the client tries
/// first, and not every client goes on to the other. So a server on the loopback listens on
/// both. Any other address is listened to alone.
#[derive(Debug)]
pub struct Listeners {
    first: TcpListener,
    other: Option<TcpListener>,
}

impl Listeners {
    /// Listen on a host name or address. A name that has several is taken by its IPv4 one.
    ///
    /// # Errors
    ///
    /// When the host has no address, or it cannot be listened to.
    pub async fn bind(host: &str, port: u16) -> io::Result<Self> {
        // As a URL has an IPv6 address.
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        let mut found: Vec<_> = lookup_host((host, port)).await?.collect();
        found.sort_by_key(SocketAddr::is_ipv6);
        let address = found.first().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("{host} has no address"))
        })?;
        Self::at(*address).await
    }

    /// Listen on an address.
    ///
    /// # Errors
    ///
    /// When it cannot be listened to.
    pub async fn at(address: SocketAddr) -> io::Result<Self> {
        let mut attempts = if address.port() == 0 { ATTEMPTS } else { 1 };
        loop {
            attempts -= 1;
            let first = TcpListener::bind(address).await?;
            if address.ip() != Ipv4Addr::LOCALHOST {
                return Ok(first.into());
            }
            let port = first.local_addr()?.port();
            match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
                Ok(other) => {
                    return Ok(Self {
                        first,
                        other: Some(other),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                    if attempts > 0 {
                        continue;
                    }
                    tracing::warn!(
                        "something else listens on [::1]:{port}, and may answer http://localhost:{port}"
                    );
                    return Ok(first.into());
                }
                // A machine without IPv6 has no client that would try it.
                Err(error) => {
                    tracing::debug!("not listening on [::1]:{port}: {error}");
                    return Ok(first.into());
                }
            }
        }
    }

    /// The address asked for, with the port that it got.
    ///
    /// # Errors
    ///
    /// When the system does not say.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.first.local_addr()
    }
}

impl From<TcpListener> for Listeners {
    fn from(first: TcpListener) -> Self {
        Self { first, other: None }
    }
}

impl IntoIterator for Listeners {
    type Item = TcpListener;
    type IntoIter =
        std::iter::Chain<std::iter::Once<TcpListener>, std::option::IntoIter<TcpListener>>;

    fn into_iter(self) -> Self::IntoIter {
        std::iter::once(self.first).chain(self.other)
    }
}
