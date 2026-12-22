//! Motor compartilhado: sessoes SSH, SFTP e servidores salvos.
//! O app desktop (Tauri) e o servidor web usam exatamente este codigo.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{oneshot, Mutex};

use crate::hosts::SavedHost;
use crate::store::{KnownHost, Migration, Recent, Store, VaultStatus};
use crate::logsink::LogSink;
use crate::snippets::Snippet;
use crate::files::Files;
use crate::forward::ForwardKind;
use crate::ftp::{ConnectError, FtpClient, FtpConfig};
use crate::sftp::{FileEntry, Sftp, TextFile};
use crate::ssh::{
    Asks, HostKeyAsk, HostKeyPolicy, HostKeyPrompt, KbdAsk, KbdPrompt, PassphraseAsk, ShellEvent, ShellWriter, SshSession,
    Forwarding,
};
use crate::{Auth, HostConfig};

/// Base64 (RFC 4648) sem dependencias: a saida do terminal viaja como texto, bem mais
/// leve para a interface do que uma lista JSON de numeros.
pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18 & 63) as usize] as char);
        out.push(T[(n >> 12 & 63) as usize] as char);
        out.push(if c.len() > 1 { T[(n >> 6 & 63) as usize] as char } else { '=' });
        out.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn ser_b64<S: serde::Serializer>(d: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&b64(d))
}

/// Eventos que o motor empurra para a interface.
/// Serializa como `{"event":"ssh-output","payload":{...}}`.
#[derive(Clone, Serialize)]
#[serde(tag = "event", content = "payload", rename_all = "kebab-case")]
pub enum Event {
    SshOutput {
        id: u32,
        #[serde(serialize_with = "ser_b64")]
        data: Vec<u8>,
    },
    /// `lost` = a conexao caiu (candidata a reconexao); `false` = o shell terminou (ex.: `exit`).
    SshClosed { id: u32, lost: bool },
    /// Servidor novo: a interface deve perguntar e responder com `answer_host_key`.
    HostKeyPrompt { prompt_id: u32, host: String, fingerprint: String },
    /// Chave privada protegida: a interface pede a senha e responde com `answer_passphrase`.
    PassphrasePrompt { prompt_id: u32, key_path: String },
    /// Autenticacao por codigo (2FA): a interface mostra os campos e responde com `answer_kbd`.
    KbdPrompt { prompt_id: u32, name: String, instructions: String, prompts: Vec<KbdPrompt> },
    SftpProgress { id: u32, name: String, done: u64, total: u64, transfer_id: u32 },
}

pub type Emit = Arc<dyn Fn(Event) + Send + Sync>;

/// Servidor intermediario (jump host) para a conexao.
#[derive(Deserialize)]
pub struct JumpArgs {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub key_path: Option<String>,
    pub password: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct TunnelInfo {
    pub id: u32,
    pub kind: ForwardKind,
    /// Porta aberta: neste computador (local/dinamico) ou no servidor (remoto).
    pub bind_port: u16,
    /// Destino (vazio no dinamico).
    pub target_host: String,
    pub target_port: u16,
}

#[derive(Deserialize)]
pub struct ConnectArgs {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub key_path: Option<String>,
    pub password: Option<String>,
    pub cols: u32,
    pub rows: u32,
    #[serde(default)]
    pub jump: Option<JumpArgs>,
    /// "ssh" (padrao), "ftp" ou "ftps".
    #[serde(default)]
    pub protocol: Option<String>,
}

#[derive(Deserialize)]
pub struct PingTarget {
    pub host: String,
    pub port: u16,
}

#[derive(Serialize)]
pub struct PingResult {
    pub host: String,
    pub port: u16,
    pub online: bool,
    pub latency_ms: Option<u32>,
}

#[derive(Serialize, Clone)]
pub struct DiskMetric {
    pub mount: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub pct: f32,
}

#[derive(Serialize, Clone)]
pub struct ProcessMetric {
    pub name: String,
    pub cpu_pct: f32,
    pub mem_pct: f32,
}

#[derive(Serialize, Clone)]
pub struct ServerMetrics {
    pub os_name: String,
    pub uptime: String,
    pub load_avg: String,
    pub cpu_pct: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_total_bytes: u64,
    pub rx_bps: u64,
    pub tx_bps: u64,
    pub disks: Vec<DiskMetric>,
    pub top_processes: Vec<ProcessMetric>,
}

struct MetricPrev {
    at: Instant,
    cpu_total: u64,
    cpu_idle: u64,
    rx_bytes: u64,
    tx_bytes: u64,
}

#[derive(Serialize)]
pub struct Listing {
    pub path: String,
    pub entries: Vec<FileEntry>,
}

#[derive(Serialize)]
pub struct ImportSummary {
    pub format: &'static str,
    pub imported: usize,
    /// Impressoes digitais novas vindas de um `known_hosts`.
    pub fingerprints: usize,
    pub skipped: usize,
    pub hosts: Vec<SavedHost>,
}

struct Conn {
    session: Arc<SshSession>,
    writer: ShellWriter,
}

pub struct Engine {
    /// Banco SQLite com servidores, snippets, impressoes digitais e dados da interface.
    store: Arc<Store>,
    emit: Emit,
    next_id: AtomicU32,
    next_prompt: AtomicU32,
    prompts: std::sync::Mutex<HashMap<u32, oneshot::Sender<bool>>>,
    pass_prompts: std::sync::Mutex<HashMap<u32, oneshot::Sender<Option<String>>>>,
    kbd_prompts: std::sync::Mutex<HashMap<u32, oneshot::Sender<Option<Vec<String>>>>>,
    /// Tuneis de porta por sessao.
    tunnels: std::sync::Mutex<HashMap<u32, Vec<(TunnelInfo, Forwarding)>>>,
    next_tunnel: AtomicU32,
    /// Registro de sessao em arquivo, por sessao.
    logs: std::sync::Mutex<HashMap<u32, LogSink>>,
    /// Bandeiras de cancelamento das transferencias em andamento (por id da interface).
    transfers: std::sync::Mutex<HashMap<u32, Arc<AtomicBool>>>,
    conns: Mutex<HashMap<u32, Conn>>,
    /// Canal SFTP por sessao, aberto sob demanda. O `Arc` evita segurar o
    /// lock da conexao durante transferencias (o terminal continua livre).
    sftps: Mutex<HashMap<u32, Arc<Sftp>>>,
    /// Sessoes FTP/FTPS (so painel de arquivos, sem terminal).
    ftps: Mutex<HashMap<u32, Arc<FtpClient>>>,
    /// Amostra anterior de CPU/rede por sessao para calcular deltas.
    metrics_prev: std::sync::Mutex<HashMap<u32, MetricPrev>>,
}

fn s<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

pub fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

impl Engine {
    /// `dir` guarda o banco `acessh.db` (e, na primeira vez, os arquivos antigos a importar).
    pub fn new(dir: PathBuf, emit: Emit) -> Result<Arc<Self>, String> {
        let store = Arc::new(Store::open(&dir)?);
        Ok(Arc::new(Self {
            store,
            emit,
            next_id: AtomicU32::new(0),
            next_prompt: AtomicU32::new(0),
            prompts: std::sync::Mutex::new(HashMap::new()),
            pass_prompts: std::sync::Mutex::new(HashMap::new()),
            kbd_prompts: std::sync::Mutex::new(HashMap::new()),
            tunnels: std::sync::Mutex::new(HashMap::new()),
            next_tunnel: AtomicU32::new(0),
            logs: std::sync::Mutex::new(HashMap::new()),
            transfers: std::sync::Mutex::new(HashMap::new()),
            conns: Mutex::new(HashMap::new()),
            sftps: Mutex::new(HashMap::new()),
            ftps: Mutex::new(HashMap::new()),
            metrics_prev: std::sync::Mutex::new(HashMap::new()),
        }))
    }

    // ---------- cofre com senha mestra ----------
    pub fn vault_status(&self) -> VaultStatus {
        self.store.vault_status()
    }

    pub fn vault_unlock(&self, password: &str) -> Result<(), String> {
        self.store.unlock(password)
    }

    pub fn vault_enable(&self, password: &str) -> Result<(), String> {
        self.store.enable_vault(password)
    }

    pub fn vault_disable(&self, password: &str) -> Result<(), String> {
        self.store.disable_vault(password)
    }

    pub fn vault_change(&self, old: &str, new: &str) -> Result<(), String> {
        self.store.change_vault_password(old, new)
    }

    // ---------- servidores salvos ----------
    pub fn list_hosts(&self) -> Result<Vec<SavedHost>, String> {
        self.store.list_hosts()
    }

    pub fn save_host(&self, host: SavedHost) -> Result<Vec<SavedHost>, String> {
        self.store.upsert_hosts(std::slice::from_ref(&host))?;
        self.store.list_hosts()
    }

    pub fn delete_host(&self, name: &str) -> Result<Vec<SavedHost>, String> {
        self.store.delete_host(name)?;
        self.store.list_hosts()
    }

    /// Importa de: backup JSON do AceSSH, exportacao do MobaXterm ou `~/.ssh/config`.
    /// Importa servidores (ou impressoes digitais) de qualquer formato conhecido.
    pub fn import_file(&self, text: &str) -> Result<ImportSummary, String> {
        let mut parsed = crate::import::parse(text)?;
        // Backup do AceSSH atualiza pelo nome; de outros programas, nunca troca um servidor diferente.
        if parsed.format != "JSON do AceSSH" {
            crate::import::keep_existing(&mut parsed.hosts, &self.store.list_hosts()?);
        }
        self.store.upsert_hosts(&parsed.hosts)?;
        // Impressao ja confirmada pelo usuario nunca e substituida por uma importada.
        let mut trusted = 0;
        for (id, fingerprint) in &parsed.fingerprints {
            if self.store.known_fingerprint(id)?.is_none() {
                self.store.remember_fingerprint(id, fingerprint)?;
                trusted += 1;
            }
        }
        Ok(ImportSummary {
            format: parsed.format,
            imported: parsed.hosts.len(),
            fingerprints: trusted,
            skipped: parsed.skipped,
            hosts: self.store.list_hosts()?,
        })
    }

    // ---------- SSH ----------
    fn host_key_ask(self: &Arc<Self>) -> HostKeyAsk {
        let me = self.clone();
        HostKeyAsk(Arc::new(move |p| {
            let me = me.clone();
            Box::pin(async move {
                let prompt_id = me.next_prompt.fetch_add(1, Ordering::Relaxed) + 1;
                let (tx, rx) = oneshot::channel();
                me.prompts.lock().unwrap().insert(prompt_id, tx);
                (me.emit)(Event::HostKeyPrompt {
                    prompt_id,
                    host: p.host,
                    fingerprint: p.fingerprint,
                });
                // Sem resposta em 2 minutos, recusa.
                let ans = tokio::time::timeout(Duration::from_secs(120), rx).await;
                me.prompts.lock().unwrap().remove(&prompt_id);
                matches!(ans, Ok(Ok(true)))
            })
        }))
    }

    fn passphrase_ask(self: &Arc<Self>) -> PassphraseAsk {
        let me = self.clone();
        PassphraseAsk(Arc::new(move |key_path| {
            let me = me.clone();
            Box::pin(async move {
                let prompt_id = me.next_prompt.fetch_add(1, Ordering::Relaxed) + 1;
                let (tx, rx) = oneshot::channel();
                me.pass_prompts.lock().unwrap().insert(prompt_id, tx);
                (me.emit)(Event::PassphrasePrompt { prompt_id, key_path });
                let ans = tokio::time::timeout(Duration::from_secs(120), rx).await;
                me.pass_prompts.lock().unwrap().remove(&prompt_id);
                ans.ok().and_then(|r| r.ok()).flatten()
            })
        }))
    }

    fn kbd_ask(self: &Arc<Self>) -> KbdAsk {
        let me = self.clone();
        KbdAsk(Arc::new(move |name, instructions, prompts| {
            let me = me.clone();
            Box::pin(async move {
                let prompt_id = me.next_prompt.fetch_add(1, Ordering::Relaxed) + 1;
                let (tx, rx) = oneshot::channel();
                me.kbd_prompts.lock().unwrap().insert(prompt_id, tx);
                (me.emit)(Event::KbdPrompt { prompt_id, name, instructions, prompts });
                // Codigos de 2FA expiram rapido: 2 minutos para responder.
                let ans = tokio::time::timeout(Duration::from_secs(120), rx).await;
                me.kbd_prompts.lock().unwrap().remove(&prompt_id);
                ans.ok().and_then(|r| r.ok()).flatten()
            })
        }))
    }

    /// Resposta do usuario aos campos de 2FA (`None` = cancelou).
    pub fn answer_kbd(&self, prompt_id: u32, answers: Option<Vec<String>>) {
        if let Some(tx) = self.kbd_prompts.lock().unwrap().remove(&prompt_id) {
            let _ = tx.send(answers);
        }
    }

    /// Conecta (opcionalmente via `jump`). Autenticacao: chave > senha > ssh-agent.
    async fn dial(
        self: &Arc<Self>,
        host: String,
        port: u16,
        user: String,
        key_path: Option<String>,
        password: Option<String>,
        jump: Option<SshSession>,
    ) -> Result<SshSession, String> {
        let password = password.filter(|p| !p.is_empty());
        let auth = match key_path.filter(|p| !p.is_empty()) {
            Some(path) => Auth::KeyFile { path },
            None if password.is_some() => Auth::Password,
            None => Auth::Agent,
        };
        let cfg = HostConfig { name: host.clone(), host, port, user, auth };
        // Impressoes digitais dos servidores ficam no banco.
        let policy = HostKeyPolicy::Confirm {
            store: self.store.clone(),
            ask: self.host_key_ask(),
        };
        let ask = Some(Asks { passphrase: self.passphrase_ask(), kbd: self.kbd_ask() });
        match jump {
            None => SshSession::connect(&cfg, password.as_deref(), policy, ask).await,
            Some(j) => SshSession::connect_via(j, &cfg, password.as_deref(), policy, ask).await,
        }
        .map_err(s)
    }

    pub async fn connect(self: &Arc<Self>, args: ConnectArgs) -> Result<u32, String> {
        match args.protocol.as_deref() {
            Some("ftp") => return self.ftp_connect(args, false).await,
            Some("ftps") => return self.ftp_connect(args, true).await,
            _ => {}
        }
        let jump = match args.jump {
            Some(j) => Some(
                self.dial(j.host, j.port, j.user, j.key_path, j.password, None)
                    .await
                    .map_err(|e| format!("servidor intermediário: {e}"))?,
            ),
            None => None,
        };
        let session = self
            .dial(args.host, args.port, args.user, args.key_path, args.password, jump)
            .await?;
        let (mut reader, writer) = session.open_shell(args.cols, args.rows).await.map_err(s)?;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.conns.lock().await.insert(id, Conn { session: Arc::new(session), writer });

        let me = self.clone();
        tokio::spawn(async move {
            // Agrupa a saida em blocos de ate ~8 ms / 64 KB: menos eventos para a interface
            // quando algo imprime muito (ex.: `cat` de um arquivo grande).
            let mut lost = true;
            let mut buf: Vec<u8> = Vec::new();
            let flush = |buf: &mut Vec<u8>| {
                if buf.is_empty() {
                    return;
                }
                let data = std::mem::take(buf);
                if let Some(log) = me.logs.lock().unwrap().get_mut(&id) {
                    log.feed(&data);
                }
                (me.emit)(Event::SshOutput { id, data });
            };
            loop {
                let ev = if buf.is_empty() {
                    reader.next().await
                } else {
                    match tokio::time::timeout(Duration::from_millis(8), reader.next()).await {
                        Ok(e) => e,
                        Err(_) => {
                            flush(&mut buf);
                            continue;
                        }
                    }
                };
                match ev {
                    Some(ShellEvent::Output(d)) => {
                        buf.extend_from_slice(&d);
                        if buf.len() >= 64 * 1024 {
                            flush(&mut buf);
                        }
                    }
                    Some(ShellEvent::Exit(_)) | Some(ShellEvent::Closed) => {
                        flush(&mut buf);
                        lost = false;
                        break;
                    }
                    None => {
                        flush(&mut buf);
                        break;
                    }
                }
            }
            (me.emit)(Event::SshClosed { id, lost });
        });
        Ok(id)
    }

    // ---------- FTP / FTPS ----------
    /// Abre uma sessao so de arquivos. Certificado FTPS desconhecido: pergunta ao
    /// usuario como na chave SSH (mesmo evento `host-key-prompt`) e tenta de novo.
    async fn ftp_connect(self: &Arc<Self>, args: ConnectArgs, secure: bool) -> Result<u32, String> {
        if args.jump.is_some() {
            return Err("FTP não usa servidor intermediário (jump host); remova-o para conectar".into());
        }
        let cfg = FtpConfig {
            host: args.host.trim().to_string(),
            port: args.port,
            user: if args.user.trim().is_empty() { "anonymous".into() } else { args.user.trim().to_string() },
            password: args.password.unwrap_or_default(),
            secure,
        };
        let mut asked = false;
        let client = loop {
            match FtpClient::connect(cfg.clone(), self.store.clone()).await {
                Ok(c) => break c,
                Err(ConnectError::Other(e)) => return Err(e.to_string()),
                Err(ConnectError::Untrusted { id, fingerprint }) => {
                    if asked {
                        return Err("o certificado do servidor mudou durante a conexão".into());
                    }
                    if let Some(known) = self.store.known_fingerprint(&id)? {
                        return Err(format!(
                            "O certificado de {id} MUDOU (esperado {known}, recebido {fingerprint}). \
                             Pode ser um ataque ou o certificado foi renovado. Se a mudança for \
                             esperada, esqueça o antigo em Exibir → Servidores conhecidos."
                        ));
                    }
                    let ask = self.host_key_ask();
                    let prompt = HostKeyPrompt { host: id.clone(), fingerprint: fingerprint.clone() };
                    if !(ask.0)(prompt).await {
                        return Err(format!("Conexão cancelada: o certificado de {id} não foi confirmado."));
                    }
                    self.store.remember_fingerprint(&id, &fingerprint)?;
                    asked = true;
                }
            }
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.ftps.lock().await.insert(id, Arc::new(client));
        Ok(id)
    }

    /// Resposta do usuario ao pedido de senha da chave (`None` = cancelou).
    pub fn answer_passphrase(&self, prompt_id: u32, pass: Option<String>) {
        if let Some(tx) = self.pass_prompts.lock().unwrap().remove(&prompt_id) {
            let _ = tx.send(pass);
        }
    }

    // ---------- tuneis de porta ----------
    pub async fn tunnel_start(
        &self,
        id: u32,
        kind: ForwardKind,
        bind_port: u16,
        target_host: String,
        target_port: u16,
    ) -> Result<TunnelInfo, String> {
        let dynamic = kind == ForwardKind::Dynamic;
        let target_host = if dynamic { String::new() } else { target_host.trim().to_string() };
        let target_port = if dynamic { 0 } else { target_port };
        if !dynamic && (target_host.is_empty() || target_port == 0) {
            return Err("informe o host e a porta de destino".into());
        }
        // No remoto, 0 pede ao servidor que escolha a porta.
        if bind_port == 0 && kind != ForwardKind::Remote {
            return Err("informe a porta a abrir neste computador".into());
        }
        // Solta a lista antes de esperar o servidor: senao todos os terminais param junto.
        let session = self.conns.lock().await.get(&id).ok_or("sessao inexistente")?.session.clone();
        let forwarding = session.forward(kind, bind_port, &target_host, target_port).await.map_err(s)?;
        let info = TunnelInfo {
            id: self.next_tunnel.fetch_add(1, Ordering::Relaxed) + 1,
            kind,
            bind_port: forwarding.bind_port,
            target_host,
            target_port,
        };
        self.tunnels.lock().unwrap().entry(id).or_default().push((info.clone(), forwarding));
        Ok(info)
    }

    pub fn tunnel_list(&self, id: u32) -> Vec<TunnelInfo> {
        self.tunnels
            .lock()
            .unwrap()
            .get(&id)
            .map(|v| v.iter().map(|t| t.0.clone()).collect())
            .unwrap_or_default()
    }

    pub async fn tunnel_stop(&self, id: u32, tunnel_id: u32) {
        // Tira da lista antes de esperar: o lock nao atravessa o await.
        let found = self.tunnels.lock().unwrap().get_mut(&id).and_then(|list| {
            let i = list.iter().position(|(info, _)| info.id == tunnel_id)?;
            Some(list.remove(i).1)
        });
        if let Some(f) = found {
            f.stop().await;
        }
    }

    // ---------- snippets ----------
    pub fn list_snippets(&self) -> Result<Vec<Snippet>, String> {
        self.store.list_snippets()
    }

    pub fn save_snippet(&self, item: Snippet) -> Result<Vec<Snippet>, String> {
        self.store.upsert_snippet(&item)?;
        self.store.list_snippets()
    }

    pub fn delete_snippet(&self, name: &str) -> Result<Vec<Snippet>, String> {
        self.store.delete_snippet(name)?;
        self.store.list_snippets()
    }

    // ---------- impressoes digitais, favoritos, recentes e preferencias ----------
    pub fn known_hosts(&self) -> Result<Vec<KnownHost>, String> {
        self.store.list_known_hosts()
    }

    pub fn forget_known_host(&self, id: &str) -> Result<Vec<KnownHost>, String> {
        self.store.forget_known_host(id)?;
        self.store.list_known_hosts()
    }

    pub fn favorites(&self) -> Result<Vec<String>, String> {
        self.store.favorites()
    }

    pub fn set_favorite(&self, name: &str, on: bool) -> Result<Vec<String>, String> {
        self.store.set_favorite(name, on)?;
        self.store.favorites()
    }

    pub fn recents(&self) -> Result<Vec<Recent>, String> {
        self.store.recents()
    }

    /// Registra uma conexao. `ts` (ms) vem da interface ao migrar dados antigos; senao, agora.
    pub fn add_recent(&self, host: &SavedHost, ts: Option<i64>) -> Result<Vec<Recent>, String> {
        self.store.add_recent(host, ts.unwrap_or_else(crate::store::now_ms))?;
        self.store.recents()
    }

    pub fn remove_recent(&self, name: &str) -> Result<Vec<Recent>, String> {
        self.store.remove_recent(name)?;
        self.store.recents()
    }

    pub fn clear_recents(&self) -> Result<(), String> {
        self.store.clear_recents()
    }

    /// Resumo da migracao dos arquivos antigos feita nesta abertura (uma vez so).
    pub fn take_migration(&self) -> Option<Migration> {
        self.store.take_migration()
    }

    pub fn prefs(&self) -> Result<std::collections::BTreeMap<String, String>, String> {
        self.store.prefs()
    }

    pub fn set_pref(&self, key: &str, value: Option<&str>) -> Result<(), String> {
        self.store.set_pref(key, value)
    }

    /// Resposta do usuario ao pedido de confirmacao da chave do servidor.
    pub fn answer_host_key(&self, prompt_id: u32, accept: bool) {
        if let Some(tx) = self.prompts.lock().unwrap().remove(&prompt_id) {
            let _ = tx.send(accept);
        }
    }

    pub async fn write(&self, id: u32, data: &[u8]) -> Result<(), String> {
        let conns = self.conns.lock().await;
        let conn = conns.get(&id).ok_or("sessao inexistente")?;
        conn.writer.write(data).await.map_err(s)
    }

    pub async fn resize(&self, id: u32, cols: u32, rows: u32) -> Result<(), String> {
        let conns = self.conns.lock().await;
        let conn = conns.get(&id).ok_or("sessao inexistente")?;
        conn.writer.resize(cols, rows).await.map_err(s)
    }

    /// Comeca (ou retoma, acrescentando) o registro da sessao em `path`.
    pub fn log_start(&self, id: u32, path: &Path, title: &str) -> Result<(), String> {
        let sink = LogSink::open(path, &format!("sessão {title}")).map_err(s)?;
        self.logs.lock().unwrap().insert(id, sink);
        Ok(())
    }

    pub fn log_stop(&self, id: u32) {
        self.logs.lock().unwrap().remove(&id);
    }

    pub async fn close(&self, id: u32) {
        self.logs.lock().unwrap().remove(&id);
        self.metrics_prev.lock().unwrap().remove(&id);
        let tunnels = self.tunnels.lock().unwrap().remove(&id);
        for (_, forwarding) in tunnels.into_iter().flatten() {
            forwarding.stop().await;
        }
        self.sftps.lock().await.remove(&id);
        let ftp = self.ftps.lock().await.remove(&id);
        if let Some(ftp) = ftp {
            ftp.close().await;
            return;
        }
        let conn = self.conns.lock().await.remove(&id);
        if let Some(conn) = conn {
            let _ = conn.session.disconnect().await;
        }
    }

    // ---------- SFTP ----------
    /// Arquivos da sessao: FTP/FTPS, ou o canal SFTP da sessao SSH (aberto sob demanda).
    async fn sftp(&self, id: u32) -> Result<Files, String> {
        if let Some(x) = self.ftps.lock().await.get(&id) {
            return Ok(Files::Ftp(x.clone()));
        }
        if let Some(x) = self.sftps.lock().await.get(&id) {
            return Ok(Files::Sftp(x.clone()));
        }
        let sftp = {
            let conns = self.conns.lock().await;
            let conn = conns.get(&id).ok_or("sessao inexistente")?;
            conn.session.open_sftp().await.map_err(s)?
        };
        let sftp = Arc::new(sftp);
        self.sftps.lock().await.insert(id, sftp.clone());
        Ok(Files::Sftp(sftp))
    }

    fn begin(&self, tid: Option<u32>) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        if let Some(t) = tid {
            self.transfers.lock().unwrap().insert(t, flag.clone());
        }
        flag
    }

    fn end(&self, tid: Option<u32>) {
        if let Some(t) = tid {
            self.transfers.lock().unwrap().remove(&t);
        }
    }

    /// Pede o cancelamento de uma transferencia em andamento.
    pub fn transfer_cancel(&self, tid: u32) {
        if let Some(f) = self.transfers.lock().unwrap().get(&tid) {
            f.store(true, Ordering::Relaxed);
        }
    }

    /// Callback de progresso: avisa a interface no maximo 10x por segundo e
    /// devolve `false` quando o usuario cancelou.
    fn progress(
        &self,
        id: u32,
        name: String,
        tid: Option<u32>,
        cancel: Arc<AtomicBool>,
    ) -> impl FnMut(u64, u64) -> bool {
        let emit = self.emit.clone();
        let mut last: Option<Instant> = None;
        move |done, total| {
            let due = last.map_or(true, |t| t.elapsed() >= Duration::from_millis(100));
            if due || done == total {
                last = Some(Instant::now());
                emit(Event::SftpProgress { id, name: name.clone(), done, total, transfer_id: tid.unwrap_or(0) });
            }
            !cancel.load(Ordering::Relaxed)
        }
    }

    pub async fn sftp_list(&self, id: u32, path: Option<&str>) -> Result<Listing, String> {
        let sftp = self.sftp(id).await?;
        let path = sftp.canonical(path.unwrap_or(".")).await.map_err(s)?;
        let entries = sftp.list(&path).await.map_err(s)?;
        Ok(Listing { path, entries })
    }

    pub async fn sftp_download(
        &self,
        id: u32,
        remote: &str,
        local: &Path,
        tid: Option<u32>,
    ) -> Result<u64, String> {
        let sftp = self.sftp(id).await?;
        let name = remote.rsplit('/').next().unwrap_or(remote).to_string();
        let flag = self.begin(tid);
        let r = sftp.download(remote, local, self.progress(id, name, tid, flag)).await;
        self.end(tid);
        if matches!(&r, Err(e) if e.to_string().contains("cancelada")) {
            let _ = tokio::fs::remove_file(local).await; // arquivo parcial
        }
        r.map_err(s)
    }

    pub async fn sftp_download_to<W: AsyncWrite + Unpin>(
        &self,
        id: u32,
        remote: &str,
        dst: &mut W,
    ) -> Result<u64, String> {
        let sftp = self.sftp(id).await?;
        let name = remote.rsplit('/').next().unwrap_or(remote).to_string();
        let flag = Arc::new(AtomicBool::new(false));
        sftp.download_to(remote, dst, self.progress(id, name, None, flag)).await.map_err(s)
    }

    pub async fn sftp_upload(
        &self,
        id: u32,
        local: &Path,
        remote_dir: &str,
        tid: Option<u32>,
    ) -> Result<u64, String> {
        let name = local
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("nome de arquivo invalido")?
            .to_string();
        let sftp = self.sftp(id).await?;
        let remote = join_remote(remote_dir, &name);
        let flag = self.begin(tid);
        let r = sftp.upload(local, &remote, self.progress(id, name, tid, flag)).await;
        self.end(tid);
        if matches!(&r, Err(e) if e.to_string().contains("cancelada")) {
            let _ = sftp.remove(&remote, false).await; // arquivo parcial no servidor
        }
        r.map_err(s)
    }

    pub async fn sftp_upload_from<R: AsyncRead + Unpin>(
        &self,
        id: u32,
        name: &str,
        src: &mut R,
        total: u64,
        remote_dir: &str,
    ) -> Result<u64, String> {
        let sftp = self.sftp(id).await?;
        let remote = join_remote(remote_dir, name);
        let flag = Arc::new(AtomicBool::new(false));
        sftp.upload_from(src, total, &remote, self.progress(id, name.to_string(), None, flag))
            .await
            .map_err(s)
    }

    /// Limite para abrir arquivos no editor.
    const MAX_EDIT: u64 = 2 * 1024 * 1024;

    pub async fn sftp_read_text(&self, id: u32, path: &str) -> Result<TextFile, String> {
        self.sftp(id).await?.read_text(path, Self::MAX_EDIT).await.map_err(s)
    }

    /// Grava o texto editado. Se `expected_modified` nao bater com o servidor,
    /// o arquivo mudou por fora e nada e gravado. Devolve o novo mtime.
    pub async fn sftp_write_text(
        &self,
        id: u32,
        path: &str,
        content: &str,
        expected_modified: Option<u64>,
    ) -> Result<Option<u64>, String> {
        let sftp = self.sftp(id).await?;
        if let Some(exp) = expected_modified {
            let (_, now) = sftp.stat(path).await.map_err(s)?;
            if now.is_some() && now != Some(exp) {
                return Err("o arquivo mudou no servidor desde que você o abriu; recarregue antes de salvar".into());
            }
        }
        sftp.write_bytes(path, content.as_bytes()).await.map_err(s)?;
        Ok(sftp.stat(path).await.map_err(s)?.1)
    }

    pub async fn sftp_upload_dir(
        &self,
        id: u32,
        local: &Path,
        remote_dir: &str,
        tid: Option<u32>,
    ) -> Result<u64, String> {
        let name = local.file_name().and_then(|n| n.to_str()).unwrap_or("pasta").to_string();
        let sftp = self.sftp(id).await?;
        let flag = self.begin(tid);
        let r = sftp.upload_dir(local, remote_dir, self.progress(id, name, tid, flag)).await;
        self.end(tid);
        r.map_err(s)
    }

    pub async fn sftp_download_dir(
        &self,
        id: u32,
        remote: &str,
        local_parent: &Path,
        tid: Option<u32>,
    ) -> Result<u64, String> {
        let name = remote.trim_end_matches('/').rsplit('/').next().unwrap_or("pasta").to_string();
        let sftp = self.sftp(id).await?;
        let flag = self.begin(tid);
        let r = sftp.download_dir(remote, local_parent, self.progress(id, name, tid, flag)).await;
        self.end(tid);
        r.map_err(s)
    }

    pub async fn sftp_mkdir(&self, id: u32, dir: &str, name: &str) -> Result<(), String> {
        self.sftp(id).await?.mkdir(&join_remote(dir, name)).await.map_err(s)
    }

    /// Pastas sao excluidas com todo o conteudo; a interface pede confirmacao.
    pub async fn sftp_remove(&self, id: u32, path: &str, is_dir: bool) -> Result<(), String> {
        let sftp = self.sftp(id).await?;
        if is_dir {
            sftp.remove_recursive(path).await.map_err(s)
        } else {
            sftp.remove(path, false).await.map_err(s)
        }
    }

    pub async fn sftp_chmod(&self, id: u32, path: &str, mode: u32) -> Result<(), String> {
        self.sftp(id).await?.chmod(path, mode).await.map_err(s)
    }

    pub async fn sftp_rename(&self, id: u32, dir: &str, from: &str, to: &str) -> Result<(), String> {
        self.sftp(id)
            .await?
            .rename(&join_remote(dir, from), &join_remote(dir, to))
            .await
            .map_err(s)
    }

    // ---------- telemetria e ping ----------
    /// Testa conectividade TCP e latencia (ms) para uma lista de servidores em paralelo.
    pub async fn host_ping(&self, targets: Vec<PingTarget>) -> Vec<PingResult> {
        let mut set = tokio::task::JoinSet::new();
        for t in targets {
            set.spawn(async move {
                let start = Instant::now();
                let addr = format!("{}:{}", t.host.trim(), t.port);
                let ok = matches!(
                    tokio::time::timeout(Duration::from_millis(1500), tokio::net::TcpStream::connect(&addr)).await,
                    Ok(Ok(_))
                );
                PingResult {
                    host: t.host,
                    port: t.port,
                    online: ok,
                    latency_ms: if ok { Some(start.elapsed().as_millis().max(1) as u32) } else { None },
                }
            });
        }
        let mut out = Vec::new();
        while let Some(res) = set.join_next().await {
            if let Ok(r) = res {
                out.push(r);
            }
        }
        out
    }

    /// Coleta metricas do servidor remoto via SSH (sem agente) e calcula CPU% / taxa de rede.
    pub async fn ssh_metrics(&self, id: u32) -> Result<ServerMetrics, String> {
        let session = {
            let conns = self.conns.lock().await;
            conns.get(&id).ok_or("sessao inexistente")?.session.clone()
        };
        const CMD: &str = concat!(
            "sh -c '",
            "echo \"===OS===\"; ",
            "if [ -r /etc/os-release ]; then grep -m1 \"^PRETTY_NAME=\" /etc/os-release | cut -d= -f2- | tr -d \"\\\"\"; else uname -sr; fi; ",
            "echo \"===UP===\"; ",
            "uptime -p 2>/dev/null || awk \"{d=int(\\$1/86400);h=int((\\$1%86400)/3600);m=int((\\$1%3600)/60); if(d>0) printf \\\"%dd %dh\\\",d,h; else printf \\\"%dh %dm\\\",h,m}\" /proc/uptime 2>/dev/null; ",
            "echo \"===LOAD===\"; ",
            "cat /proc/loadavg 2>/dev/null; ",
            "echo \"===CPU===\"; ",
            "head -n1 /proc/stat 2>/dev/null; ",
            "echo \"===MEM===\"; ",
            "grep -E \"^(MemTotal|MemAvailable|MemFree|Buffers|Cached|SwapTotal|SwapFree):\" /proc/meminfo 2>/dev/null; ",
            "echo \"===DISK===\"; ",
            "df -P -B1 / /var 2>/dev/null || df -P -k / 2>/dev/null; ",
            "echo \"===NET===\"; ",
            "cat /proc/net/dev 2>/dev/null; ",
            "echo \"===PROC===\"; ",
            "(ps -eo comm,%cpu,%mem --sort=-%cpu 2>/dev/null || ps -eo comm,%cpu,%mem 2>/dev/null) | head -n 6",
            "'"
        );
        let raw = session.exec_command(CMD, Duration::from_secs(4)).await.map_err(s)?;
        let now = Instant::now();
        let mut prev_map = self.metrics_prev.lock().unwrap();
        let prev = prev_map.get(&id);
        let (metrics, cur) = parse_metrics(&raw, prev, now);
        prev_map.insert(id, cur);
        Ok(metrics)
    }
}

fn parse_metrics(raw: &str, prev: Option<&MetricPrev>, now: Instant) -> (ServerMetrics, MetricPrev) {
    let mut section = "";
    let mut os_name = String::new();
    let mut uptime_raw = String::new();
    let mut load_avg = String::new();
    let mut cpu_total: u64 = 0;
    let mut cpu_idle: u64 = 0;
    let mut mem_total_kb: u64 = 0;
    let mut mem_avail_kb: Option<u64> = None;
    let mut mem_free_kb: u64 = 0;
    let mut buffers_kb: u64 = 0;
    let mut cached_kb: u64 = 0;
    let mut swap_total_kb: u64 = 0;
    let mut swap_free_kb: u64 = 0;
    let mut disks: Vec<DiskMetric> = Vec::new();
    let mut disk_is_kb = false;
    let mut rx_bytes: u64 = 0;
    let mut tx_bytes: u64 = 0;
    let mut top_processes: Vec<ProcessMetric> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("===") && trimmed.ends_with("===") {
            section = trimmed;
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        match section {
            "===OS===" => {
                if os_name.is_empty() {
                    os_name = trimmed.to_string();
                }
            }
            "===UP===" => {
                if uptime_raw.is_empty() {
                    uptime_raw = trimmed.to_string();
                }
            }
            "===LOAD===" => {
                let parts: Vec<&str> = trimmed.split_whitespace().take(3).collect();
                if !parts.is_empty() {
                    load_avg = parts.join(", ");
                }
            }
            "===CPU===" => {
                if trimmed.starts_with("cpu ") {
                    let nums: Vec<u64> = trimmed
                        .split_whitespace()
                        .skip(1)
                        .filter_map(|x| x.parse::<u64>().ok())
                        .collect();
                    if nums.len() >= 4 {
                        cpu_total = nums.iter().sum();
                        cpu_idle = nums[3] + nums.get(4).copied().unwrap_or(0);
                    }
                }
            }
            "===MEM===" => {
                let mut parts = trimmed.split_whitespace();
                let key = parts.next().unwrap_or("");
                let val = parts.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
                match key {
                    "MemTotal:" => mem_total_kb = val,
                    "MemAvailable:" => mem_avail_kb = Some(val),
                    "MemFree:" => mem_free_kb = val,
                    "Buffers:" => buffers_kb = val,
                    "Cached:" => cached_kb = val,
                    "SwapTotal:" => swap_total_kb = val,
                    "SwapFree:" => swap_free_kb = val,
                    _ => {}
                }
            }
            "===DISK===" => {
                if trimmed.starts_with("Filesystem") {
                    disk_is_kb = trimmed.contains("1024-blocks") || trimmed.contains("1K-blocks");
                    continue;
                }
                let cols: Vec<&str> = trimmed.split_whitespace().collect();
                if cols.len() >= 6 {
                    let mult = if disk_is_kb { 1024 } else { 1 };
                    let total = cols[1].parse::<u64>().unwrap_or(0).saturating_mul(mult);
                    let used = cols[2].parse::<u64>().unwrap_or(0).saturating_mul(mult);
                    let mount = cols[5].to_string();
                    if total > 0 && !disks.iter().any(|d| d.mount == mount) {
                        let pct = (used as f64 / total as f64 * 100.0) as f32;
                        disks.push(DiskMetric { mount, used_bytes: used, total_bytes: total, pct });
                    }
                }
            }
            "===NET===" => {
                if let Some((iface, rest)) = trimmed.split_once(':') {
                    let iface = iface.trim();
                    if iface != "lo" && !iface.is_empty() {
                        let cols: Vec<u64> = rest
                            .split_whitespace()
                            .filter_map(|x| x.parse::<u64>().ok())
                            .collect();
                        if cols.len() >= 9 {
                            rx_bytes = rx_bytes.saturating_add(cols[0]);
                            tx_bytes = tx_bytes.saturating_add(cols[8]);
                        }
                    }
                }
            }
            "===PROC===" => {
                if trimmed.starts_with("COMMAND") || trimmed.starts_with("COMM") {
                    continue;
                }
                let cols: Vec<&str> = trimmed.split_whitespace().collect();
                if cols.len() >= 3 && top_processes.len() < 5 {
                    let name = cols[0].to_string();
                    let cpu_pct = cols[1].replace(',', ".").parse::<f32>().unwrap_or(0.0);
                    let mem_pct = cols[2].replace(',', ".").parse::<f32>().unwrap_or(0.0);
                    top_processes.push(ProcessMetric { name, cpu_pct, mem_pct });
                }
            }
            _ => {}
        }
    }

    let uptime = uptime_raw
        .strip_prefix("up ")
        .unwrap_or(&uptime_raw)
        .replace(" weeks", "sem")
        .replace(" week", "sem")
        .replace(" days", "d")
        .replace(" day", "d")
        .replace(" hours", "h")
        .replace(" hour", "h")
        .replace(" minutes", "m")
        .replace(" minute", "m")
        .replace(", ", " ");

    let avail_kb = mem_avail_kb.unwrap_or_else(|| mem_free_kb + buffers_kb + cached_kb);
    let mem_used_bytes = mem_total_kb.saturating_sub(avail_kb).saturating_mul(1024);
    let mem_total_bytes = mem_total_kb.saturating_mul(1024);
    let swap_used_bytes = swap_total_kb.saturating_sub(swap_free_kb).saturating_mul(1024);
    let swap_total_bytes = swap_total_kb.saturating_mul(1024);

    let (cpu_pct, rx_bps, tx_bps) = if let Some(p) = prev {
        let dt = now.duration_since(p.at).as_secs_f64().max(0.1);
        let d_total = cpu_total.saturating_sub(p.cpu_total);
        let d_idle = cpu_idle.saturating_sub(p.cpu_idle);
        let cpu = if d_total > 0 {
            ((d_total.saturating_sub(d_idle)) as f64 / d_total as f64 * 100.0).clamp(0.0, 100.0) as f32
        } else {
            0.0
        };
        let rx = (rx_bytes.saturating_sub(p.rx_bytes) as f64 / dt) as u64;
        let tx = (tx_bytes.saturating_sub(p.tx_bytes) as f64 / dt) as u64;
        (cpu, rx, tx)
    } else {
        (0.0, 0, 0)
    };

    let metrics = ServerMetrics {
        os_name: if os_name.is_empty() { "Linux".into() } else { os_name },
        uptime: if uptime.is_empty() { "-".into() } else { uptime },
        load_avg: if load_avg.is_empty() { "-".into() } else { load_avg },
        cpu_pct,
        mem_used_bytes,
        mem_total_bytes,
        swap_used_bytes,
        swap_total_bytes,
        rx_bps,
        tx_bps,
        disks,
        top_processes,
    };
    let cur = MetricPrev { at: now, cpu_total, cpu_idle, rx_bytes, tx_bytes };
    (metrics, cur)
}

#[cfg(test)]
mod tests {
    use super::b64;

    #[test]
    fn base64_confere_com_os_vetores_do_rfc() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"M"), "TQ==");
        assert_eq!(b64(b"Ma"), "TWE=");
        assert_eq!(b64(b"Man"), "TWFu");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
    }
}
