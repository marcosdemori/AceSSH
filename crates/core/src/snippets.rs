//! Comandos salvos (snippets) para disparar no terminal com um clique.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub name: String,
    pub command: String,
    /// Envia Enter ao final (executa na hora). Desmarcado = so digita o texto.
    #[serde(default)]
    pub auto_enter: bool,
}
