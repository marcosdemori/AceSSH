//! Sessao SSH interativa (shell com pty) sobre russh.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::MethodKind;
use serde::Serialize;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::agent::AgentIdentity;
use russh::keys::{load_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{
    Channel, ChannelMsg, ChannelOpenFailure, ChannelReadHalf, ChannelWriteHalf, Disconnect,
};

use crate::forward::{socks_handshake, socks_reply, ForwardKind, RemoteTargets, SOCKS_OK, SOCKS_REFUSED};
use crate::store::Store;
use crate::{Auth, HostConfig};

#[derive(Debug)]
pub enum Error {
    Ssh(russh::Error),
    Key(String),
    Auth(String),
    HostKeyRejected,
    /// Chave do servidor nao confirmada ou alterada (mensagem pronta para o usuario).
    HostKey(String),
    /// Mensagem pronta para o usuario (tuneis, etc.).
    Msg(String),
    Sftp(String),
    Ftp(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Ssh(e) => write!(f, "erro SSH: {e}"),
            Error::Key(e) => write!(f, "erro ao carregar chave: {e}"),
            Error::Auth(e) => write!(f, "autenticacao falhou: {e}"),
            Error::HostKeyRejected => write!(f, "chave do servidor rejeitada"),
            Error::HostKey(e) | Error::Msg(e) => write!(f, "{e}"),
            Error::Sftp(e) => write!(f, "erro SFTP: {e}"),
            Error::Ftp(e) => write!(f, "erro FTP: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<russh::Error> for Error {
    fn from(e: russh::Error) -> Self {
        Error::Ssh(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Pedido de confirmacao de uma chave de servidor desconhecida.
pub struct HostKeyPrompt {
    /// "host:porta"
    pub host: String,
    /// Impressao digital SHA256 da chave publica do servidor.
    pub fingerprint: String,
}

pub type PassFuture = Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// Funcao que pede a senha de uma chave privada (recebe o caminho da chave;
/// `None` = usuario cancelou).
#[derive(Clone)]
pub struct PassphraseAsk(pub Arc<dyn Fn(String) -> PassFuture + Send + Sync>);

/// Um campo pedido pelo servidor na autenticacao por codigo (keyboard-interactive).
#[derive(Debug, Clone, Serialize)]
pub struct KbdPrompt {
    pub prompt: String,
    /// `false` = digitacao oculta (senha, codigo).
    pub echo: bool,
}

pub type KbdFuture = Pin<Box<dyn Future<Output = Option<Vec<String>>> + Send>>;

/// Pergunta ao usuario os campos de `(titulo, instrucoes, campos)`.
/// `None` = usuario cancelou.
#[derive(Clone)]
pub struct KbdAsk(pub Arc<dyn Fn(String, String, Vec<KbdPrompt>) -> KbdFuture + Send + Sync>);

/// Tudo o que a conexao pode perguntar ao usuario.
#[derive(Clone)]
pub struct Asks {
    pub passphrase: PassphraseAsk,
    pub kbd: KbdAsk,
}

pub type AskFuture = Pin<Box<dyn Future<Output = bool> + Send>>;

/// Funcao que pergunta ao usuario se confia na chave (true = confiar).
#[derive(Clone)]
pub struct HostKeyAsk(pub Arc<dyn Fn(HostKeyPrompt) -> AskFuture + Send + Sync>);

impl std::fmt::Debug for HostKeyAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostKeyAsk")
    }
}

/// Politica de confianca na chave do servidor.
#[derive(Debug, Clone)]
pub enum HostKeyPolicy {
    /// Rejeita sempre.
    RejectAll,
    /// Confia no primeiro uso (TOFU): salva a impressao digital no banco
    /// e rejeita se ela mudar depois.
    Tofu { store: Arc<Store> },
    /// Servidor novo: pergunta ao usuario (mostrando a impressao digital) e so
    /// salva se ele aceitar. Servidor conhecido com chave diferente: rejeita.
    Confirm { store: Arc<Store>, ask: HostKeyAsk },
    /// Aceita qualquer chave. INSEGURO: so para testes locais.
    InsecureAcceptAny,
}

struct Client {
    policy: HostKeyPolicy,
    /// "host:porta", chave usada no arquivo de impressoes digitais.
    id: String,
    /// Motivo (texto para o usuario) quando a chave foi recusada.
    outcome: Arc<Mutex<Option<String>>>,
    /// Para onde levar cada porta aberta no servidor (encaminhamento remoto).
    remote: RemoteTargets,
}

/// Confere/registra a impressao digital. `Ok(true)` = confiavel.
fn tofu_check(store: &Store, id: &str, fingerprint: &str) -> std::result::Result<bool, String> {
    match store.known_fingerprint(id)? {
        Some(fp) => Ok(fp == fingerprint),
        None => {
            store.remember_fingerprint(id, fingerprint)?;
            Ok(true)
        }
    }
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        match &self.policy {
            HostKeyPolicy::RejectAll => Ok(false),
            HostKeyPolicy::InsecureAcceptAny => Ok(true),
            HostKeyPolicy::Tofu { store } => {
                let fp = server_public_key
                    .public_key()
                    .fingerprint(HashAlg::Sha256)
                    .to_string();
                // Erro de E/S ao ler/gravar: por seguranca, rejeita.
                Ok(tofu_check(store, &self.id, &fp).unwrap_or(false))
            }
            HostKeyPolicy::Confirm { store, ask } => {
                let fp = server_public_key
                    .public_key()
                    .fingerprint(HashAlg::Sha256)
                    .to_string();
                let set = |msg: String| *self.outcome.lock().unwrap() = Some(msg);
                // Erro ao ler o banco: por seguranca, rejeita.
                let known = match store.known_fingerprint(&self.id) {
                    Ok(k) => k,
                    Err(e) => {
                        set(format!("Não foi possível ler as impressões digitais salvas: {e}"));
                        return Ok(false);
                    }
                };
                if let Some(known) = known {
                    if known == fp {
                        return Ok(true);
                    }
                    set(format!(
                        "A chave do servidor {id} MUDOU (esperada {known}, recebida {fp}). \
                         Pode ser um ataque ou o servidor foi reinstalado. Se a mudança for \
                         esperada, esqueça a chave antiga em Exibir → Servidores conhecidos.",
                        id = self.id
                    ));
                    return Ok(false);
                }
                let prompt = HostKeyPrompt { host: self.id.clone(), fingerprint: fp.clone() };
                if !(ask.0)(prompt).await {
                    set(format!(
                        "Conexão cancelada: a chave do servidor {} não foi confirmada.",
                        self.id
                    ));
                    return Ok(false);
                }
                // Erro ao gravar: por seguranca, rejeita.
                Ok(store.remember_fingerprint(&self.id, &fp).is_ok())
            }
        }
    }

    /// Conexao que chegou numa porta aberta no servidor: leva ao destino local.
    /// Porta que ninguem pediu e recusada.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        let target = self.remote.lock().unwrap().get(&connected_port).map(|(h, p, stop)| (h.clone(), *p, stop.subscribe()));
        let Some((host, port, mut stopped)) = target else {
            reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
            return Ok(());
        };
        // Conecta fora do handler para nao parar o resto da sessao.
        tokio::spawn(async move {
            match tokio::net::TcpStream::connect((host.as_str(), port)).await {
                Ok(mut sock) => {
                    reply.accept().await;
                    let mut stream = channel.into_stream();
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut sock, &mut stream) => {}
                        _ = stopped.changed() => {} // tunel encerrado
                    }
                }
                Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
            }
        });
        Ok(())
    }
}

/// Um tunel em funcionamento. `stop` fecha a porta.
pub struct Forwarding {
    /// Porta que ficou aberta (util quando se pede a porta 0).
    pub bind_port: u16,
    stopper: Stopper,
}

enum Stopper {
    Listener(tokio::task::JoinHandle<()>),
    Remote { handle: Arc<Handle<Client>>, targets: RemoteTargets, port: u32 },
}

impl Forwarding {
    pub async fn stop(self) {
        match self.stopper {
            Stopper::Listener(task) => {
                task.abort();
                let _ = task.await; // a porta esta livre quando a tarefa termina
            }
            Stopper::Remote { handle, targets, port } => {
                targets.lock().unwrap().remove(&port);
                // Conexao ja encerrada: o servidor fecha a porta sozinho.
                let _ = handle.cancel_tcpip_forward(REMOTE_BIND, port).await;
            }
        }
    }
}

/// Endereco em que o servidor escuta no encaminhamento remoto: so o proprio servidor.
const REMOTE_BIND: &str = "localhost";

/// Sessao conectada, ainda sem shell.
pub struct SshSession {
    handle: Arc<Handle<Client>>,
    remote: RemoteTargets,
    /// Sessao do servidor intermediario (jump host); precisa continuar viva.
    _jump: Option<Box<SshSession>>,
}

/// Autentica com as chaves do ssh-agent (OpenSSH no Windows, Pageant ou SSH_AUTH_SOCK).
async fn agent_auth<S>(handle: &mut Handle<Client>, user: &str, mut agent: AgentClient<S>) -> Result<bool>
where
    S: AgentStream + Unpin + Send + 'static,
{
    let ids = agent
        .request_identities()
        .await
        .map_err(|e| Error::Auth(format!("ssh-agent: {e}")))?;
    for id in ids {
        if let AgentIdentity::PublicKey { key, .. } = id {
            let hash = handle.best_supported_rsa_hash().await?.flatten();
            if let Ok(r) = handle
                .authenticate_publickey_with(user.to_string(), key, hash, &mut agent)
                .await
            {
                if r.success() {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

async fn try_agent(handle: &mut Handle<Client>, user: &str) -> Result<bool> {
    #[cfg(windows)]
    {
        if let Ok(a) = AgentClient::<tokio::net::windows::named_pipe::NamedPipeClient>::connect_named_pipe(
            r"\\.\pipe\openssh-ssh-agent",
        )
        .await
        {
            return agent_auth(handle, user, a).await;
        }
        if let Ok(a) = AgentClient::connect_pageant().await {
            return agent_auth(handle, user, a).await;
        }
        Err(Error::Auth(
            "nenhuma senha ou chave informada e o ssh-agent não foi encontrado \
             (inicie o serviço 'OpenSSH Authentication Agent' ou o Pageant)"
                .into(),
        ))
    }
    #[cfg(unix)]
    {
        match AgentClient::connect_env().await {
            Ok(a) => agent_auth(handle, user, a).await,
            Err(_) => Err(Error::Auth(
                "nenhuma senha ou chave informada e SSH_AUTH_SOCK não está definido".into(),
            )),
        }
    }
}

fn looks_encrypted(e: &russh::keys::Error) -> bool {
    if matches!(e, russh::keys::Error::KeyIsEncrypted) {
        return true;
    }
    let m = e.to_string().to_lowercase();
    m.contains("encrypt") || m.contains("passphrase") || m.contains("decrypt")
}

/// Carrega a chave; se estiver protegida, pede a senha (ate 3 tentativas).
async fn load_key(path: &str, asks: &Option<Asks>) -> Result<russh::keys::PrivateKey> {
    let first = match load_secret_key(path, None) {
        Ok(k) => return Ok(k),
        Err(e) => e,
    };
    if !looks_encrypted(&first) {
        let hint = if path.to_ascii_lowercase().ends_with(".ppk") {
            " (arquivo .ppk: se falhar, converta para o formato OpenSSH no PuTTYgen)"
        } else {
            ""
        };
        return Err(Error::Key(format!("{first}{hint}")));
    }
    let Some(asks) = asks else {
        return Err(Error::Key("a chave é protegida por senha".into()));
    };
    for attempt in 0..3 {
        let Some(pass) = (asks.passphrase.0)(path.to_string()).await else {
            return Err(Error::Key("senha da chave não informada".into()));
        };
        match load_secret_key(path, Some(&pass)) {
            Ok(k) => return Ok(k),
            Err(e) if attempt == 2 => {
                return Err(Error::Key(format!("senha incorreta ou chave inválida: {e}")))
            }
            Err(_) => continue,
        }
    }
    Err(Error::Key("senha incorreta".into()))
}

fn is_password_prompt(p: &str) -> bool {
    let l = p.to_lowercase();
    l.contains("password") || l.contains("senha")
}

/// Autenticacao por codigo (keyboard-interactive): senha e/ou codigo de 2FA.
/// A senha informada no formulario responde sozinha ao primeiro campo "password";
/// o resto e perguntado ao usuario.
async fn keyboard_interactive(
    handle: &mut Handle<Client>,
    user: &str,
    password: Option<&str>,
    asks: &Asks,
) -> Result<bool> {
    let mut resp = handle
        .authenticate_keyboard_interactive_start(user.to_string(), None)
        .await?;
    let mut used_pw = false;
    for _ in 0..8 {
        match resp {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
            KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                let mut slots: Vec<Option<String>> = Vec::with_capacity(prompts.len());
                let mut needed: Vec<KbdPrompt> = Vec::new();
                for p in &prompts {
                    if !used_pw && password.is_some() && is_password_prompt(&p.prompt) {
                        slots.push(password.map(str::to_string));
                        used_pw = true;
                    } else {
                        slots.push(None);
                        needed.push(KbdPrompt { prompt: p.prompt.clone(), echo: p.echo });
                    }
                }
                let mut typed = if needed.is_empty() {
                    Vec::new().into_iter()
                } else {
                    (asks.kbd.0)(name, instructions, needed)
                        .await
                        .ok_or_else(|| Error::Auth("autenticação cancelada".into()))?
                        .into_iter()
                };
                let answers: Vec<String> = slots
                    .into_iter()
                    .map(|s| s.or_else(|| typed.next()).unwrap_or_default())
                    .collect();
                resp = handle.authenticate_keyboard_interactive_respond(answers).await?;
            }
        }
    }
    Ok(false)
}

async fn authenticate(
    handle: &mut Handle<Client>,
    host: &HostConfig,
    password: Option<&str>,
    asks: &Option<Asks>,
) -> Result<bool> {
    let first = match &host.auth {
        Auth::KeyFile { path } => {
            if !Path::new(path).is_file() {
                return Err(Error::Key(format!("arquivo da chave nao encontrado: {path}")));
            }
            let key = load_key(path, asks).await?;
            let hash = handle.best_supported_rsa_hash().await?.flatten();
            handle
                .authenticate_publickey(
                    host.user.clone(),
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await?
        }
        Auth::Password => {
            let pw = password.ok_or_else(|| Error::Auth("senha nao informada".into()))?;
            handle.authenticate_password(host.user.clone(), pw).await?
        }
        Auth::Agent => return try_agent(handle, &host.user).await,
    };
    match first {
        AuthResult::Success => Ok(true),
        AuthResult::Failure { remaining_methods, partial_success } => {
            let kbd_offered = remaining_methods.contains(&MethodKind::KeyboardInteractive);
            // Apos chave aceita (parcial) ou senha recusada, o servidor pode pedir um codigo.
            let allowed = partial_success || matches!(host.auth, Auth::Password);
            match asks {
                Some(a) if kbd_offered && allowed => {
                    keyboard_interactive(handle, &host.user, password, a).await
                }
                _ => Ok(false),
            }
        }
    }
}

/// Lado de leitura do shell: recebe a saida do servidor.
pub struct ShellReader {
    inner: ChannelReadHalf,
}

/// Lado de escrita do shell: envia teclas e redimensiona o pty.
pub struct ShellWriter {
    inner: ChannelWriteHalf<client::Msg>,
}

/// Eventos vindos do servidor.
#[derive(Debug)]
pub enum ShellEvent {
    Output(Vec<u8>),
    Exit(u32),
    Closed,
}

impl SshSession {
    /// Conecta e autentica. A senha, quando `Auth::Password`, vem em `password`.
    pub async fn connect(
        host: &HostConfig,
        password: Option<&str>,
        policy: HostKeyPolicy,
        asks: Option<Asks>,
    ) -> Result<Self> {
        Self::dial(None, host, password, policy, asks).await
    }

    /// Conecta passando por um servidor intermediario ja conectado (jump host).
    pub async fn connect_via(
        jump: SshSession,
        host: &HostConfig,
        password: Option<&str>,
        policy: HostKeyPolicy,
        asks: Option<Asks>,
    ) -> Result<Self> {
        Self::dial(Some(jump), host, password, policy, asks).await
    }

    async fn dial(
        jump: Option<SshSession>,
        host: &HostConfig,
        password: Option<&str>,
        policy: HostKeyPolicy,
        asks: Option<Asks>,
    ) -> Result<Self> {
        let config = Arc::new(client::Config {
            // Sessao ociosa nao cai: em vez de timeout por inatividade, um keepalive a cada
            // 30 s detecta rede caida (3 sem resposta encerram a sessao).
            inactivity_timeout: None,
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 3,
            ..Default::default()
        });
        let id = format!("{}:{}", host.host, host.port);
        let outcome = Arc::new(Mutex::new(None));
        let remote = RemoteTargets::default();
        let client = Client { policy, id, outcome: outcome.clone(), remote: remote.clone() };
        let connected = match &jump {
            None => client::connect(config, (host.host.as_str(), host.port), client).await,
            Some(j) => {
                let ch = j
                    .handle
                    .channel_open_direct_tcpip(host.host.clone(), host.port as u32, "127.0.0.1", 0)
                    .await?;
                client::connect_stream(config, ch.into_stream(), client).await
            }
        };
        let mut handle = connected.map_err(|e| match outcome.lock().unwrap().take() {
            Some(msg) => Error::HostKey(msg),
            None => Error::Ssh(e),
        })?;

        if !authenticate(&mut handle, host, password, &asks).await? {
            return Err(Error::Auth("credenciais recusadas".into()));
        }
        Ok(Self { handle: Arc::new(handle), remote, _jump: jump.map(Box::new) })
    }

    /// Abre um tunel. `bind_port` 0 deixa o sistema (ou o servidor) escolher.
    /// Local: porta aqui -> `target` visto pelo servidor. Remoto: porta no servidor ->
    /// `target` visto daqui. Dinamico: proxy SOCKS5 aqui (`target` e ignorado).
    pub async fn forward(
        &self,
        kind: ForwardKind,
        bind_port: u16,
        target_host: &str,
        target_port: u16,
    ) -> Result<Forwarding> {
        let target = target_host.to_string();
        if kind == ForwardKind::Remote {
            let got = self
                .handle
                .tcpip_forward(REMOTE_BIND, bind_port as u32)
                .await
                .map_err(|e| Error::Msg(format!("o servidor recusou abrir a porta {bind_port}: {e}")))?;
            // O servidor so informa a porta quando foi pedida a 0.
            let port = if bind_port == 0 { got } else { bind_port as u32 };
            self.remote.lock().unwrap().insert(port, (target, target_port, tokio::sync::watch::channel(()).0));
            let stopper = Stopper::Remote { handle: self.handle.clone(), targets: self.remote.clone(), port };
            return Ok(Forwarding { bind_port: port as u16, stopper });
        }

        let fail = |e: std::io::Error| Error::Msg(format!("não foi possível abrir a porta local {bind_port}: {e}"));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", bind_port)).await.map_err(fail)?;
        let port = listener.local_addr().map_err(fail)?.port();
        let handle = self.handle.clone();
        let task = tokio::spawn(async move {
            // Abortar esta tarefa derruba tambem as conexoes em andamento.
            let mut open = tokio::task::JoinSet::new();
            while let Ok((mut sock, peer)) = listener.accept().await {
                while open.try_join_next().is_some() {}
                let (h, host) = (handle.clone(), target.clone());
                open.spawn(async move {
                    let socks = kind == ForwardKind::Dynamic;
                    let (host, port) = if socks {
                        match socks_handshake(&mut sock).await {
                            Ok(t) => t,
                            Err(_) => return,
                        }
                    } else {
                        (host, target_port)
                    };
                    let ch = h
                        .channel_open_direct_tcpip(host, port as u32, peer.ip().to_string(), peer.port() as u32)
                        .await;
                    match ch {
                        Ok(ch) => {
                            if socks && socks_reply(&mut sock, SOCKS_OK).await.is_err() {
                                return;
                            }
                            let _ = tokio::io::copy_bidirectional(&mut sock, &mut ch.into_stream()).await;
                        }
                        Err(_) if socks => {
                            let _ = socks_reply(&mut sock, SOCKS_REFUSED).await;
                        }
                        Err(_) => {}
                    }
                });
            }
        });
        Ok(Forwarding { bind_port: port, stopper: Stopper::Listener(task) })
    }

    /// Abre um shell interativo com pty.
    pub async fn open_shell(&self, cols: u32, rows: u32) -> Result<(ShellReader, ShellWriter)> {
        let channel = self.handle.channel_open_session().await?;
        channel
            .request_pty(false, "xterm-256color", cols, rows, 0, 0, &[])
            .await?;
        channel.request_shell(true).await?;
        let (r, w) = channel.split();
        Ok((ShellReader { inner: r }, ShellWriter { inner: w }))
    }

    /// Abre um canal SFTP na mesma conexao.
    pub async fn open_sftp(&self) -> Result<crate::sftp::Sftp> {
        let channel = self.handle.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;
        let session = russh_sftp::client::SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| Error::Sftp(e.to_string()))?;
        Ok(crate::sftp::Sftp::new(session))
    }

    /// Executa um comando curto em um canal separado e devolve stdout.
    pub async fn exec_command(&self, cmd: &str, timeout: Duration) -> Result<String> {
        let mut channel = self.handle.channel_open_session().await?;
        channel.exec(true, cmd).await?;
        let mut out = Vec::with_capacity(4096);
        let res = tokio::time::timeout(timeout, async {
            while let Some(msg) = channel.wait().await {
                match msg {
                    ChannelMsg::Data { data } => {
                        if out.len() + data.len() <= 256 * 1024 {
                            out.extend_from_slice(&data);
                        }
                    }
                    ChannelMsg::Close | ChannelMsg::Eof => break,
                    _ => {}
                }
            }
        })
        .await;
        let _ = channel.close().await;
        if res.is_err() && out.is_empty() {
            return Err(Error::Msg("tempo esgotado ao coletar métricas".into()));
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    pub async fn disconnect(&self) -> Result<()> {
        self.handle
            .disconnect(Disconnect::ByApplication, "", "pt")
            .await?;
        Ok(())
    }
}

impl ShellReader {
    /// Proximo evento relevante, ou `None` quando o canal fechou.
    pub async fn next(&mut self) -> Option<ShellEvent> {
        loop {
            match self.inner.wait().await? {
                ChannelMsg::Data { data } => return Some(ShellEvent::Output(data.to_vec())),
                ChannelMsg::ExtendedData { data, .. } => {
                    return Some(ShellEvent::Output(data.to_vec()))
                }
                ChannelMsg::ExitStatus { exit_status } => {
                    return Some(ShellEvent::Exit(exit_status))
                }
                ChannelMsg::Close | ChannelMsg::Eof => return Some(ShellEvent::Closed),
                _ => continue,
            }
        }
    }
}

impl ShellWriter {
    pub async fn write(&self, bytes: &[u8]) -> Result<()> {
        self.inner.data(bytes).await?;
        Ok(())
    }

    pub async fn resize(&self, cols: u32, rows: u32) -> Result<()> {
        self.inner.window_change(cols, rows, 0, 0).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::tofu_check;
    use crate::store::Store;

    #[test]
    fn tofu_confia_no_primeiro_uso_e_rejeita_mudanca() {
        let dir = std::env::temp_dir().join(format!("acessh-tofu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir).unwrap();

        assert!(tofu_check(&store, "srv:22", "SHA256:aaa").unwrap()); // primeiro uso
        assert!(tofu_check(&store, "srv:22", "SHA256:aaa").unwrap()); // igual
        assert!(!tofu_check(&store, "srv:22", "SHA256:bbb").unwrap()); // mudou
        assert!(tofu_check(&store, "outro:22", "SHA256:bbb").unwrap()); // outro host

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
