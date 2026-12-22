//! Nucleo do AceSSH: logica compartilhada entre desktop (Tauri) e web (server).
//! Aqui ficarao as sessoes SSH, SFTP e o cofre de credenciais, sem nenhuma UI.

pub mod engine;
pub mod files;
pub mod forward;
pub mod ftp;
pub mod hosts;
pub mod import;
pub mod local;
pub mod logsink;
pub mod sftp;
pub mod snippets;
pub mod ssh;
pub mod store;
pub mod vault;

/// Como autenticar em um servidor.
#[derive(Debug, Clone)]
pub enum Auth {
    /// Chave privada em disco (preferida).
    KeyFile { path: String },
    /// Usa o ssh-agent do sistema.
    Agent,
    /// Senha. Evitar guardar em texto; sera tratada pelo cofre.
    Password,
}

/// Definicao de um servidor salvo.
#[derive(Debug, Clone)]
pub struct HostConfig {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: Auth,
}

impl HostConfig {
    pub fn new(name: &str, host: &str, user: &str, auth: Auth) -> Self {
        Self {
            name: name.into(),
            host: host.into(),
            port: 22,
            user: user.into(),
            auth,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porta_padrao_e_22() {
        let h = HostConfig::new("srv", "10.0.0.1", "root", Auth::Agent);
        assert_eq!(h.port, 22);
    }
}
