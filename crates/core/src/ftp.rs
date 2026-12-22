//! Cliente FTP e FTPS (TLS explicito, `AUTH TLS`) sobre o suppaftp.
//!
//! Uma conexao de controle fica aberta para navegar (listar, renomear, editar...).
//! Cada transferencia abre a SUA conexao: a navegacao continua livre enquanto um
//! arquivo grande sobe ou desce, e cancelar e so largar essa conexao.
//!
//! Certificados: aceita os validos pela lista da Mozilla (webpki-roots). Os demais
//! (autoassinados, CA interna) seguem o mesmo esquema do SSH: a interface mostra a
//! impressao digital e, se o usuario confiar, ela fica no banco ("ftps://host:porta").

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use suppaftp::list::ListParser;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream};
use suppaftp::types::FileType;
use suppaftp::FtpError;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::sftp::{copy_progress, FileEntry, TextFile};
use crate::ssh::{Error, Result};
use crate::store::Store;

/// Mesmo tipo para FTP e FTPS: sem `into_secure` a conexao fica em texto puro.
type Stream = AsyncRustlsFtpStream;

/// Tempo maximo para abrir a conexao TCP e para cada comando de controle.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Conexao de controle parada ha mais que isso: testa com NOOP antes de usar.
const IDLE_CHECK: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub struct FtpConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// `true` = FTPS (TLS explicito). Sem TLS, senha e arquivos trafegam abertos.
    pub secure: bool,
}

/// Falha ao conectar. `Untrusted` = o certificado nao foi aceito e a interface
/// precisa perguntar ao usuario (impressao digital SHA256).
pub enum ConnectError {
    Untrusted { id: String, fingerprint: String },
    Other(Error),
}

impl From<Error> for ConnectError {
    fn from(e: Error) -> Self {
        ConnectError::Other(e)
    }
}

/// Chave do certificado no banco de impressoes digitais.
pub fn trust_id(host: &str, port: u16) -> String {
    format!("ftps://{host}:{port}")
}

/// SHA256 do certificado (DER), em hexadecimal separado por ":", como nos navegadores.
fn fingerprint(der: &[u8]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, der);
    let hex: Vec<String> = d.as_ref().iter().map(|b| format!("{b:02X}")).collect();
    format!("SHA256:{}", hex.join(":"))
}

/// Aceita certificado valido pela CA ou com impressao digital ja confirmada.
struct Verifier {
    inner: Arc<WebPkiServerVerifier>,
    store: Arc<Store>,
    id: String,
    /// Impressao digital do certificado recusado (para perguntar ao usuario).
    seen: Arc<StdMutex<Option<String>>>,
}

impl std::fmt::Debug for Verifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Verifier({})", self.id)
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let by_ca = self
            .inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now);
        if by_ca.is_ok() {
            return by_ca;
        }
        let fp = fingerprint(end_entity.as_ref());
        // Erro ao ler o banco: por seguranca, recusa.
        if matches!(self.store.known_fingerprint(&self.id), Ok(Some(k)) if k == fp) {
            return Ok(ServerCertVerified::assertion());
        }
        *self.seen.lock().unwrap_or_else(|p| p.into_inner()) = Some(fp);
        by_ca
    }

    // A assinatura do handshake e conferida sempre, com a chave do certificado.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

struct Tls {
    /// Uma configuracao por cliente: controle e dados compartilham o cache de sessao
    /// TLS (varios servidores exigem que o canal de dados reaproveite a sessao).
    config: Arc<ClientConfig>,
    seen: Arc<StdMutex<Option<String>>>,
}

fn tls_config(store: Arc<Store>, id: String) -> Result<Tls> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|e| Error::Ftp(format!("TLS: {e}")))?;
    let seen = Arc::new(StdMutex::new(None));
    let verifier = Verifier { inner, store, id, seen: seen.clone() };
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::Ftp(format!("TLS: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok(Tls { config: Arc::new(config), seen })
}

/// Texto que o servidor mandou (ex.: "550 No such file or directory").
fn server_text(e: &FtpError) -> String {
    match e {
        FtpError::UnexpectedResponse(r) => {
            let body = String::from_utf8_lossy(&r.body).trim().to_string();
            if body.is_empty() { format!("código {}", r.status.code()) } else { body }
        }
        FtpError::ConnectionError(io) => format!("conexão: {io}"),
        other => other.to_string(),
    }
}

fn friendly(op: &str, path: &str, e: FtpError) -> Error {
    Error::Ftp(format!("não foi possível {op} '{path}': {}", server_text(&e)))
}

fn plain(e: FtpError) -> Error {
    Error::Ftp(server_text(&e))
}

fn local_err(e: impl std::fmt::Display) -> Error {
    Error::Ftp(e.to_string())
}

fn copy_err(e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::Interrupted {
        Error::Msg("transferência cancelada".into())
    } else {
        Error::Ftp(e.to_string())
    }
}

/// A conexao caiu (o servidor fechou por inatividade, rede, etc.)?
fn is_dead(e: &FtpError) -> bool {
    match e {
        FtpError::ConnectionError(_) | FtpError::BadResponse => true,
        // 421: servidor encerrando a conexao (tempo ocioso esgotado).
        FtpError::UnexpectedResponse(r) => r.status.code() == 421,
        _ => false,
    }
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

fn secs(t: std::time::SystemTime) -> Option<u64> {
    t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs()).filter(|s| *s > 0)
}

/// Converte `modify=YYYYMMDDHHMMSS[.sss]` (UTC, RFC 3659) para segundos Unix.
fn parse_mlsd_time(v: &str) -> Option<u64> {
    let base = v.split('.').next()?;
    if base.len() < 14 || !base.is_ascii() {
        return None;
    }
    let y: i16 = base[0..4].parse().ok()?;
    let mo: i8 = base[4..6].parse().ok()?;
    let d: i8 = base[6..8].parse().ok()?;
    let h: i8 = base[8..10].parse().ok()?;
    let mi: i8 = base[10..12].parse().ok()?;
    let s: i8 = base[12..14].parse().ok()?;
    let dt = jiff::civil::DateTime::new(y, mo, d, h, mi, s, 0).ok()?;
    let ts = jiff::tz::Offset::UTC.to_timestamp(dt).ok()?;
    u64::try_from(ts.as_second()).ok().filter(|&x| x > 0)
}

/// Fallback para linhas MLSD que `suppaftp` nao aceita (ex.: `type=OS.unix=slink:...`).
fn parse_mlsd_fallback(line: &str) -> Option<FileEntry> {
    let (facts, raw_name) = line.split_once(' ')?;
    let name = raw_name.trim_end_matches(&['\r', '\n'][..]);
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    let mut is_dir = false;
    let mut is_symlink = false;
    let mut size = 0u64;
    let mut modified = None;
    for part in facts.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            match k.to_ascii_lowercase().as_str() {
                "type" => {
                    let vl = v.to_ascii_lowercase();
                    if vl == "cdir" || vl == "pdir" {
                        return None;
                    }
                    if vl == "dir" {
                        is_dir = true;
                    } else if vl.contains("slink") || vl.contains("symlink") {
                        is_symlink = true;
                    }
                }
                "size" => size = v.parse::<u64>().unwrap_or(0),
                "modify" => modified = parse_mlsd_time(v),
                _ => {}
            }
        }
    }
    Some(FileEntry { name: name.to_string(), is_dir, is_symlink, size, modified, mode: None })
}

/// Lista o conteudo de `dir` (MLSD; se o servidor nao tiver, LIST em formato Unix ou DOS).
/// Deixa a conexao com `dir` como pasta atual.
async fn list_on(ftp: &mut Stream, dir: &str, mlsd: &mut Option<bool>) -> Result<Vec<FileEntry>> {
    ftp.cwd(dir).await.map_err(|e| friendly("abrir a pasta", dir, e))?;
    let mut out = Vec::new();
    let mut links = Vec::new();
    let mut mlsd_entries: Option<Vec<FileEntry>> = None;
    if *mlsd != Some(false) {
        match ftp.mlsd(None).await {
            Ok(lines) => {
                *mlsd = Some(true);
                let mut items = Vec::new();
                for l in &lines {
                    if let Ok(f) = ListParser::parse_mlsd(l) {
                        let name = f.name().to_string();
                        if name.is_empty() || name == "." || name == ".." {
                            continue;
                        }
                        items.push(FileEntry {
                            name,
                            is_dir: f.is_directory(),
                            is_symlink: f.is_symlink(),
                            size: f.size() as u64,
                            modified: secs(f.modified()),
                            mode: None,
                        });
                    } else if let Some(entry) = parse_mlsd_fallback(l) {
                        items.push(entry);
                    }
                }
                mlsd_entries = Some(items);
            }
            Err(e) if is_dead(&e) => return Err(plain(e)),
            Err(_) => *mlsd = Some(false),
        }
    }
    if let Some(items) = mlsd_entries {
        for item in items {
            if item.is_symlink {
                links.push(out.len());
            }
            out.push(item);
        }
    } else {
        let lines = ftp.list(None).await.map_err(|e| friendly("listar", dir, e))?;
        let files: Vec<_> = lines
            .iter()
            .filter_map(|l| ListParser::parse_posix(l).or_else(|_| ListParser::parse_dos(l)).ok())
            .collect();
        for f in files {
            let name = f.name().to_string();
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            if f.is_symlink() {
                links.push(out.len());
            }
            out.push(FileEntry {
                name,
                is_dir: f.is_directory(),
                is_symlink: f.is_symlink(),
                size: f.size() as u64,
                modified: secs(f.modified()),
                mode: None,
            });
        }
    }
    // Link simbolico: se der para entrar, e uma pasta.
    if !links.is_empty() {
        for i in links {
            let target = join(dir, &out[i].name);
            out[i].is_dir = ftp.cwd(&target).await.is_ok();
        }
        ftp.cwd(dir).await.map_err(|e| friendly("abrir a pasta", dir, e))?;
    }
    out.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(out)
}

/// Baixa `remote` para `dst` pela conexao `ftp`.
async fn retr_on<W: AsyncWrite + Unpin>(
    ftp: &mut Stream,
    remote: &str,
    dst: &mut W,
    on: &mut impl FnMut(u64, u64) -> bool,
) -> Result<u64> {
    let total = ftp.size(remote).await.map(|n| n as u64).unwrap_or(0);
    let mut src = ftp.retr_as_stream(remote).await.map_err(|e| friendly("baixar", remote, e))?;
    let n = copy_progress(&mut src, dst, total, on).await.map_err(copy_err)?;
    src.finish().await.map_err(|e| friendly("baixar", remote, e))?;
    dst.flush().await.map_err(local_err)?;
    Ok(n)
}

/// Envia de `src` para `remote` pela conexao `ftp`.
async fn stor_on<R: AsyncRead + Unpin>(
    ftp: &mut Stream,
    src: &mut R,
    total: u64,
    remote: &str,
    on: &mut impl FnMut(u64, u64) -> bool,
) -> Result<u64> {
    let mut dst = ftp.put_with_stream(remote).await.map_err(|e| friendly("enviar", remote, e))?;
    let n = copy_progress(src, &mut dst, total, on).await.map_err(copy_err)?;
    dst.flush().await.map_err(local_err)?;
    dst.finish().await.map_err(|e| friendly("enviar", remote, e))?;
    Ok(n)
}

/// Exclui `path` e tudo dentro (links sao apagados como arquivos, nunca seguidos).
fn remove_tree<'a>(
    ftp: &'a mut Stream,
    path: &'a str,
    mlsd: &'a mut Option<bool>,
) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(Error::Ftp("recusado: não apago a raiz do servidor".into()));
        }
        for e in list_on(ftp, trimmed, mlsd).await? {
            let child = join(trimmed, &e.name);
            if e.is_dir && !e.is_symlink {
                remove_tree(ftp, &child, mlsd).await?;
            } else {
                ftp.rm(&child).await.map_err(|err| friendly("excluir", &child, err))?;
            }
        }
        // Sai da pasta antes de remove-la (alguns servidores recusam a pasta atual).
        let _ = ftp.cdup().await;
        ftp.rmdir(trimmed).await.map_err(|e| friendly("excluir a pasta", trimmed, e))
    })
}

struct Main {
    ftp: Option<Stream>,
    last: Instant,
    /// O servidor aceita MLSD? `None` = ainda nao testado.
    mlsd: Option<bool>,
}

pub struct FtpClient {
    cfg: FtpConfig,
    tls: Option<Tls>,
    main: Mutex<Main>,
    /// Pasta inicial do usuario (resposta do PWD logo apos o login).
    home: String,
}

impl FtpClient {
    /// Conecta e faz login. Certificado nao confiavel vira `ConnectError::Untrusted`.
    pub async fn connect(cfg: FtpConfig, store: Arc<Store>) -> std::result::Result<Self, ConnectError> {
        let tls = if cfg.secure { Some(tls_config(store, trust_id(&cfg.host, cfg.port))?) } else { None };
        let mut me = Self {
            cfg,
            tls,
            main: Mutex::new(Main { ftp: None, last: Instant::now(), mlsd: None }),
            home: "/".into(),
        };
        let mut ftp = match me.open().await {
            Ok(f) => f,
            Err(e) => {
                let seen = me.tls.as_ref().and_then(|t| t.seen.lock().unwrap_or_else(|p| p.into_inner()).take());
                return Err(match seen {
                    Some(fingerprint) => ConnectError::Untrusted {
                        id: trust_id(&me.cfg.host, me.cfg.port),
                        fingerprint,
                    },
                    None => ConnectError::Other(e),
                });
            }
        };
        me.home = ftp.pwd().await.unwrap_or_else(|_| "/".into());
        me.main.get_mut().ftp = Some(ftp);
        Ok(me)
    }

    pub fn is_secure(&self) -> bool {
        self.cfg.secure
    }

    /// Abre uma conexao nova, ja autenticada e em modo binario.
    async fn open(&self) -> Result<Stream> {
        let addr = (self.cfg.host.as_str(), self.cfg.port);
        let mut ftp = tokio::time::timeout(CONNECT_TIMEOUT, Stream::connect(addr))
            .await
            .map_err(|_| Error::Ftp(format!("tempo esgotado ao conectar em {}:{}", self.cfg.host, self.cfg.port)))?
            .map_err(|e| Error::Ftp(format!("não foi possível conectar em {}:{}: {}", self.cfg.host, self.cfg.port, server_text(&e))))?;
        // Servidor atras de NAT costuma anunciar o IP interno no PASV: usa o do controle.
        ftp.set_passive_nat_workaround(true);
        if let Some(tls) = &self.tls {
            let conn = AsyncRustlsConnector::from(tokio_rustls::TlsConnector::from(tls.config.clone()));
            ftp = ftp.into_secure(conn, &self.cfg.host).await.map_err(|e| match e {
                FtpError::UnexpectedResponse(_) => Error::Ftp(
                    "o servidor não aceitou TLS (AUTH TLS). Ele pode não ter FTPS; \
                     use FTP sem criptografia só se a rede for confiável."
                        .into(),
                ),
                other => Error::Ftp(format!("falha no TLS: {}", server_text(&other))),
            })?;
        }
        ftp.login(self.cfg.user.as_str(), self.cfg.password.as_str()).await.map_err(|e| match &e {
            FtpError::UnexpectedResponse(r) if r.status.code() == 530 => {
                Error::Auth("usuário ou senha incorretos".into())
            }
            _ => Error::Ftp(format!("login recusado: {}", server_text(&e))),
        })?;
        // Nomes com acento: Windows/IIS e FileZilla Server so usam UTF-8 se pedirem.
        let _ = ftp.opts("UTF8", Some("ON")).await;
        ftp.transfer_type(FileType::Binary).await.map_err(plain)?;
        Ok(ftp)
    }

    /// Conexao de controle pronta para uso (reabre se o servidor a fechou).
    async fn main(&self) -> Result<tokio::sync::MutexGuard<'_, Main>> {
        let mut g = self.main.lock().await;
        let idle = g.last.elapsed() >= IDLE_CHECK;
        if let (true, Some(ftp)) = (idle, g.ftp.as_mut()) {
            let alive = matches!(tokio::time::timeout(CONNECT_TIMEOUT, ftp.noop()).await, Ok(Ok(())));
            if !alive {
                g.ftp = None;
            }
        }
        if g.ftp.is_none() {
            g.ftp = Some(self.open().await?);
        }
        g.last = Instant::now();
        Ok(g)
    }

    /// Roda `op` na conexao de controle. Se ela tiver caido no meio, reabre e tenta
    /// mais uma vez (as operacoes daqui sao seguras de repetir).
    async fn with_main<T>(
        &self,
        op: impl for<'a> Fn(&'a mut Stream, &'a mut Option<bool>) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
    ) -> Result<T> {
        for attempt in 0..2 {
            let mut g = self.main().await?;
            let Main { ftp, mlsd, .. } = &mut *g;
            let r = op(ftp.as_mut().expect("conexao aberta em main()"), mlsd).await;
            g.last = Instant::now();
            match r {
                Err(Error::Ftp(ref m)) if attempt == 0 && m.contains("conexão:") => g.ftp = None,
                other => return other,
            }
        }
        Err(Error::Ftp("a conexão com o servidor caiu".into()))
    }

    /// Caminho absoluto de `path` ("." ou vazio = pasta inicial).
    pub async fn canonical(&self, path: &str) -> Result<String> {
        if path.is_empty() || path == "." {
            return Ok(self.home.clone());
        }
        let path = path.to_string();
        self.with_main(move |ftp, _| {
            let path = path.clone();
            Box::pin(async move {
                ftp.cwd(&path).await.map_err(|e| friendly("abrir a pasta", &path, e))?;
                ftp.pwd().await.map_err(plain)
            })
        })
        .await
    }

    pub async fn list(&self, path: &str) -> Result<Vec<FileEntry>> {
        let path = path.to_string();
        self.with_main(move |ftp, mlsd| {
            let path = path.clone();
            Box::pin(async move { list_on(ftp, &path, mlsd).await })
        })
        .await
    }

    /// Tamanho e data de modificacao (MDTM, em UTC). Sem suporte no servidor: `None`.
    pub async fn stat(&self, path: &str) -> Result<(u64, Option<u64>)> {
        let path = path.to_string();
        self.with_main(move |ftp, _| {
            let path = path.clone();
            Box::pin(async move {
                let size = ftp.size(&path).await.map_err(|e| friendly("consultar", &path, e))? as u64;
                let modified = ftp
                    .mdtm(&path)
                    .await
                    .ok()
                    .and_then(|dt| dt.to_zoned_datetime(jiff::tz::TimeZone::UTC).ok())
                    .map(|z| z.timestamp().as_second())
                    .and_then(|s| u64::try_from(s).ok());
                Ok((size, modified))
            })
        })
        .await
    }

    pub async fn read_text(&self, path: &str, max: u64) -> Result<TextFile> {
        let (size, modified) = self.stat(path).await?;
        if size > max {
            return Err(Error::Ftp(format!(
                "arquivo grande demais para editar aqui ({size} bytes; limite {max}). Baixe-o."
            )));
        }
        let path = path.to_string();
        let buf = self
            .with_main(move |ftp, _| {
                let path = path.clone();
                Box::pin(async move {
                    let mut src = ftp.retr_as_stream(&path).await.map_err(|e| friendly("abrir", &path, e))?;
                    let mut buf = Vec::new();
                    (&mut src).take(max + 1).read_to_end(&mut buf).await.map_err(local_err)?;
                    if buf.len() as u64 > max {
                        // Larga o resto: o proximo comando le a resposta pendente.
                        drop(src);
                        return Err(Error::Ftp("arquivo grande demais para editar aqui".into()));
                    }
                    src.finish().await.map_err(|e| friendly("abrir", &path, e))?;
                    Ok(buf)
                })
            })
            .await?;
        if buf.contains(&0) {
            return Err(Error::Ftp("parece um arquivo binário; não dá para editar como texto".into()));
        }
        let content = String::from_utf8(buf)
            .map_err(|_| Error::Ftp("o arquivo não está em UTF-8; não dá para editar como texto".into()))?;
        Ok(TextFile { content, size, modified })
    }

    pub async fn write_bytes(&self, path: &str, data: &[u8]) -> Result<()> {
        let path = path.to_string();
        let data = Arc::new(data.to_vec());
        self.with_main(move |ftp, _| {
            let (path, data) = (path.clone(), data.clone());
            Box::pin(async move {
                let mut dst = ftp.put_with_stream(&path).await.map_err(|e| friendly("gravar", &path, e))?;
                dst.write_all(&data).await.map_err(local_err)?;
                dst.flush().await.map_err(local_err)?;
                dst.finish().await.map_err(|e| friendly("gravar", &path, e))
            })
        })
        .await
    }

    pub async fn mkdir(&self, path: &str) -> Result<()> {
        let path = path.to_string();
        self.with_main(move |ftp, _| {
            let path = path.clone();
            Box::pin(async move { ftp.mkdir(&path).await.map_err(|e| friendly("criar a pasta", &path, e)) })
        })
        .await
    }

    pub async fn remove(&self, path: &str, is_dir: bool) -> Result<()> {
        let path = path.to_string();
        self.with_main(move |ftp, _| {
            let path = path.clone();
            Box::pin(async move {
                if is_dir {
                    ftp.rmdir(&path).await.map_err(|e| friendly("excluir a pasta", &path, e))
                } else {
                    ftp.rm(&path).await.map_err(|e| friendly("excluir", &path, e))
                }
            })
        })
        .await
    }

    pub async fn remove_recursive(&self, path: &str) -> Result<()> {
        let path = path.to_string();
        self.with_main(move |ftp, mlsd| {
            let path = path.clone();
            Box::pin(async move { remove_tree(ftp, &path, mlsd).await })
        })
        .await
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (from.to_string(), to.to_string());
        self.with_main(move |ftp, _| {
            let (from, to) = (from.clone(), to.clone());
            Box::pin(async move { ftp.rename(&from, &to).await.map_err(|e| friendly("renomear", &from, e)) })
        })
        .await
    }

    /// `SITE CHMOD`: comum em servidores Unix, mas fora do padrao FTP.
    pub async fn chmod(&self, path: &str, mode: u32) -> Result<()> {
        // Quebra de linha no nome viraria outro comando no canal de controle.
        if mode > 0o7777 || path.contains(['\r', '\n']) {
            return Err(Error::Ftp("permissões ou caminho inválidos".into()));
        }
        let path = path.to_string();
        self.with_main(move |ftp, _| {
            let path = path.clone();
            Box::pin(async move {
                ftp.site(format!("CHMOD {mode:o} {path}"))
                    .await
                    .map(|_| ())
                    .map_err(|e| friendly("mudar as permissões de", &path, e))
            })
        })
        .await
    }

    // ---------- transferencias (cada uma na sua conexao) ----------

    /// Conexao exclusiva para uma transferencia; fecha educadamente ao terminar.
    async fn finish_transfer(mut ftp: Stream) {
        let _ = tokio::time::timeout(Duration::from_secs(5), ftp.quit()).await;
    }

    pub async fn download_to<W: AsyncWrite + Unpin>(
        &self,
        remote: &str,
        dst: &mut W,
        mut on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        let mut ftp = self.open().await?;
        let r = retr_on(&mut ftp, remote, dst, &mut on).await;
        if r.is_ok() {
            Self::finish_transfer(ftp).await;
        }
        r
    }

    pub async fn download(&self, remote: &str, local: &Path, on: impl FnMut(u64, u64) -> bool) -> Result<u64> {
        let mut dst = tokio::fs::File::create(local).await.map_err(local_err)?;
        self.download_to(remote, &mut dst, on).await
    }

    pub async fn upload_from<R: AsyncRead + Unpin>(
        &self,
        src: &mut R,
        total: u64,
        remote: &str,
        mut on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        let mut ftp = self.open().await?;
        let r = stor_on(&mut ftp, src, total, remote, &mut on).await;
        if r.is_ok() {
            Self::finish_transfer(ftp).await;
        }
        r
    }

    pub async fn upload(&self, local: &Path, remote: &str, on: impl FnMut(u64, u64) -> bool) -> Result<u64> {
        let mut src = tokio::fs::File::open(local).await.map_err(local_err)?;
        let total = src.metadata().await.map(|m| m.len()).unwrap_or(0);
        self.upload_from(&mut src, total, remote, on).await
    }

    /// Envia uma pasta inteira (recursivo). Links simbolicos locais sao ignorados.
    pub async fn upload_dir(
        &self,
        local: &Path,
        remote_parent: &str,
        mut on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        let name = local
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::Msg("nome de pasta inválido".into()))?;
        let remote_root = join(remote_parent, name);

        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut files: Vec<(PathBuf, u64)> = Vec::new();
        let mut stack = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            let mut rd = tokio::fs::read_dir(local.join(&rel)).await.map_err(local_err)?;
            while let Some(e) = rd.next_entry().await.map_err(local_err)? {
                let ft = e.file_type().await.map_err(local_err)?;
                let child = rel.join(e.file_name());
                if ft.is_symlink() {
                    continue;
                } else if ft.is_dir() {
                    dirs.push(child.clone());
                    stack.push(child);
                } else if ft.is_file() {
                    files.push((child, e.metadata().await.map_err(local_err)?.len()));
                }
            }
        }
        // Pais antes dos filhos.
        dirs.sort_by_key(|d| d.components().count());
        let total: u64 = files.iter().map(|f| f.1).sum();
        let rpath = |rel: &Path| -> String {
            let parts: Vec<String> =
                rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            format!("{remote_root}/{}", parts.join("/"))
        };

        let mut ftp = self.open().await?;
        let _ = ftp.mkdir(&remote_root).await; // pode ja existir
        for d in &dirs {
            let _ = ftp.mkdir(&rpath(d)).await;
        }
        let mut base = 0u64;
        for (rel, size) in &files {
            let mut f = tokio::fs::File::open(local.join(rel)).await.map_err(local_err)?;
            let mut each = |d: u64, _t: u64| on(base + d, total);
            stor_on(&mut ftp, &mut f, *size, &rpath(rel), &mut each).await?;
            base += size;
        }
        Self::finish_transfer(ftp).await;
        Ok(base)
    }

    /// Baixa uma pasta inteira para dentro de `local_parent` (recursivo; links ignorados).
    pub async fn download_dir(
        &self,
        remote: &str,
        local_parent: &Path,
        mut on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        let remote = remote.trim_end_matches('/');
        let name = remote.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("pasta");
        let safe = |n: &str| !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', ':', '\0']);
        if !safe(name) {
            return Err(Error::Msg(format!("nome de pasta recusado: {name}")));
        }
        let local_root = local_parent.join(name);

        let mut ftp = self.open().await?;
        let mut mlsd = None;
        let mut dirs: Vec<String> = Vec::new();
        let mut files: Vec<(String, u64)> = Vec::new();
        let mut stack = vec![String::new()];
        while let Some(rel) = stack.pop() {
            let dir = if rel.is_empty() { remote.to_string() } else { format!("{remote}/{rel}") };
            for e in list_on(&mut ftp, &dir, &mut mlsd).await? {
                if !safe(&e.name) {
                    // Nome vindo do servidor que sairia da pasta de destino.
                    return Err(Error::Msg(format!("nome de arquivo inseguro no servidor: {:?}", e.name)));
                }
                if e.is_symlink {
                    continue;
                }
                let child = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
                if e.is_dir {
                    dirs.push(child.clone());
                    stack.push(child);
                } else {
                    files.push((child, e.size));
                }
            }
        }
        let total: u64 = files.iter().map(|f| f.1).sum();
        tokio::fs::create_dir_all(&local_root).await.map_err(local_err)?;
        for d in &dirs {
            tokio::fs::create_dir_all(local_root.join(d)).await.map_err(local_err)?;
        }
        let mut base = 0u64;
        for (rel, size) in &files {
            let mut dst = tokio::fs::File::create(local_root.join(rel)).await.map_err(local_err)?;
            let mut each = |d: u64, _t: u64| on(base + d, total);
            retr_on(&mut ftp, &format!("{remote}/{rel}"), &mut dst, &mut each).await?;
            base += size;
        }
        Self::finish_transfer(ftp).await;
        Ok(base)
    }

    /// Encerra a conexao de controle (QUIT).
    pub async fn close(&self) {
        if let Some(mut ftp) = self.main.lock().await.ftp.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), ftp.quit()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impressao_digital_em_hex() {
        let fp = fingerprint(b"abc");
        assert!(fp.starts_with("SHA256:BA:78:16:BF:"));
        assert_eq!(fp.len(), "SHA256:".len() + 32 * 3 - 1);
    }

    #[test]
    fn junta_caminhos() {
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/x", "a"), "/x/a");
    }

    #[test]
    fn parse_mlsd_fallback_le_modify() {
        let e = parse_mlsd_fallback(
            "type=OS.unix=slink:/var/www;size=42;modify=20260415123045.123; www\r\n",
        )
        .expect("entry");
        assert_eq!(e.name, "www");
        assert!(e.is_symlink);
        assert_eq!(e.size, 42);
        assert_eq!(e.modified, Some(1_776_256_245));
    }
}
