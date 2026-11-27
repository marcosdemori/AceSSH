//! Comandos salvos (snippets) para disparar no terminal com um clique.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub name: String,
    pub command: String,
    /// Envia Enter ao final (executa na hora). Desmarcado = so digita o texto.
    #[serde(default)]
    pub auto_enter: bool,
}

pub fn load(path: &Path) -> Vec<Snippet> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(path: &Path, list: &[Snippet]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(list).map_err(std::io::Error::other)?;
    std::fs::write(path, json)
}

pub fn upsert(list: &mut Vec<Snippet>, item: Snippet) {
    match list.iter_mut().find(|s| s.name == item.name) {
        Some(existing) => *existing = item,
        None => list.push(item),
    }
}
