//! SFTP sobre um canal da mesma conexao SSH (russh-sftp).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::UNIX_EPOCH;

use russh_sftp::client::SftpSession;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::ssh::{Error, Result};

#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    /// Segundos desde 1970 (UTC), se o servidor informou.
    pub modified: Option<u64>,
    /// Permissoes Unix (`0o7777`), se o servidor informou.
    pub mode: Option<u32>,
}

/// Conteudo de um arquivo de texto aberto para edicao.
#[derive(Debug, Clone, Serialize)]
pub struct TextFile {
    pub content: String,
    pub size: u64,
    /// mtime (segundos) no momento da leitura; usado para detectar mudanca externa.
    pub modified: Option<u64>,
}

pub struct Sftp {
    inner: SftpSession,
}

/// Erro de copia: `Interrupted` e o cancelamento pedido pelo usuario.
fn copy_err(e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::Interrupted {
        Error::Msg("transferência cancelada".into())
    } else {
        Error::Sftp(e.to_string())
    }
}

fn local_err(e: impl std::fmt::Display) -> Error {
    Error::Sftp(e.to_string())
}

/// Erro com contexto: o servidor costuma responder so "Failure".
fn friendly(op: &str, path: &str, e: impl std::fmt::Display) -> Error {
    let raw = e.to_string();
    let low = raw.to_lowercase();
    let why = if low.contains("permission") {
        "permissão negada".to_string()
    } else if low.contains("no such") {
        "não encontrado".to_string()
    } else if low.contains("failure") {
        "o servidor recusou sem detalhar (permissão, item em uso ou pasta não vazia)".to_string()
    } else {
        raw
    };
    Error::Sftp(format!("não foi possível {op} '{path}': {why}"))
}

pub(crate) async fn copy_progress<R, W>(
    r: &mut R,
    w: &mut W,
    total: u64,
    on: &mut impl FnMut(u64, u64) -> bool,
) -> std::io::Result<u64>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n]).await?;
        done += n as u64;
        if !on(done, total) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelado"));
        }
    }
    Ok(done)
}

impl Sftp {
    pub(crate) fn new(inner: SftpSession) -> Self {
        Self { inner }
    }

    /// Caminho absoluto de `path` ("." = pasta inicial do usuario).
    pub async fn canonical(&self, path: &str) -> Result<String> {
        // Sem a feature `raw-string`, SftpString e um String comum.
        self.inner
            .canonicalize(path)
            .await
            .map_err(|e| friendly("resolver", path, e))
    }

    /// Lista uma pasta: pastas primeiro, depois por nome.
    pub async fn list(&self, path: &str) -> Result<Vec<FileEntry>> {
        let mut out = Vec::new();
        for e in self
            .inner
            .read_dir(path)
            .await
            .map_err(|e| friendly("listar", path, e))?
        {
            let md = e.metadata();
            let ft = e.file_type();
            let name = e.file_name();
            let mut is_dir = ft.is_dir();
            if ft.is_symlink() {
                // Segue o link para saber se aponta para uma pasta.
                if let Ok(target) = self.inner.metadata(e.path()).await {
                    is_dir = target.file_type().is_dir();
                }
            }
            out.push(FileEntry {
                name,
                is_dir,
                is_symlink: ft.is_symlink(),
                size: md.len(),
                modified: md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs()),
                mode: md.permissions.map(|p| p & 0o7777),
            });
        }
        out.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(out)
    }

    /// Troca as permissoes Unix de `path` (sem descer em pastas).
    pub async fn chmod(&self, path: &str, mode: u32) -> Result<()> {
        if mode > 0o7777 {
            return Err(Error::Sftp("permissões inválidas".into()));
        }
        // So `permissions` preenchido: os demais atributos ficam como estao.
        let attrs = russh_sftp::protocol::FileAttributes { permissions: Some(mode), ..Default::default() };
        self.inner
            .set_metadata(path, attrs)
            .await
            .map_err(|e| friendly("mudar as permissões de", path, e))
    }

    /// Tamanho e data de modificacao (segundos) de `path`.
    pub async fn stat(&self, path: &str) -> Result<(u64, Option<u64>)> {
        let md = self
            .inner
            .metadata(path)
            .await
            .map_err(|e| friendly("consultar", path, e))?;
        let modified = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        Ok((md.len(), modified))
    }

    /// Le um arquivo de texto UTF-8 de ate `max` bytes.
    pub async fn read_text(&self, path: &str, max: u64) -> Result<TextFile> {
        let (size, modified) = self.stat(path).await?;
        if size > max {
            return Err(Error::Sftp(format!(
                "arquivo grande demais para editar aqui ({size} bytes; limite {max}). Baixe-o."
            )));
        }
        let mut f = self
            .inner
            .open(path)
            .await
            .map_err(|e| friendly("abrir", path, e))?;
        let mut buf = Vec::new();
        (&mut f).take(max + 1).read_to_end(&mut buf).await.map_err(local_err)?;
        if buf.len() as u64 > max {
            return Err(Error::Sftp("arquivo grande demais para editar aqui".into()));
        }
        if buf.contains(&0) {
            return Err(Error::Sftp("parece um arquivo binário; não dá para editar como texto".into()));
        }
        let content = String::from_utf8(buf)
            .map_err(|_| Error::Sftp("o arquivo não está em UTF-8; não dá para editar como texto".into()))?;
        Ok(TextFile { content, size, modified })
    }

    /// Grava `data` em `path` (substitui o conteudo; permissoes do arquivo existente sao mantidas).
    pub async fn write_bytes(&self, path: &str, data: &[u8]) -> Result<()> {
        let mut dst = self
            .inner
            .create(path)
            .await
            .map_err(|e| friendly("gravar", path, e))?;
        dst.write_all(data).await.map_err(local_err)?;
        dst.shutdown().await.map_err(local_err)?;
        Ok(())
    }

    /// Baixa `remote` para qualquer destino gravavel. `on(feito, total)`.
    pub async fn download_to<W: AsyncWrite + Unpin>(
        &self,
        remote: &str,
        dst: &mut W,
        mut on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        let total = self
            .inner
            .metadata(remote)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let mut src = self
            .inner
            .open(remote)
            .await
            .map_err(|e| friendly("abrir", remote, e))?;
        let n = copy_progress(&mut src, dst, total, &mut on)
            .await
            .map_err(copy_err)?;
        dst.flush().await.map_err(local_err)?;
        Ok(n)
    }

    pub async fn download(
        &self,
        remote: &str,
        local: &Path,
        on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        let mut dst = tokio::fs::File::create(local).await.map_err(local_err)?;
        self.download_to(remote, &mut dst, on).await
    }

    /// Envia de qualquer origem legivel para `remote`.
    pub async fn upload_from<R: AsyncRead + Unpin>(
        &self,
        src: &mut R,
        total: u64,
        remote: &str,
        mut on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        let mut dst = self
            .inner
            .create(remote)
            .await
            .map_err(|e| friendly("criar", remote, e))?;
        let n = copy_progress(src, &mut dst, total, &mut on)
            .await
            .map_err(copy_err)?;
        dst.shutdown().await.map_err(local_err)?;
        Ok(n)
    }

    pub async fn upload(
        &self,
        local: &Path,
        remote: &str,
        on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        let mut src = tokio::fs::File::open(local).await.map_err(local_err)?;
        let total = src.metadata().await.map(|m| m.len()).unwrap_or(0);
        self.upload_from(&mut src, total, remote, on).await
    }

    /// Envia uma pasta inteira (recursivo). Links simbolicos locais sao ignorados.
    /// `on(feito, total)` conta bytes de todos os arquivos.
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
        let remote_root = format!("{}/{}", remote_parent.trim_end_matches('/'), name);

        // Varredura local: pastas (pais antes dos filhos) e arquivos com tamanho.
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
        let total: u64 = files.iter().map(|f| f.1).sum();
        let rpath = |rel: &Path| -> String {
            let parts: Vec<String> =
                rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            format!("{remote_root}/{}", parts.join("/"))
        };

        let _ = self.inner.create_dir(&remote_root).await; // pode ja existir
        for d in &dirs {
            let _ = self.inner.create_dir(&rpath(d)).await;
        }
        let mut base = 0u64;
        for (rel, size) in &files {
            let mut f = tokio::fs::File::open(local.join(rel)).await.map_err(local_err)?;
            self.upload_from(&mut f, *size, &rpath(rel), |d, _| on(base + d, total)).await?;
            base += size;
        }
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
        let name = remote.rsplit('/').next().unwrap_or("pasta");
        let safe = |n: &str| !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', ':', '\0']);
        if !safe(name) {
            return Err(Error::Msg(format!("nome de pasta recusado: {name}")));
        }
        let local_root = local_parent.join(name);

        let mut dirs: Vec<String> = Vec::new();
        let mut files: Vec<(String, u64)> = Vec::new();
        let mut stack = vec![String::new()];
        while let Some(rel) = stack.pop() {
            let dir = if rel.is_empty() { remote.to_string() } else { format!("{remote}/{rel}") };
            for e in self
                .inner
                .read_dir(&dir)
                .await
                .map_err(|e| friendly("listar", &dir, e))?
            {
                let n = e.file_name();
                if n == "." || n == ".." {
                    continue;
                }
                if !safe(&n) {
                    // Nome vindo do servidor que sairia da pasta de destino.
                    return Err(Error::Msg(format!("nome de arquivo inseguro no servidor: {n:?}")));
                }
                let child = if rel.is_empty() { n.clone() } else { format!("{rel}/{n}") };
                let ft = e.file_type();
                if ft.is_dir() {
                    dirs.push(child.clone());
                    stack.push(child);
                } else if !ft.is_symlink() {
                    files.push((child, e.metadata().len()));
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
            self.download_to(&format!("{remote}/{rel}"), &mut dst, |d, _| on(base + d, total)).await?;
            base += size;
        }
        Ok(base)
    }

    pub async fn mkdir(&self, path: &str) -> Result<()> {
        self.inner
            .create_dir(path)
            .await
            .map_err(|e| friendly("criar a pasta", path, e))
    }

    pub async fn remove(&self, path: &str, is_dir: bool) -> Result<()> {
        if is_dir {
            self.inner
                .remove_dir(path)
                .await
                .map_err(|e| friendly("excluir a pasta", path, e))
        } else {
            self.inner
                .remove_file(path)
                .await
                .map_err(|e| friendly("excluir", path, e))
        }
    }

    /// Exclui a pasta e tudo dentro dela. Links simbolicos sao removidos como
    /// arquivos (nunca seguidos), entao nada fora da pasta e apagado.
    pub fn remove_recursive<'a>(
        &'a self,
        path: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let trimmed = path.trim_end_matches('/');
            if trimmed.is_empty() {
                return Err(Error::Sftp("recusado: não apago a raiz do servidor".into()));
            }
            let entries = self
                .inner
                .read_dir(trimmed)
                .await
                .map_err(|e| friendly("listar", trimmed, e))?;
            for e in entries {
                let name = e.file_name();
                if name == "." || name == ".." {
                    continue;
                }
                let child = format!("{trimmed}/{name}");
                if e.file_type().is_dir() {
                    self.remove_recursive(&child).await?;
                } else {
                    self.inner
                        .remove_file(&child)
                        .await
                        .map_err(|e| friendly("excluir", &child, e))?;
                }
            }
            self.inner
                .remove_dir(trimmed)
                .await
                .map_err(|e| friendly("excluir a pasta", trimmed, e))
        })
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.inner
            .rename(from, to)
            .await
            .map_err(|e| friendly("renomear", from, e))
    }
}
