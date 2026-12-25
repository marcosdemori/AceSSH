// Evita abrir console extra no Windows em release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::Path;
use std::sync::Arc;

use acessh_core::forward::ForwardKind;
use acessh_core::local::LocalListing;
use acessh_core::store::VaultStatus;
use tauri_plugin_updater::UpdaterExt;
use acessh_core::engine::{ConnectArgs, Emit, Engine, ImportSummary, Listing, PingResult, PingTarget, ServerMetrics, TunnelInfo};
use acessh_core::snippets::Snippet;
use acessh_core::hosts::SavedHost;
use acessh_core::store::{KnownHost, Migration, Recent};
use acessh_core::sftp::TextFile;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use acessh_core::logsink::LogSink;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

type Eng<'a> = State<'a, Arc<Engine>>;

#[tauri::command]
fn app_info() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

// Atualizacao: o plugin so instala arquivos com assinatura que confere com a
// chave publica de tauri.conf.json (ver RELEASE.md).
#[derive(serde::Serialize)]
struct UpdateInfo {
    version: String,
    notes: String,
}

fn updater_configured(app: &tauri::AppHandle) -> bool {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|c| c.get("pubkey"))
        .and_then(|k| k.as_str())
        .is_some_and(|k| !k.trim().is_empty())
}

async fn find_update(app: &tauri::AppHandle) -> Result<Option<tauri_plugin_updater::Update>, String> {
    if !updater_configured(app) {
        return Err("a atualização automática não está configurada nesta versão".into());
    }
    let updater = app.updater().map_err(|e| e.to_string())?;
    updater.check().await.map_err(|e| format!("não foi possível verificar: {e}"))
}

#[tauri::command]
async fn update_check(app: tauri::AppHandle) -> Result<Option<UpdateInfo>, String> {
    Ok(find_update(&app).await?.map(|u| UpdateInfo { version: u.version.clone(), notes: u.body.clone().unwrap_or_default() }))
}

/// Baixa, confere a assinatura e roda o instalador (no Windows o app fecha).
#[tauri::command]
async fn update_install(app: tauri::AppHandle) -> Result<(), String> {
    let update = find_update(&app).await?.ok_or("não há versão nova")?;
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|e| format!("a atualização falhou: {e}"))?;
    app.restart()
}

#[tauri::command]
async fn ssh_connect(engine: Eng<'_>, args: ConnectArgs) -> Result<u32, String> {
    engine.connect(args).await
}

#[tauri::command]
async fn host_ping(engine: Eng<'_>, targets: Vec<PingTarget>) -> Result<Vec<PingResult>, String> {
    Ok(engine.host_ping(targets).await)
}

#[tauri::command]
async fn ssh_metrics(engine: Eng<'_>, id: u32) -> Result<ServerMetrics, String> {
    engine.ssh_metrics(id).await
}

#[tauri::command]
fn host_key_answer(engine: Eng<'_>, prompt_id: u32, accept: bool) {
    engine.answer_host_key(prompt_id, accept);
}

#[tauri::command]
fn passphrase_answer(engine: Eng<'_>, prompt_id: u32, pass: Option<String>) {
    engine.answer_passphrase(prompt_id, pass);
}

#[tauri::command]
fn kbd_answer(engine: Eng<'_>, prompt_id: u32, answers: Option<Vec<String>>) {
    engine.answer_kbd(prompt_id, answers);
}

#[tauri::command]
async fn tunnel_start(
    engine: Eng<'_>,
    id: u32,
    kind: ForwardKind,
    bind_port: u16,
    target_host: String,
    target_port: u16,
) -> Result<TunnelInfo, String> {
    engine.tunnel_start(id, kind, bind_port, target_host, target_port).await
}

#[tauri::command]
fn tunnel_list(engine: Eng<'_>, id: u32) -> Vec<TunnelInfo> {
    engine.tunnel_list(id)
}

#[tauri::command]
async fn tunnel_stop(engine: Eng<'_>, id: u32, tunnel_id: u32) -> Result<(), String> {
    engine.tunnel_stop(id, tunnel_id).await;
    Ok(())
}

#[tauri::command]
fn list_snippets(engine: Eng<'_>) -> Result<Vec<Snippet>, String> {
    engine.list_snippets()
}

#[tauri::command]
fn save_snippet(engine: Eng<'_>, snippet: Snippet) -> Result<Vec<Snippet>, String> {
    engine.save_snippet(snippet)
}

#[tauri::command]
fn delete_snippet(engine: Eng<'_>, name: String) -> Result<Vec<Snippet>, String> {
    engine.delete_snippet(&name)
}

#[tauri::command]
async fn sftp_upload_dir(
    engine: Eng<'_>,
    id: u32,
    local: String,
    remote_dir: String,
) -> Result<u64, String> {
    engine.sftp_upload_dir(id, Path::new(&local), &remote_dir, None).await
}

#[tauri::command]
async fn sftp_download_dir(
    engine: Eng<'_>,
    id: u32,
    remote: String,
    local_parent: String,
    transfer_id: Option<u32>,
) -> Result<u64, String> {
    engine.sftp_download_dir(id, &remote, Path::new(&local_parent), transfer_id).await
}

// ---------- cofre de senhas (Credential Manager do Windows) ----------
// A chave identifica o servidor; a senha nunca passa por arquivos do app.
#[cfg(windows)]
fn vault_entry(key: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("acessh", key).map_err(|e| e.to_string())
}

#[cfg(windows)]
#[tauri::command]
fn vault_save(key: String, password: String) -> Result<(), String> {
    vault_entry(&key)?.set_password(&password).map_err(|e| e.to_string())
}

#[cfg(windows)]
#[tauri::command]
fn vault_get(key: String) -> Result<Option<String>, String> {
    match vault_entry(&key)?.get_password() {
        Ok(p) => Ok(Some(p)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(windows)]
#[tauri::command]
fn vault_delete(key: String) -> Result<(), String> {
    match vault_entry(&key)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(not(windows))]
#[tauri::command]
fn vault_save(_key: String, _password: String) -> Result<(), String> {
    Err("o cofre de senhas só está disponível no Windows nesta versão".into())
}

#[cfg(not(windows))]
#[tauri::command]
fn vault_get(_key: String) -> Result<Option<String>, String> {
    Ok(None)
}

#[cfg(not(windows))]
#[tauri::command]
fn vault_delete(_key: String) -> Result<(), String> {
    Ok(())
}

#[tauri::command]
async fn ssh_write(engine: Eng<'_>, id: u32, data: Vec<u8>) -> Result<(), String> {
    engine.write(id, &data).await
}

#[tauri::command]
async fn ssh_resize(engine: Eng<'_>, id: u32, cols: u32, rows: u32) -> Result<(), String> {
    engine.resize(id, cols, rows).await
}

#[tauri::command]
async fn ssh_close(engine: Eng<'_>, id: u32) -> Result<(), String> {
    engine.close(id).await;
    Ok(())
}

#[tauri::command]
async fn sftp_list(engine: Eng<'_>, id: u32, path: Option<String>) -> Result<Listing, String> {
    engine.sftp_list(id, path.as_deref()).await
}

#[tauri::command]
async fn sftp_download(
    engine: Eng<'_>,
    id: u32,
    remote: String,
    local: String,
    transfer_id: Option<u32>,
) -> Result<u64, String> {
    engine.sftp_download(id, &remote, Path::new(&local), transfer_id).await
}

#[tauri::command]
async fn sftp_upload(
    engine: Eng<'_>,
    id: u32,
    local: String,
    remote_dir: String,
    transfer_id: Option<u32>,
) -> Result<u64, String> {
    let p = Path::new(&local);
    if p.is_dir() {
        engine.sftp_upload_dir(id, p, &remote_dir, transfer_id).await
    } else {
        engine.sftp_upload(id, p, &remote_dir, transfer_id).await
    }
}

#[tauri::command]
fn transfer_cancel(engine: Eng<'_>, transfer_id: u32) {
    engine.transfer_cancel(transfer_id);
}

/// Grava um arquivo de texto escolhido pelo usuario no dialogo "Salvar" (exportacao).
#[tauri::command]
fn save_text_file(path: String, content: String) -> Result<(), String> {
    std::fs::write(path, content).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct LocalFileEntry {
    name: String,
    is_dir: bool,
    size: u64,
    modified: Option<u64>,
}

#[tauri::command]
fn local_list_dir(path: String) -> Result<Vec<LocalFileEntry>, String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let meta = entry.metadata().map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        out.push(LocalFileEntry {
            name,
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified,
        });
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

#[tauri::command]
fn local_read_text(path: String) -> Result<String, String> {
    let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    if meta.len() > 2 * 1024 * 1024 {
        return Err("arquivo local maior que 2 MB para comparação de texto".into());
    }
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|_| "arquivo local não é texto UTF-8".into())
}

#[tauri::command]
async fn sftp_read_text(engine: Eng<'_>, id: u32, path: String) -> Result<TextFile, String> {
    engine.sftp_read_text(id, &path).await
}

#[tauri::command]
async fn sftp_write_text(
    engine: Eng<'_>,
    id: u32,
    path: String,
    content: String,
    expected_modified: Option<u64>,
) -> Result<Option<u64>, String> {
    engine.sftp_write_text(id, &path, &content, expected_modified).await
}

#[tauri::command]
async fn sftp_mkdir(engine: Eng<'_>, id: u32, dir: String, name: String) -> Result<(), String> {
    engine.sftp_mkdir(id, &dir, &name).await
}

#[tauri::command]
async fn sftp_remove(engine: Eng<'_>, id: u32, path: String, is_dir: bool) -> Result<(), String> {
    engine.sftp_remove(id, &path, is_dir).await
}

#[tauri::command]
async fn sftp_rename(
    engine: Eng<'_>,
    id: u32,
    dir: String,
    from: String,
    to: String,
) -> Result<(), String> {
    engine.sftp_rename(id, &dir, &from, &to).await
}

#[tauri::command]
async fn sftp_chmod(engine: Eng<'_>, id: u32, path: String, mode: u32) -> Result<(), String> {
    engine.sftp_chmod(id, &path, mode).await
}

/// Lado local do painel duplo. `async` para nao travar a janela em pastas grandes.
#[tauri::command]
async fn local_list(path: Option<String>) -> Result<LocalListing, String> {
    acessh_core::local::list(path.as_deref())
}

// Senha mestra. `async` porque derivar a chave leva um instante.
#[tauri::command]
fn master_status(engine: Eng<'_>) -> VaultStatus {
    engine.vault_status()
}

#[tauri::command]
async fn master_unlock(engine: Eng<'_>, password: String) -> Result<(), String> {
    engine.vault_unlock(&password)
}

#[tauri::command]
async fn master_enable(engine: Eng<'_>, password: String) -> Result<(), String> {
    engine.vault_enable(&password)
}

#[tauri::command]
async fn master_disable(engine: Eng<'_>, password: String) -> Result<(), String> {
    engine.vault_disable(&password)
}

#[tauri::command]
async fn master_change(engine: Eng<'_>, old: String, password: String) -> Result<(), String> {
    engine.vault_change(&old, &password)
}

#[tauri::command]
fn list_hosts(engine: Eng<'_>) -> Result<Vec<SavedHost>, String> {
    engine.list_hosts()
}

// ---------- impressoes digitais, favoritos, recentes e preferencias (banco SQLite) ----------
#[tauri::command]
fn known_hosts_list(engine: Eng<'_>) -> Result<Vec<KnownHost>, String> {
    engine.known_hosts()
}

#[tauri::command]
fn known_host_forget(engine: Eng<'_>, host_id: String) -> Result<Vec<KnownHost>, String> {
    engine.forget_known_host(&host_id)
}

#[tauri::command]
fn favorites_list(engine: Eng<'_>) -> Result<Vec<String>, String> {
    engine.favorites()
}

#[tauri::command]
fn favorite_set(engine: Eng<'_>, name: String, on: bool) -> Result<Vec<String>, String> {
    engine.set_favorite(&name, on)
}

#[tauri::command]
fn recents_list(engine: Eng<'_>) -> Result<Vec<Recent>, String> {
    engine.recents()
}

#[tauri::command]
fn recent_add(engine: Eng<'_>, host: SavedHost, ts: Option<i64>) -> Result<Vec<Recent>, String> {
    engine.add_recent(&host, ts)
}

#[tauri::command]
fn recent_remove(engine: Eng<'_>, name: String) -> Result<Vec<Recent>, String> {
    engine.remove_recent(&name)
}

#[tauri::command]
fn recents_clear(engine: Eng<'_>) -> Result<(), String> {
    engine.clear_recents()
}

#[tauri::command]
fn migration_report(engine: Eng<'_>) -> Option<Migration> {
    engine.take_migration()
}

#[tauri::command]
fn prefs_get(engine: Eng<'_>) -> Result<std::collections::BTreeMap<String, String>, String> {
    engine.prefs()
}

#[tauri::command]
fn pref_set(engine: Eng<'_>, key: String, value: Option<String>) -> Result<(), String> {
    engine.set_pref(&key, value.as_deref())
}

#[tauri::command]
fn save_host(engine: Eng<'_>, host: SavedHost) -> Result<Vec<SavedHost>, String> {
    engine.save_host(host)
}

#[tauri::command]
fn delete_host(engine: Eng<'_>, name: String) -> Result<Vec<SavedHost>, String> {
    engine.delete_host(&name)
}

#[tauri::command]
fn import_file(engine: Eng<'_>, text: String) -> Result<ImportSummary, String> {
    engine.import_file(&text)
}

// ---------- terminal local (PowerShell, CMD, WSL...) ----------
// Ids locais comecam em 1.000.000 para nao colidir com os das sessoes SSH.
const LOCAL_BASE: u32 = 1_000_000;

struct LocalTerm {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    log: std::sync::Arc<Mutex<Option<LogSink>>>,
}

#[derive(Default)]
struct Locals {
    next: AtomicU32,
    map: Mutex<HashMap<u32, LocalTerm>>,
}

#[derive(Clone, Serialize)]
struct LocalOut {
    id: u32,
    data: String, // base64, como nas sessoes SSH
}

#[derive(Clone, Serialize)]
struct LocalClosed {
    id: u32,
    lost: bool,
}

/// So shells conhecidos: a interface nunca escolhe um programa arbitrario.
fn shell_command(kind: &str) -> Result<CommandBuilder, String> {
    #[cfg(windows)]
    {
        let exe = match kind {
            "powershell" => "powershell.exe",
            "pwsh" => "pwsh.exe",
            "cmd" => "cmd.exe",
            "wsl" => "wsl.exe",
            _ => return Err(format!("shell desconhecido: {kind}")),
        };
        Ok(CommandBuilder::new(exe))
    }
    #[cfg(not(windows))]
    {
        let _ = kind;
        let sh = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        Ok(CommandBuilder::new(sh))
    }
}

#[tauri::command]
fn local_open(
    app: AppHandle,
    locals: State<'_, Locals>,
    shell: String,
    cols: u16,
    rows: u16,
) -> Result<u32, String> {
    let mut cmd = shell_command(&shell)?;
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        cmd.cwd(home);
    }
    let pair = native_pty_system()
        .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
        .map_err(|e| e.to_string())?;
    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let id = LOCAL_BASE + locals.next.fetch_add(1, Ordering::Relaxed) + 1;
    let log: std::sync::Arc<Mutex<Option<LogSink>>> = Default::default();
    locals.map.lock().unwrap().insert(id, LocalTerm { master: pair.master, writer, child, log: log.clone() });

    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Some(l) = log.lock().unwrap().as_mut() {
                        l.feed(&buf[..n]);
                    }
                    let _ = app.emit("ssh-output", LocalOut { id, data: acessh_core::engine::b64(&buf[..n]) });
                }
            }
        }
        let _ = app.emit("ssh-closed", LocalClosed { id, lost: false });
    });
    Ok(id)
}

#[tauri::command]
fn local_write(locals: State<'_, Locals>, id: u32, data: Vec<u8>) -> Result<(), String> {
    let mut map = locals.map.lock().unwrap();
    let t = map.get_mut(&id).ok_or("terminal inexistente")?;
    t.writer.write_all(&data).and_then(|_| t.writer.flush()).map_err(|e| e.to_string())
}

#[tauri::command]
fn local_resize(locals: State<'_, Locals>, id: u32, cols: u16, rows: u16) -> Result<(), String> {
    let map = locals.map.lock().unwrap();
    let t = map.get(&id).ok_or("terminal inexistente")?;
    t.master
        .resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn local_close(locals: State<'_, Locals>, id: u32) {
    if let Some(mut t) = locals.map.lock().unwrap().remove(&id) {
        let _ = t.child.kill();
    }
}

/// Registro de sessao em arquivo (SSH ou local).
#[tauri::command]
fn log_start(
    engine: Eng<'_>,
    locals: State<'_, Locals>,
    id: u32,
    path: String,
    title: String,
) -> Result<(), String> {
    if id >= LOCAL_BASE {
        let map = locals.map.lock().unwrap();
        let t = map.get(&id).ok_or("terminal inexistente")?;
        let sink = LogSink::open(std::path::Path::new(&path), &format!("sessão {title}"))
            .map_err(|e| e.to_string())?;
        *t.log.lock().unwrap() = Some(sink);
        Ok(())
    } else {
        engine.log_start(id, std::path::Path::new(&path), &title)
    }
}

#[tauri::command]
fn log_stop(engine: Eng<'_>, locals: State<'_, Locals>, id: u32) {
    if id >= LOCAL_BASE {
        if let Some(t) = locals.map.lock().unwrap().get(&id) {
            *t.log.lock().unwrap() = None;
        }
    } else {
        engine.log_stop(id);
    }
}

#[cfg(windows)]
fn install_webview_recovery(app: &tauri::AppHandle) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND,
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    };
    use webview2_com::ProcessFailedEventHandler;
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONERROR, MB_SETFOREGROUND, MB_SYSTEMMODAL, MB_YESNO,
    };

    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let app_handle = app.clone();
    let prompting = Arc::new(AtomicBool::new(false));
    let render_crashes: Arc<Mutex<Vec<Instant>>> = Default::default();

    let _ = win.with_webview(move |platform| unsafe {
        let Ok(core) = platform.controller().CoreWebView2() else {
            return;
        };
        let prompt_restart = move |handle: tauri::AppHandle, prompting: Arc<AtomicBool>, msg: &'static str| {
            if prompting.swap(true, Ordering::SeqCst) {
                return;
            }
            std::thread::spawn(move || {
                let text: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
                let res = MessageBoxW(
                    None,
                    PCWSTR(text.as_ptr()),
                    w!("AceSSH"),
                    MB_YESNO | MB_ICONERROR | MB_SETFOREGROUND | MB_SYSTEMMODAL,
                );
                if res == IDYES {
                    handle.restart();
                } else {
                    handle.exit(1);
                }
            });
        };
        let handler = ProcessFailedEventHandler::create(Box::new(move |webview, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            if args.ProcessFailedKind(&mut kind).is_err() {
                return Ok(());
            }
            match kind {
                COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => {
                    prompt_restart(
                        app_handle.clone(),
                        prompting.clone(),
                        "O processo da interface (WebView2) falhou inesperadamente.\n\nDeseja reiniciar o AceSSH agora?\n(Escolher \"Não\" fecha o aplicativo.)",
                    );
                }
                COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                | COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED => {
                    let too_many = {
                        let mut hist = render_crashes.lock().unwrap();
                        let now = Instant::now();
                        hist.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
                        hist.push(now);
                        hist.len() > 3
                    };
                    if too_many {
                        prompt_restart(
                            app_handle.clone(),
                            prompting.clone(),
                            "O processo de renderização (WebView2) falhou várias vezes seguidas.\n\nDeseja reiniciar o AceSSH agora?\n(Escolher \"Não\" fecha o aplicativo.)",
                        );
                    } else if let Some(wv) = webview {
                        let _ = wv.Reload();
                    }
                }
                _ => {}
            }
            Ok(())
        }));
        let mut token: i64 = 0;
        let _ = core.add_ProcessFailed(&handler, &mut token);
    });
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(Locals::default())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            let handle = app.handle().clone();
            // O motor emite `{event, payload}`; repassamos como evento do Tauri.
            let emit: Emit = Arc::new(move |ev| {
                if let Ok(v) = serde_json::to_value(&ev) {
                    if let (Some(name), Some(payload)) =
                        (v.get("event").and_then(|x| x.as_str()), v.get("payload"))
                    {
                        let _ = handle.emit(name, payload.clone());
                    }
                }
            });
            app.manage(Engine::new(dir, emit)?);
            #[cfg(windows)]
            install_webview_recovery(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            list_hosts,
            save_host,
            delete_host,
            import_file,
            sftp_chmod,
            local_list,
            master_status,
            master_unlock,
            master_enable,
            master_disable,
            master_change,
            update_check,
            update_install,
            known_hosts_list,
            known_host_forget,
            favorites_list,
            favorite_set,
            recents_list,
            recent_add,
            recent_remove,
            recents_clear,
            prefs_get,
            pref_set,
            migration_report,
            ssh_connect,
            host_ping,
            ssh_metrics,
            host_key_answer,
            passphrase_answer,
            kbd_answer,
            tunnel_start,
            tunnel_list,
            tunnel_stop,
            list_snippets,
            save_snippet,
            delete_snippet,
            transfer_cancel,
            sftp_upload_dir,
            sftp_download_dir,
            save_text_file,
            local_list_dir,
            local_read_text,
            local_open,
            local_write,
            local_resize,
            local_close,
            log_start,
            log_stop,
            vault_save,
            vault_get,
            vault_delete,
            ssh_write,
            ssh_resize,
            ssh_close,
            sftp_list,
            sftp_download,
            sftp_upload,
            sftp_read_text,
            sftp_write_text,
            sftp_mkdir,
            sftp_remove,
            sftp_rename
        ])
        .run(tauri::generate_context!())
        .expect("erro ao iniciar o AceSSH");
}
