//! AceSSH web: serve a mesma interface do desktop e conversa com ela por
//! WebSocket (comandos + eventos) e HTTP (upload/download de arquivos).
//!
//! Autenticacao:
//! - com contas (`acessh-server adduser <nome>`): usuario + senha (Argon2), cada
//!   conta com seus proprios servidores salvos e sessoes;
//! - sem contas: token unico (ACESSH_TOKEN ou gerado na hora).
//!
//! HTTPS: defina ACESSH_TLS_CERT e ACESSH_TLS_KEY (arquivos PEM) ou coloque
//! atras de um proxy HTTPS. Sem TLS, o bind fora de loopback e recusado.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use acessh_core::engine::{ConnectArgs, Emit, Engine, PingTarget};
use acessh_core::hosts::SavedHost;
use acessh_core::snippets::Snippet;
use argon2::password_hash::phc::PasswordHash;
use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::{SinkExt, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};
use tokio_util::io::{ReaderStream, StreamReader};
use tower_http::services::ServeDir;

const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
const MAX_FAILS: u32 = 5;
const LOCK_WINDOW: Duration = Duration::from_secs(300);

/// Motor + canal de eventos de um usuario (ou do usuario unico do modo token).
struct Ctx {
    engine: Arc<Engine>,
    events: broadcast::Sender<String>,
}

struct App {
    data: PathBuf,
    token: String,
    ctxs: Mutex<HashMap<String, Arc<Ctx>>>,
    /// token de sessao -> (chave do contexto, criado em)
    sessions: Mutex<HashMap<String, (String, Instant)>>,
    /// tentativas de login falhas: chave -> (quantidade, desde)
    fails: Mutex<HashMap<String, (u32, Instant)>>,
    /// bilhetes de download de uso unico: bilhete -> (contexto, sessao SSH, caminho, criado em)
    tickets: Mutex<HashMap<String, (String, u32, String, Instant)>>,
}

impl App {
    /// Contexto do usuario `key`, criado na primeira vez (pasta de dados propria).
    fn ctx(&self, key: &str) -> Result<Arc<Ctx>, String> {
        let mut map = self.ctxs.lock().unwrap();
        if let Some(c) = map.get(key) {
            return Ok(c.clone());
        }
        let dir = if key == "default" {
            self.data.clone()
        } else {
            self.data.join("users").join(key)
        };
        let (events, _) = broadcast::channel::<String>(4096);
        let ev_tx = events.clone();
        let emit: Emit = Arc::new(move |ev| {
            if let Ok(s) = serde_json::to_string(&ev) {
                let _ = ev_tx.send(s);
            }
        });
        let c = Arc::new(Ctx { engine: Engine::new(dir, emit)?, events });
        map.insert(key.to_string(), c.clone());
        Ok(c)
    }

    fn new_session(&self, key: &str) -> String {
        let tok = uuid::Uuid::new_v4().simple().to_string();
        let mut s = self.sessions.lock().unwrap();
        s.retain(|_, v| v.1.elapsed() < SESSION_TTL);
        s.insert(tok.clone(), (key.to_string(), Instant::now()));
        tok
    }

    fn session_key(&self, tok: &str) -> Option<String> {
        let s = self.sessions.lock().unwrap();
        s.get(tok).filter(|v| v.1.elapsed() < SESSION_TTL).map(|v| v.0.clone())
    }

    fn locked(&self, who: &str) -> bool {
        let f = self.fails.lock().unwrap();
        f.get(who).is_some_and(|(n, t)| *n >= MAX_FAILS && t.elapsed() < LOCK_WINDOW)
    }

    fn register_fail(&self, who: &str) {
        let mut f = self.fails.lock().unwrap();
        let e = f.entry(who.to_string()).or_insert((0, Instant::now()));
        if e.1.elapsed() >= LOCK_WINDOW {
            *e = (0, Instant::now());
        }
        e.0 += 1;
    }
}

// ---------- contas ----------
#[derive(Serialize, Deserialize, Clone)]
struct UserRec {
    user: String,
    hash: String,
}

/// Abre `data/server.db` (contas do modo web). Na primeira vez importa o `users.json`
/// antigo e o apaga. Um `users.json` ilegivel impede o inicio: cair para o modo de
/// token sem querer abriria o servidor com outra forma de login.
fn users_db(data: &std::path::Path) -> Result<rusqlite::Connection, String> {
    let s = |e: rusqlite::Error| e.to_string();
    let mut conn = rusqlite::Connection::open(data.join("server.db")).map_err(s)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(s)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS users (
             user TEXT PRIMARY KEY NOT NULL COLLATE NOCASE,
             hash TEXT NOT NULL
         );",
    )
    .map_err(s)?;
    let legacy = data.join("users.json");
    match std::fs::read_to_string(&legacy) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", legacy.display())),
        Ok(text) => {
            let list: Vec<UserRec> = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("{} ilegível ({e}); corrija ou remova o arquivo", legacy.display()))?;
            let tx = conn.transaction().map_err(s)?;
            for u in &list {
                tx.execute(
                    "INSERT INTO users (user, hash) VALUES (?1, ?2)
                     ON CONFLICT(user) DO UPDATE SET hash = excluded.hash",
                    rusqlite::params![u.user, u.hash],
                )
                .map_err(s)?;
            }
            tx.commit().map_err(s)?;
            std::fs::remove_file(&legacy).map_err(|e| format!("não foi possível apagar {}: {e}", legacy.display()))?;
            eprintln!("AceSSH: {} conta(s) importada(s) de {}", list.len(), legacy.display());
        }
    }
    Ok(conn)
}

fn load_users(data: &std::path::Path) -> Result<Vec<UserRec>, String> {
    let conn = users_db(data)?;
    let mut st = conn.prepare("SELECT user, hash FROM users ORDER BY user").map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| Ok(UserRec { user: r.get(0)?, hash: r.get(1)? }))
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

/// Cria ou troca a senha de uma conta (nome sem diferenciar maiusculas).
fn put_user(data: &std::path::Path, u: &UserRec) -> Result<(), String> {
    let conn = users_db(data)?;
    conn.execute("DELETE FROM users WHERE user = ?1", [&u.user]).map_err(|e| e.to_string())?;
    conn.execute("INSERT INTO users (user, hash) VALUES (?1, ?2)", rusqlite::params![u.user, u.hash])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Remove a conta. `Ok(false)` = nao existia.
fn delete_user(data: &std::path::Path, name: &str) -> Result<bool, String> {
    let conn = users_db(data)?;
    let n = conn.execute("DELETE FROM users WHERE user = ?1", [name]).map_err(|e| e.to_string())?;
    Ok(n > 0)
}

fn valid_username(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 32
        && n != "default"
        && n.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn hash_password(pw: &str) -> Result<String, String> {
    Argon2::default().hash_password(pw.as_bytes()).map(|h| h.to_string()).map_err(|e| e.to_string())
}

fn verify_password(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
        .unwrap_or(false)
}

/// Comparacao sem atalho por tamanho do prefixo igual (evita vazar o token por tempo).
fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= (a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0)) as usize;
    }
    diff == 0
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Args {
    id: u32,
    mode: u32,
    path: Option<String>,
    dir: String,
    name: String,
    from: String,
    to: String,
    is_dir: bool,
    remote: String,
    text: String,
    content: String,
    expected_modified: Option<u64>,
    data: Vec<u8>,
    cols: u32,
    rows: u32,
    prompt_id: u32,
    accept: bool,
    pass: Option<String>,
    answers: Option<Vec<String>>,
    snippet: Option<Snippet>,
    host: Option<SavedHost>,
    key: String,
    host_id: String,
    value: Option<String>,
    on: bool,
    ts: Option<i64>,
    args: Option<ConnectArgs>,
    targets: Option<Vec<PingTarget>>,
}

fn val<T: serde::Serialize>(v: T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

async fn dispatch(app: &App, key: &str, ctx: &Ctx, cmd: &str, raw: Value) -> Result<Value, String> {
    let a: Args = serde_json::from_value(raw).map_err(|e| format!("argumentos invalidos: {e}"))?;
    let e = &ctx.engine;
    match cmd {
        "app_info" => val(env!("CARGO_PKG_VERSION")),
        "list_hosts" => val(e.list_hosts()?),
        "save_host" => val(e.save_host(a.host.ok_or("host ausente")?)?),
        "delete_host" => val(e.delete_host(&a.name)?),
        "import_file" => val(e.import_file(&a.text)?),
        "ssh_connect" => val(e.connect(a.args.ok_or("args ausente")?).await?),
        "host_ping" => val(e.host_ping(a.targets.unwrap_or_default()).await),
        "ssh_metrics" => val(e.ssh_metrics(a.id).await?),
        "host_key_answer" => {
            e.answer_host_key(a.prompt_id, a.accept);
            Ok(Value::Null)
        }
        "passphrase_answer" => {
            e.answer_passphrase(a.prompt_id, a.pass);
            Ok(Value::Null)
        }
        "kbd_answer" => {
            e.answer_kbd(a.prompt_id, a.answers);
            Ok(Value::Null)
        }
        "list_snippets" => val(e.list_snippets()?),
        "known_hosts_list" => val(e.known_hosts()?),
        "known_host_forget" => val(e.forget_known_host(&a.host_id)?),
        "favorites_list" => val(e.favorites()?),
        "favorite_set" => val(e.set_favorite(&a.name, a.on)?),
        "recents_list" => val(e.recents()?),
        "recent_add" => val(e.add_recent(&a.host.ok_or("host ausente")?, a.ts)?),
        "recent_remove" => val(e.remove_recent(&a.name)?),
        "recents_clear" => val(e.clear_recents()?),
        "prefs_get" => val(e.prefs()?),
        "migration_report" => val(e.take_migration()),
        "pref_set" => val(e.set_pref(&a.key, a.value.as_deref())?),
        "save_snippet" => val(e.save_snippet(a.snippet.ok_or("snippet ausente")?)?),
        "delete_snippet" => val(e.delete_snippet(&a.name)?),
        "ssh_write" => val(e.write(a.id, &a.data).await?),
        "ssh_resize" => val(e.resize(a.id, a.cols, a.rows).await?),
        "ssh_close" => {
            e.close(a.id).await;
            Ok(Value::Null)
        }
        "sftp_list" => val(e.sftp_list(a.id, a.path.as_deref()).await?),
        "sftp_read_text" => val(e.sftp_read_text(a.id, &a.path.ok_or("path ausente")?).await?),
        "sftp_write_text" => val(
            e.sftp_write_text(a.id, &a.path.ok_or("path ausente")?, &a.content, a.expected_modified)
                .await?,
        ),
        "sftp_mkdir" => val(e.sftp_mkdir(a.id, &a.dir, &a.name).await?),
        "sftp_remove" => val(e.sftp_remove(a.id, &a.path.ok_or("path ausente")?, a.is_dir).await?),
        "sftp_rename" => val(e.sftp_rename(a.id, &a.dir, &a.from, &a.to).await?),
        "sftp_chmod" => val(e.sftp_chmod(a.id, a.path.as_deref().ok_or("caminho ausente")?, a.mode).await?),
        "download_ticket" => {
            let ticket = uuid::Uuid::new_v4().simple().to_string();
            let mut t = app.tickets.lock().unwrap();
            t.retain(|_, v| v.3.elapsed() < Duration::from_secs(60));
            t.insert(ticket.clone(), (key.to_string(), a.id, a.remote, Instant::now()));
            val(ticket)
        }
        _ => Err(format!("comando desconhecido: {cmd}")),
    }
}

async fn ws_route(ws: WebSocketUpgrade, State(app): State<Arc<App>>) -> Response {
    ws.on_upgrade(move |sock| ws_session(sock, app))
}

/// Tenta autenticar uma mensagem de login. Ok((chave do contexto, token de sessao)).
fn try_login(app: &App, msg: &Value) -> Result<(String, String), &'static str> {
    // Erro ao ler as contas: recusa (nunca cai para o modo de token).
    let users = load_users(&app.data).map_err(|e| {
        eprintln!("AceSSH: contas: {e}");
        "erro ao ler as contas do servidor"
    })?;
    if let Some(tok) = msg.get("session").and_then(|v| v.as_str()) {
        let key = app.session_key(tok).ok_or("sessão expirada")?;
        return Ok((key, tok.to_string()));
    }
    if users.is_empty() {
        // Modo token unico.
        let tok = msg.get("auth").and_then(|v| v.as_str()).ok_or("informe o token")?;
        if app.locked("token") {
            return Err("muitas tentativas; aguarde alguns minutos");
        }
        if !ct_eq(tok, &app.token) {
            app.register_fail("token");
            return Err("token inválido");
        }
        return Ok(("default".into(), app.new_session("default")));
    }
    // Modo contas.
    let (Some(user), Some(pw)) = (
        msg.get("user").and_then(|v| v.as_str()),
        msg.get("password").and_then(|v| v.as_str()),
    ) else {
        return Err("informe usuário e senha");
    };
    let who = user.to_lowercase();
    if app.locked(&who) {
        return Err("muitas tentativas; aguarde alguns minutos");
    }
    let rec = users.iter().find(|u| u.user.eq_ignore_ascii_case(user));
    // Verifica sempre (mesmo sem usuario) para nao revelar quais contas existem pelo tempo.
    let ok = match rec {
        Some(r) => verify_password(pw, &r.hash),
        None => {
            let _ = verify_password(pw, "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
            false
        }
    };
    match (ok, rec) {
        (true, Some(r)) => Ok((r.user.clone(), app.new_session(&r.user))),
        _ => {
            app.register_fail(&who);
            Err("usuário ou senha inválidos")
        }
    }
}

async fn ws_session(socket: WebSocket, app: Arc<App>) {
    let (mut tx, mut rx) = socket.split();

    // Login: o cliente pergunta o modo ("hello") e envia as credenciais na primeira
    // mensagem util (nunca na URL, que costuma ir para logs).
    let mut attempts = 0;
    let (key, session) = loop {
        let msg = match tokio::time::timeout(Duration::from_secs(120), rx.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<Value>(&t).unwrap_or(Value::Null),
            _ => return,
        };
        if msg.get("hello").is_some() {
            let needs_user = load_users(&app.data).map(|u| !u.is_empty()).unwrap_or(true);
            let _ = tx
                .send(Message::Text(json!({ "authRequired": true, "needsUser": needs_user }).to_string().into()))
                .await;
            continue;
        }
        match try_login(&app, &msg) {
            Ok(r) => break r,
            Err(why) => {
                attempts += 1;
                tokio::time::sleep(Duration::from_secs(1)).await; // freia tentativas em massa
                let _ = tx
                    .send(Message::Text(json!({ "authError": true, "reason": why }).to_string().into()))
                    .await;
                if attempts >= MAX_FAILS {
                    return;
                }
            }
        }
    };
    let ctx = match app.ctx(&key) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("AceSSH: dados de '{key}': {e}");
            let _ = tx
                .send(Message::Text(json!({ "authError": true, "reason": "erro ao abrir os dados da conta" }).to_string().into()))
                .await;
            return;
        }
    };
    let _ = tx
        .send(Message::Text(json!({ "authOk": true, "token": session, "user": key }).to_string().into()))
        .await;

    let mut events = ctx.events.subscribe();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(s) = out_rx.recv() => {
                    if tx.send(Message::Text(s.into())).await.is_err() { break; }
                }
                ev = events.recv() => match ev {
                    Ok(s) => { if tx.send(Message::Text(s.into())).await.is_err() { break; } }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                },
                else => break,
            }
        }
    });

    while let Some(Ok(m)) = rx.next().await {
        let Message::Text(t) = m else { continue };
        let Ok(req) = serde_json::from_str::<Value>(&t) else { continue };
        let rid = req.get("rid").cloned().unwrap_or(Value::Null);
        let cmd = req.get("cmd").and_then(|c| c.as_str()).unwrap_or("").to_string();
        let args = req.get("args").cloned().unwrap_or_else(|| json!({}));
        let (app2, ctx2, key2, out) = (app.clone(), ctx.clone(), key.clone(), out_tx.clone());
        let ordered = matches!(cmd.as_str(), "ssh_write" | "ssh_resize");
        let run = async move {
            let resp = match dispatch(&app2, &key2, &ctx2, &cmd, args).await {
                Ok(v) => json!({ "rid": rid, "ok": v }),
                Err(e) => json!({ "rid": rid, "err": e }),
            };
            let _ = out.send(resp.to_string());
        };
        // Teclas e redimensionamento em ordem; o resto roda em paralelo.
        if ordered {
            run.await;
        } else {
            tokio::spawn(run);
        }
    }
    writer.abort();
}

/// Nome de arquivo seguro para o cabecalho Content-Disposition.
fn safe_filename(n: &str) -> String {
    n.chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' })
        .collect()
}

async fn download(
    State(app): State<Arc<App>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let entry = q.get("ticket").and_then(|t| app.tickets.lock().unwrap().remove(t));
    let Some((key, id, remote, created)) = entry else {
        return (StatusCode::FORBIDDEN, "bilhete invalido ou expirado").into_response();
    };
    if created.elapsed() > Duration::from_secs(60) {
        return (StatusCode::FORBIDDEN, "bilhete expirado").into_response();
    }
    let name = safe_filename(remote.rsplit('/').next().unwrap_or("arquivo"));
    let (mut w, r) = tokio::io::duplex(64 * 1024);
    let eng = match app.ctx(&key) {
        Ok(c) => c.engine.clone(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    };
    tokio::spawn(async move {
        let _ = eng.sftp_download_to(id, &remote, &mut w).await;
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))
        .body(Body::from_stream(ReaderStream::new(r)))
        .unwrap()
}

async fn upload(
    State(app): State<Arc<App>>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("");
    let Some(key) = app.session_key(bearer) else {
        return (StatusCode::UNAUTHORIZED, "sessão inválida").into_response();
    };
    let name = q.get("name").map(String::as_str).unwrap_or("");
    if name.is_empty() || name.contains('/') || name == ".." || name == "." {
        return (StatusCode::BAD_REQUEST, "nome de arquivo invalido").into_response();
    }
    let (Some(id), Some(dir)) = (q.get("id").and_then(|v| v.parse::<u32>().ok()), q.get("dir"))
    else {
        return (StatusCode::BAD_REQUEST, "parametros ausentes").into_response();
    };
    let total = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<u64>().ok())
        .unwrap_or(0);
    let stream = body.into_data_stream().map_err(std::io::Error::other);
    let mut reader = StreamReader::new(stream);
    let engine = match app.ctx(&key) {
        Ok(c) => c.engine.clone(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    };
    match engine.sftp_upload_from(id, name, &mut reader, total, dir).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
    }
}

/// Comandos de administracao: `adduser`, `deluser`, `users`.
fn admin(cmd: &str, args: &[String], data: &std::path::Path) -> Result<(), String> {
    let users = load_users(data)?;
    match (cmd, args.first()) {
        ("users", _) => {
            if users.is_empty() {
                println!("Nenhuma conta: o servidor usa o modo de token único.");
            }
            for u in &users {
                println!("{}", u.user);
            }
            Ok(())
        }
        ("adduser", Some(name)) => {
            if !valid_username(name) {
                return Err("nome inválido (use letras, números, ponto, hífen ou sublinhado; até 32)".into());
            }
            let p1 = rpassword::prompt_password("Senha: ").map_err(|e| e.to_string())?;
            let p2 = rpassword::prompt_password("Repita a senha: ").map_err(|e| e.to_string())?;
            if p1 != p2 {
                return Err("as senhas não conferem".into());
            }
            if p1.len() < 10 {
                return Err("use uma senha com pelo menos 10 caracteres".into());
            }
            let hash = hash_password(&p1)?;
            put_user(data, &UserRec { user: name.clone(), hash })?;
            println!("Conta '{name}' salva. Com contas criadas, o login por token deixa de valer.");
            Ok(())
        }
        ("deluser", Some(name)) => {
            if !delete_user(data, name)? {
                return Err(format!("conta '{name}' não existe"));
            }
            println!("Conta '{name}' removida (os dados dela em data/users/{name} não foram apagados).");
            Ok(())
        }
        _ => Err("uso: acessh-server [adduser <nome> | deluser <nome> | users]".into()),
    }
}

#[tokio::main]
async fn main() {
    let data: PathBuf = std::env::var("ACESSH_DATA").unwrap_or_else(|_| "data".into()).into();
    std::fs::create_dir_all(&data).expect("nao consegui criar a pasta de dados");

    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = argv.first() {
        match admin(cmd, &argv[1..], &data) {
            Ok(()) => return,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }

    // Abre o banco de contas ja na partida (importa o users.json antigo e falha cedo se houver erro).
    let users = load_users(&data).unwrap_or_else(|e| {
        eprintln!("Contas: {e}");
        std::process::exit(1);
    });

    let bind: SocketAddr = std::env::var("ACESSH_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()
        .expect("ACESSH_BIND invalido (use ip:porta)");
    let tls = match (std::env::var("ACESSH_TLS_CERT"), std::env::var("ACESSH_TLS_KEY")) {
        (Ok(c), Ok(k)) => Some((c, k)),
        _ => None,
    };
    if tls.is_none() && !bind.ip().is_loopback() && std::env::var("ACESSH_ALLOW_INSECURE_BIND").is_err() {
        eprintln!(
            "Recusado: {bind} expoe o AceSSH sem HTTPS. Defina ACESSH_TLS_CERT e ACESSH_TLS_KEY, use \
             127.0.0.1 atras de um proxy HTTPS, ou ACESSH_ALLOW_INSECURE_BIND=1 se aceitar o risco."
        );
        std::process::exit(2);
    }
    let token = std::env::var("ACESSH_TOKEN")
        .unwrap_or_else(|_| uuid::Uuid::new_v4().simple().to_string());
    let ui: PathBuf = std::env::var("ACESSH_UI_DIR").unwrap_or_else(|_| "ui/dist".into()).into();

    let app = Arc::new(App {
        data: data.clone(),
        token: token.clone(),
        ctxs: Mutex::new(HashMap::new()),
        sessions: Mutex::new(HashMap::new()),
        fails: Mutex::new(HashMap::new()),
        tickets: Mutex::new(HashMap::new()),
    });

    let router = Router::new()
        .route("/ws", get(ws_route))
        .route("/api/download", get(download))
        .route("/api/upload", post(upload))
        .layer(DefaultBodyLimit::disable())
        .fallback_service(ServeDir::new(ui))
        .with_state(app);

    let scheme = if tls.is_some() { "https" } else { "http" };
    println!("AceSSH web em {scheme}://{bind}");
    if users.is_empty() {
        println!("Modo token único. Token de acesso: {token}");
        println!("(Para usar contas: acessh-server adduser <nome>)");
    } else {
        println!("Modo contas: entre com usuário e senha.");
    }

    match tls {
        Some((cert, key)) => {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let cfg = axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert, &key)
                .await
                .expect("certificado/chave TLS invalidos");
            axum_server::bind_rustls(bind, cfg)
                .serve(router.into_make_service())
                .await
                .expect("falha no servidor");
        }
        None => {
            let listener = tokio::net::TcpListener::bind(bind).await.expect("porta ocupada?");
            axum::serve(listener, router).await.expect("falha no servidor");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn senha_confere_so_com_a_senha_certa() {
        let h = hash_password("uma-senha-bem-longa").unwrap();
        assert!(verify_password("uma-senha-bem-longa", &h));
        assert!(!verify_password("outra-senha", &h));
        assert!(!verify_password("x", "lixo"));
    }

    #[test]
    fn nomes_de_usuario_validos() {
        assert!(valid_username("ana.silva"));
        assert!(!valid_username("../x"));
        assert!(!valid_username("default"));
        assert!(!valid_username(""));
    }
}
