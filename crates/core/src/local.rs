//! Lado local do painel duplo. So o app desktop expoe isto: o servidor web nunca,
//! porque listaria os arquivos da maquina onde ele roda.

use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::sftp::FileEntry;

#[derive(Debug, Serialize)]
pub struct LocalListing {
    pub path: String,
    /// `None` na raiz do disco.
    pub parent: Option<String>,
    pub entries: Vec<FileEntry>,
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Lista `path` (vazio = pasta do usuario): pastas primeiro, depois por nome.
pub fn list(path: Option<&str>) -> Result<LocalListing, String> {
    let dir = match path.map(str::trim).filter(|p| !p.is_empty()) {
        // "C:" sozinho seria a pasta atual do disco C, nao a raiz.
        Some(p) if p.ends_with(':') => PathBuf::from(format!("{p}{}", std::path::MAIN_SEPARATOR)),
        Some(p) => PathBuf::from(p),
        None => home(),
    };
    if !dir.is_absolute() {
        return Err("informe um caminho completo".into());
    }
    let read = std::fs::read_dir(&dir).map_err(|e| format!("não foi possível abrir '{}': {e}", dir.display()))?;
    let mut entries = Vec::new();
    for item in read.flatten() {
        // Itens sem permissao de leitura ficam de fora em vez de derrubar a lista.
        let Ok(kind) = item.file_type() else { continue };
        let is_symlink = kind.is_symlink();
        let meta = if is_symlink { std::fs::metadata(item.path()).ok() } else { item.metadata().ok() };
        entries.push(FileEntry {
            name: item.file_name().to_string_lossy().into_owned(),
            is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
            is_symlink,
            size: meta.as_ref().map_or(0, |m| m.len()),
            modified: meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs()),
            mode: None,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(LocalListing {
        parent: dir.parent().map(|p| p.display().to_string()),
        path: dir.display().to_string(),
        entries,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn lista_pastas_primeiro_e_recusa_caminho_relativo() {
        let dir = std::env::temp_dir().join(format!("acessh-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("zpasta")).unwrap();
        std::fs::write(dir.join("a.txt"), "oi").unwrap();

        let r = super::list(dir.to_str()).unwrap();
        let names: Vec<&str> = r.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["zpasta", "a.txt"]);
        assert_eq!(r.entries[1].size, 2);
        assert!(r.parent.is_some());
        assert!(super::list(Some("relativo")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
