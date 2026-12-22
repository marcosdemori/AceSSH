//! chmod pelo SFTP: confere o pedido que chega a um servidor SFTP no proprio teste.

use std::sync::{Arc, Mutex};

use acessh_core::ssh::{HostKeyPolicy, SshSession};
use acessh_core::{Auth, HostConfig};
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{self, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{FileAttributes, SftpString, Status, StatusCode};
use tokio::net::TcpListener;

type Seen = Arc<Mutex<Vec<(String, Option<u32>, Option<u64>)>>>;

struct Files(Seen);

impl russh_sftp::server::Handler for Files {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn setstat(&mut self, id: u32, path: SftpString, attrs: FileAttributes) -> Result<Status, StatusCode> {
        self.0.lock().unwrap().push((path.to_string(), attrs.permissions, attrs.size));
        Ok(Status { id, status_code: StatusCode::Ok, error_message: String::new(), language_tag: String::new() })
    }
}

#[derive(Clone)]
struct TestServer(Seen);

struct TestConn {
    seen: Seen,
    channel: Option<Channel<Msg>>,
}

impl server::Server for TestServer {
    type Handler = TestConn;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> TestConn {
        TestConn { seen: self.0.clone(), channel: None }
    }
}

impl server::Handler for TestConn {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channel = Some(channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        if let (true, Some(channel)) = (name == "sftp", self.channel.take()) {
            session.channel_success(id)?;
            tokio::spawn(russh_sftp::server::run(channel.into_stream(), Files(self.seen.clone())));
        }
        Ok(())
    }
}

#[tokio::test]
async fn chmod_envia_so_as_permissoes() {
    let seen = Seen::default();
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let config = Arc::new(server::Config { keys: vec![key], ..Default::default() });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut server = TestServer(seen.clone());
    tokio::spawn(async move {
        let _ = server.run_on_socket(config, &listener).await;
    });
    let host = HostConfig { name: "teste".into(), host: "127.0.0.1".into(), port, user: "u".into(), auth: Auth::Password };
    let session = SshSession::connect(&host, Some("senha-de-teste"), HostKeyPolicy::InsecureAcceptAny, None)
        .await
        .unwrap();

    let sftp = session.open_sftp().await.unwrap();
    sftp.chmod("/srv/app.sh", 0o750).await.unwrap();
    assert!(sftp.chmod("/srv/app.sh", 0o10000).await.is_err());

    // Nada de tamanho junto: um `size` no pedido truncaria o arquivo.
    assert_eq!(*seen.lock().unwrap(), vec![("/srv/app.sh".to_string(), Some(0o750), None)]);
}
