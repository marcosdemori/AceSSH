//! Os tres tipos de tunel de ponta a ponta, contra um servidor SSH no proprio teste.

use std::collections::HashMap;
use std::sync::Arc;

use acessh_core::forward::ForwardKind;
use acessh_core::ssh::{HostKeyPolicy, SshSession};
use acessh_core::{Auth, HostConfig};
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{self, Msg, Server as _, Session};
use russh::Channel;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

#[derive(Clone)]
struct TestServer;

#[derive(Default)]
struct TestConn {
    forwards: HashMap<u32, JoinHandle<()>>,
}

impl server::Server for TestServer {
    type Handler = TestConn;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> TestConn {
        TestConn::default()
    }
}

impl server::Handler for TestConn {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        let target = TcpStream::connect((host, port as u16)).await;
        if let Ok(mut sock) = target {
            reply.accept().await;
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut sock, &mut channel.into_stream()).await;
            });
        }
        Ok(()) // destino fechado: largar `reply` recusa o canal
    }

    async fn tcpip_forward(&mut self, _: &str, port: &mut u32, session: &mut Session) -> Result<bool, Self::Error> {
        let listener = TcpListener::bind(("127.0.0.1", *port as u16)).await?;
        *port = listener.local_addr()?.port() as u32;
        let (handle, bound) = (session.handle(), *port);
        let task = tokio::spawn(async move {
            while let Ok((mut sock, peer)) = listener.accept().await {
                let ch = handle
                    .channel_open_forwarded_tcpip("localhost", bound, peer.ip().to_string(), peer.port() as u32)
                    .await;
                if let Ok(ch) = ch {
                    tokio::spawn(async move {
                        let _ = tokio::io::copy_bidirectional(&mut sock, &mut ch.into_stream()).await;
                    });
                }
            }
        });
        self.forwards.insert(bound, task);
        Ok(true)
    }

    async fn cancel_tcpip_forward(&mut self, _: &str, port: u32, _: &mut Session) -> Result<bool, Self::Error> {
        match self.forwards.remove(&port) {
            Some(task) => {
                task.abort();
                let _ = task.await; // so responde depois de a porta estar livre
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

/// Destino dos tuneis: devolve o que receber.
async fn echo() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = sock.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

async fn connect() -> SshSession {
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let config = Arc::new(server::Config { keys: vec![key], ..Default::default() });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = TestServer.run_on_socket(config, &listener).await;
    });
    let host = HostConfig { name: "teste".into(), host: "127.0.0.1".into(), port, user: "u".into(), auth: Auth::Password };
    SshSession::connect(&host, Some("senha-de-teste"), HostKeyPolicy::InsecureAcceptAny, None)
        .await
        .unwrap()
}

async fn round_trip(sock: &mut TcpStream) {
    sock.write_all(b"ping").await.unwrap();
    let mut got = [0u8; 4];
    sock.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"ping");
}

#[tokio::test]
async fn tunel_local() {
    let (session, target) = (connect().await, echo().await);
    let fwd = session.forward(ForwardKind::Local, 0, "127.0.0.1", target).await.unwrap();
    let port = fwd.bind_port;
    round_trip(&mut TcpStream::connect(("127.0.0.1", port)).await.unwrap()).await;
    fwd.stop().await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn tunel_remoto() {
    let (session, target) = (connect().await, echo().await);
    let fwd = session.forward(ForwardKind::Remote, 0, "127.0.0.1", target).await.unwrap();
    let port = fwd.bind_port;
    assert_ne!(port, 0);
    round_trip(&mut TcpStream::connect(("127.0.0.1", port)).await.unwrap()).await;
    fwd.stop().await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn tunel_dinamico_socks5() {
    let (session, target) = (connect().await, echo().await);
    let fwd = session.forward(ForwardKind::Dynamic, 0, "", 0).await.unwrap();
    let mut sock = TcpStream::connect(("127.0.0.1", fwd.bind_port)).await.unwrap();
    let mut req = vec![5u8, 1, 0, 5, 1, 0, 1, 127, 0, 0, 1];
    req.extend_from_slice(&target.to_be_bytes());
    sock.write_all(&req).await.unwrap();
    let mut reply = [0u8; 12]; // escolha do metodo (2) + resposta do CONNECT (10)
    sock.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply[..4], &[5, 0, 5, 0]);
    round_trip(&mut sock).await;
    fwd.stop().await;
}
