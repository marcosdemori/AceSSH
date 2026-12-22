//! Painel de arquivos independente do protocolo: o mesmo conjunto de operacoes
//! sobre SFTP (canal da sessao SSH) ou FTP/FTPS. O motor e a interface nao
//! precisam saber qual dos dois esta por tras de uma sessao.

use std::path::Path;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::ftp::FtpClient;
use crate::sftp::{FileEntry, Sftp, TextFile};
use crate::ssh::Result;

#[derive(Clone)]
pub enum Files {
    Sftp(Arc<Sftp>),
    Ftp(Arc<FtpClient>),
}

/// Repete a mesma chamada nos dois protocolos (os metodos tem nomes e assinaturas iguais).
macro_rules! both {
    ($self:ident, $x:ident => $call:expr) => {
        match $self {
            Files::Sftp($x) => $call,
            Files::Ftp($x) => $call,
        }
    };
}

impl Files {
    pub async fn canonical(&self, path: &str) -> Result<String> {
        both!(self, f => f.canonical(path).await)
    }

    pub async fn list(&self, path: &str) -> Result<Vec<FileEntry>> {
        both!(self, f => f.list(path).await)
    }

    pub async fn stat(&self, path: &str) -> Result<(u64, Option<u64>)> {
        both!(self, f => f.stat(path).await)
    }

    pub async fn read_text(&self, path: &str, max: u64) -> Result<TextFile> {
        both!(self, f => f.read_text(path, max).await)
    }

    pub async fn write_bytes(&self, path: &str, data: &[u8]) -> Result<()> {
        both!(self, f => f.write_bytes(path, data).await)
    }

    pub async fn download_to<W: AsyncWrite + Unpin>(
        &self,
        remote: &str,
        dst: &mut W,
        on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        both!(self, f => f.download_to(remote, dst, on).await)
    }

    pub async fn download(&self, remote: &str, local: &Path, on: impl FnMut(u64, u64) -> bool) -> Result<u64> {
        both!(self, f => f.download(remote, local, on).await)
    }

    pub async fn upload_from<R: AsyncRead + Unpin>(
        &self,
        src: &mut R,
        total: u64,
        remote: &str,
        on: impl FnMut(u64, u64) -> bool,
    ) -> Result<u64> {
        both!(self, f => f.upload_from(src, total, remote, on).await)
    }

    pub async fn upload(&self, local: &Path, remote: &str, on: impl FnMut(u64, u64) -> bool) -> Result<u64> {
        both!(self, f => f.upload(local, remote, on).await)
    }

    pub async fn upload_dir(&self, local: &Path, remote_parent: &str, on: impl FnMut(u64, u64) -> bool) -> Result<u64> {
        both!(self, f => f.upload_dir(local, remote_parent, on).await)
    }

    pub async fn download_dir(&self, remote: &str, local_parent: &Path, on: impl FnMut(u64, u64) -> bool) -> Result<u64> {
        both!(self, f => f.download_dir(remote, local_parent, on).await)
    }

    pub async fn mkdir(&self, path: &str) -> Result<()> {
        both!(self, f => f.mkdir(path).await)
    }

    pub async fn remove(&self, path: &str, is_dir: bool) -> Result<()> {
        both!(self, f => f.remove(path, is_dir).await)
    }

    pub async fn remove_recursive(&self, path: &str) -> Result<()> {
        both!(self, f => f.remove_recursive(path).await)
    }

    pub async fn chmod(&self, path: &str, mode: u32) -> Result<()> {
        both!(self, f => f.chmod(path, mode).await)
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        both!(self, f => f.rename(from, to).await)
    }
}
