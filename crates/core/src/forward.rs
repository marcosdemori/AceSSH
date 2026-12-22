//! Encaminhamento de portas: local (`-L`), remoto (`-R`) e dinamico/SOCKS5 (`-D`).

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForwardKind {
    /// Porta neste computador que leva a um destino visto pelo servidor.
    Local,
    /// Porta no servidor que leva a um destino visto por este computador.
    Remote,
    /// Proxy SOCKS5 neste computador, saindo pelo servidor.
    Dynamic,
}

/// Destinos dos encaminhamentos remotos ativos, pela porta aberta no servidor.
pub(crate) type RemoteTargets = Arc<Mutex<HashMap<u32, (String, u16, tokio::sync::watch::Sender<()>)>>>;

/// Prazo para o cliente SOCKS dizer aonde quer ir.
const SOCKS_PATIENCE: Duration = Duration::from_secs(10);

/// Codigos de resposta do SOCKS5 (RFC 1928).
pub(crate) const SOCKS_OK: u8 = 0;
pub(crate) const SOCKS_REFUSED: u8 = 5;

pub(crate) async fn socks_reply<S: AsyncWrite + Unpin>(sock: &mut S, code: u8) -> std::io::Result<()> {
    // Endereco de ligacao 0.0.0.0:0: os clientes o ignoram em CONNECT.
    sock.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

/// Faz a negociacao SOCKS5 (sem autenticacao, so CONNECT) e devolve o destino pedido.
pub(crate) async fn socks_handshake<S>(sock: &mut S) -> std::io::Result<(String, u16)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::time::timeout(SOCKS_PATIENCE, negotiate(sock))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "SOCKS: sem pedido"))?
}

async fn negotiate<S>(sock: &mut S) -> std::io::Result<(String, u16)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("SOCKS: {m}"));
    let mut head = [0u8; 2];
    sock.read_exact(&mut head).await?;
    if head[0] != 5 {
        return Err(bad("apenas SOCKS5"));
    }
    let mut methods = vec![0u8; head[1] as usize];
    sock.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        sock.write_all(&[5, 0xff]).await?;
        return Err(bad("o cliente exige autenticação"));
    }
    sock.write_all(&[5, 0]).await?;

    let mut req = [0u8; 4];
    sock.read_exact(&mut req).await?;
    if req[0] != 5 || req[1] != 1 {
        socks_reply(sock, 7).await?; // comando nao suportado
        return Err(bad("só o comando CONNECT é suportado"));
    }
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            sock.read_exact(&mut a).await?;
            Ipv4Addr::from(a).to_string()
        }
        4 => {
            let mut a = [0u8; 16];
            sock.read_exact(&mut a).await?;
            Ipv6Addr::from(a).to_string()
        }
        3 => {
            let len = sock.read_u8().await? as usize;
            let mut name = vec![0u8; len];
            sock.read_exact(&mut name).await?;
            String::from_utf8(name).map_err(|_| bad("nome de destino inválido"))?
        }
        _ => {
            socks_reply(sock, 8).await?; // tipo de endereco nao suportado
            return Err(bad("tipo de endereço desconhecido"));
        }
    };
    let port = sock.read_u16().await?;
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(bytes: &[u8]) -> std::io::Result<(String, u16)> {
        let (mut client, mut server) = tokio::io::duplex(1024);
        client.write_all(bytes).await.unwrap();
        socks_handshake(&mut server).await
    }

    #[tokio::test]
    async fn entende_nome_ipv4_e_ipv6() {
        let name = [&[5u8, 1, 0, 5, 1, 0, 3, 7][..], b"exemplo", &[0, 80]].concat();
        assert_eq!(ask(&name).await.unwrap(), ("exemplo".into(), 80));
        let v4 = [5u8, 1, 0, 5, 1, 0, 1, 10, 0, 0, 7, 0x1f, 0x90];
        assert_eq!(ask(&v4).await.unwrap(), ("10.0.0.7".into(), 8080));
        let mut v6 = vec![5u8, 1, 0, 5, 1, 0, 4];
        v6.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        v6.extend_from_slice(&[0, 22]);
        assert_eq!(ask(&v6).await.unwrap(), ("::1".into(), 22));
    }

    #[tokio::test]
    async fn recusa_socks4_autenticacao_e_bind() {
        assert!(ask(&[4, 1, 0, 80]).await.is_err());
        assert!(ask(&[5, 1, 2]).await.is_err()); // so oferece usuario/senha
        assert!(ask(&[5, 1, 0, 5, 2, 0, 1, 0, 0, 0, 0, 0, 0]).await.is_err()); // BIND
    }
}
