//! A server on the loopback answers on both of its addresses.
#![cfg(feature = "server")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io;
use std::net::{Ipv6Addr, SocketAddr};

use ferrimock::server::Listeners;
use ferrimock::services::serve::{ServeInput, start};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The status line of what a server at `address` answers.
async fn status(address: impl Into<SocketAddr>) -> io::Result<String> {
    let mut stream = TcpStream::connect(address.into()).await?;
    let request = "GET /none HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n";
    stream.write_all(request.as_bytes()).await?;
    let mut text = String::new();
    stream.read_to_string(&mut text).await?;
    Ok(text.lines().next().unwrap_or_default().to_owned())
}

async fn has_ipv6() -> bool {
    TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.is_ok()
}

fn input(host: &str) -> ServeInput {
    ServeInput {
        port: 0,
        host: host.into(),
        ..ServeInput::default()
    }
}

#[tokio::test]
async fn the_loopback_is_served_on_both_addresses_until_it_is_shut_down() {
    for host in ["127.0.0.1", "localhost"] {
        let mut server = start(input(host)).await.expect("a server");
        assert_eq!(server.url, format!("http://{host}:{}", server.port));
        let four = SocketAddr::from(([127, 0, 0, 1], server.port));
        let six = SocketAddr::from((Ipv6Addr::LOCALHOST, server.port));
        assert_eq!(status(four).await.unwrap(), "HTTP/1.1 404 Not Found");
        if has_ipv6().await {
            assert_eq!(status(six).await.unwrap(), "HTTP/1.1 404 Not Found");
        }

        server.stop();
        for address in [four, six] {
            let mut is_open = true;
            for _ in 0..100 {
                is_open = TcpStream::connect(address).await.is_ok();
                if !is_open {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(!is_open, "{address} still listens");
        }
    }
}

#[tokio::test]
async fn an_ipv6_address_is_a_host() {
    if !has_ipv6().await {
        return;
    }
    for host in ["::1", "[::1]"] {
        let server = start(input(host)).await.expect("a server");
        assert_eq!(server.url, format!("http://[::1]:{}", server.port));
        let six = SocketAddr::from((Ipv6Addr::LOCALHOST, server.port));
        assert_eq!(status(six).await.unwrap(), "HTTP/1.1 404 Not Found");
    }
}

#[tokio::test]
async fn what_else_listens_on_ipv6_does_not_keep_it_from_starting() {
    if !has_ipv6().await {
        return;
    }
    let taken = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let port = taken.local_addr().unwrap().port();
    let listeners = Listeners::bind("localhost", port)
        .await
        .expect("IPv4 is free");
    assert_eq!(
        listeners.local_addr().unwrap(),
        SocketAddr::from(([127, 0, 0, 1], port))
    );
    assert_eq!(listeners.into_iter().count(), 1);
}
