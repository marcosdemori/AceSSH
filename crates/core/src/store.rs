//! Banco SQLite local (`acessh.db`, um por pasta de dados): servidores, snippets,
//! impressoes digitais dos servidores, favoritos, recentes e preferencias da interface.
//!
//! O SQLite vem compilado dentro do binario (rusqlite `bundled`): nada a instalar.
//! Senhas NUNCA entram aqui (ficam no cofre do sistema).
//!
//! Na primeira abertura, importa os arquivos antigos (`hosts.json`, `snippets.json`,
//! `known_hosts`) numa unica transacao e so depois de gravar com sucesso apaga os
//! arquivos. Um arquivo ilegivel nao e importado nem apagado.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::hosts::SavedHost;
use crate::snippets::Snippet;

pub const DB_FILE: &str = "acessh.db";

/// Versao do esquema (PRAGMA user_version). Suba ao mudar as tabelas.
const SCHEMA_VERSION: i32 = 3;

const SCHEMA_V1: &str = "
CREATE TABLE IF NOT EXISTS hosts (
    name     TEXT PRIMARY KEY NOT NULL,
    host     TEXT NOT NULL,
    port     INTEGER NOT NULL,
    user     TEXT NOT NULL,
    key_path TEXT,
    grp      TEXT,
    jump     TEXT
);
CREATE TABLE IF NOT EXISTS snippets (
    name       TEXT PRIMARY KEY NOT NULL,
    command    TEXT NOT NULL,
    auto_enter INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS known_hosts (
    id          TEXT PRIMARY KEY NOT NULL,
    fingerprint TEXT NOT NULL,
    added_at    INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS favorites (
    name TEXT PRIMARY KEY NOT NULL
);
CREATE TABLE IF NOT EXISTS recents (
    name     TEXT PRIMARY KEY NOT NULL,
    host     TEXT NOT NULL,
    port     INTEGER NOT NULL,
    user     TEXT NOT NULL,
    key_path TEXT,
    grp      TEXT,
    jump     TEXT,
    ts       INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS prefs (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
";

/// Conexao recente (dados do servidor + quando conectou, em ms desde 1970).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    #[serde(flatten)]
    pub host: SavedHost,
    pub ts: i64,
}

/// Impressao digital confiavel de um servidor ("host:porta").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownHost {
    pub id: String,
    pub fingerprint: String,
    /// Quando foi aceita (ms desde 1970); 0 = veio do arquivo antigo.
    pub added_at: i64,
}

/// Resumo da importacao dos arquivos antigos, para mostrar na tela inicial.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Migration {
    pub hosts: usize,
    pub snippets: usize,
    pub known_hosts: usize,
    /// Arquivos antigos apagados depois de importados.
    pub removed: Vec<String>,
    /// Arquivos ilegiveis (mantidos) ou que nao puderam ser apagados.
    pub problems: Vec<String>,
}

pub struct Store {
    conn: Mutex<Connection>,
    path: PathBuf,
    migration: Mutex<Option<Migration>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Store({})", self.path.display())
    }
}

fn s<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn host_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SavedHost> {
    Ok(SavedHost {
        name: r.get("name")?,
        host: r.get("host")?,
        port: r.get("port")?,
        user: r.get("user")?,
        key_path: r.get("key_path")?,
        group: r.get("grp")?,
        jump: r.get("jump")?,
        // A tabela de recentes nao tem a coluna (o icone vem do servidor salvo).
        icon: r.get::<_, Option<String>>("icon").ok().flatten(),
        protocol: crate::hosts::sanitize_protocol(r.get::<_, Option<String>>("protocol").ok().flatten()),
    })
}

/// Insere ou substitui pelo nome (mantem a posicao original na lista).
fn upsert_host_tx(tx: &Transaction<'_>, h: &SavedHost) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO hosts (name, host, port, user, key_path, grp, jump, icon, protocol)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(name) DO UPDATE SET host = excluded.host, port = excluded.port,
             user = excluded.user, key_path = excluded.key_path, grp = excluded.grp,
             jump = excluded.jump, icon = excluded.icon, protocol = excluded.protocol",
        params![
            h.name,
            h.host,
            h.port,
            h.user,
            h.key_path,
            h.group,
            h.jump,
            crate::hosts::sanitize_icon(h.icon.clone()),
            crate::hosts::sanitize_protocol(h.protocol.clone())
        ],
    )?;
    Ok(())
}

fn upsert_snippet_tx(tx: &Transaction<'_>, sn: &Snippet) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO snippets (name, command, auto_enter) VALUES (?1, ?2, ?3)
         ON CONFLICT(name) DO UPDATE SET command = excluded.command, auto_enter = excluded.auto_enter",
        params![sn.name, sn.command, sn.auto_enter],
    )?;
    Ok(())
}

/// Arquivo antigo lido para importacao.
enum Legacy<T> {
    Missing,
    Bad(String),
    Ok(T),
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Legacy<T> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Legacy::Missing,
        Err(e) => Legacy::Bad(e.to_string()),
        Ok(text) => match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
            Ok(v) => Legacy::Ok(v),
            Err(e) => Legacy::Bad(e.to_string()),
        },
    }
}

/// Linhas "host:porta impressao" do known_hosts antigo.
fn read_known_hosts(path: &Path) -> Legacy<Vec<(String, String)>> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Legacy::Missing,
        Err(e) => Legacy::Bad(e.to_string()),
        Ok(text) => Legacy::Ok(
            text.lines()
                .filter_map(|l| {
                    let (id, fp) = l.trim().split_once(' ')?;
                    Some((id.to_string(), fp.trim().to_string()))
                })
                .collect(),
        ),
    }
}

impl Store {
    /// Abre (ou cria) `dir/acessh.db` e importa os arquivos antigos da mesma pasta.
    pub fn open(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(s)?;
        let path = dir.join(DB_FILE);
        let conn = Connection::open(&path).map_err(|e| format!("banco {}: {e}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(s)?;
        let version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(s)?;
        if version > SCHEMA_VERSION {
            return Err(format!(
                "o banco {} é de uma versão mais nova do AceSSH (esquema {version}); atualize o aplicativo",
                path.display()
            ));
        }
        if version < 1 {
            conn.execute_batch(SCHEMA_V1).map_err(s)?;
        }
        if version < 2 {
            // v2: icone por servidor (galeria ou imagem pequena).
            conn.execute_batch("ALTER TABLE hosts ADD COLUMN icon TEXT;").map_err(s)?;
        }
        if version < 3 {
            // v3: protocolo (SSH, FTP ou FTPS) do servidor e da conexao recente.
            conn.execute_batch(
                "ALTER TABLE hosts ADD COLUMN protocol TEXT; ALTER TABLE recents ADD COLUMN protocol TEXT;",
            )
            .map_err(s)?;
        }
        conn.pragma_update(None, "user_version", SCHEMA_VERSION).map_err(s)?;
        let store = Store { conn: Mutex::new(conn), path, migration: Mutex::new(None) };
        let rep = store.import_legacy(dir)?;
        if let Some(r) = &rep {
            eprintln!("AceSSH: migração {r:?}");
        }
        *store.migration.lock().unwrap_or_else(|p| p.into_inner()) = rep;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        // Um painel que entrou em panico nao deve travar o banco para sempre.
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Importa hosts.json, snippets.json e known_hosts (se existirem) e apaga os
    /// arquivos depois de gravar. Devolve `None` quando nao havia nada a migrar.
    fn import_legacy(&self, dir: &Path) -> Result<Option<Migration>, String> {
        let hosts_p = dir.join("hosts.json");
        let snips_p = dir.join("snippets.json");
        let known_p = dir.join("known_hosts");
        let hosts = read_json::<Vec<SavedHost>>(&hosts_p);
        let snips = read_json::<Vec<Snippet>>(&snips_p);
        let known = read_known_hosts(&known_p);
        if matches!((&hosts, &snips, &known), (Legacy::Missing, Legacy::Missing, Legacy::Missing)) {
            return Ok(None);
        }
        let mut rep = Migration::default();
        let mut done: Vec<&Path> = Vec::new();
        let bad = |rep: &mut Migration, p: &Path, e: &str| {
            rep.problems.push(format!("{} não foi importado ({e}). O arquivo foi mantido.", p.display()));
        };

        let mut conn = self.lock();
        let tx = conn.transaction().map_err(s)?;
        match &hosts {
            Legacy::Ok(list) => {
                for h in list {
                    upsert_host_tx(&tx, h).map_err(s)?;
                }
                rep.hosts = list.len();
                done.push(&hosts_p);
            }
            Legacy::Bad(e) => bad(&mut rep, &hosts_p, e),
            Legacy::Missing => {}
        }
        match &snips {
            Legacy::Ok(list) => {
                for sn in list {
                    upsert_snippet_tx(&tx, sn).map_err(s)?;
                }
                rep.snippets = list.len();
                done.push(&snips_p);
            }
            Legacy::Bad(e) => bad(&mut rep, &snips_p, e),
            Legacy::Missing => {}
        }
        match &known {
            Legacy::Ok(list) => {
                // A primeira linha de cada servidor vale (igual ao comportamento antigo).
                for (id, fp) in list {
                    tx.execute(
                        "INSERT OR IGNORE INTO known_hosts (id, fingerprint, added_at) VALUES (?1, ?2, 0)",
                        params![id, fp],
                    )
                    .map_err(s)?;
                }
                rep.known_hosts = list.len();
                done.push(&known_p);
            }
            Legacy::Bad(e) => bad(&mut rep, &known_p, e),
            Legacy::Missing => {}
        }
        tx.commit().map_err(s)?;
        drop(conn);

        // So depois do commit: se algo falhar antes, os arquivos continuam la.
        for p in done {
            match std::fs::remove_file(p) {
                Ok(()) => rep.removed.push(p.display().to_string()),
                Err(e) => rep.problems.push(format!("Não foi possível apagar {}: {e}", p.display())),
            }
        }
        Ok(Some(rep))
    }

    /// Resultado da migracao feita nesta abertura (entregue uma vez so).
    pub fn take_migration(&self) -> Option<Migration> {
        self.migration.lock().unwrap_or_else(|p| p.into_inner()).take()
    }

    // ---------- servidores ----------
    pub fn list_hosts(&self) -> Result<Vec<SavedHost>, String> {
        let conn = self.lock();
        let mut st = conn
            .prepare("SELECT name, host, port, user, key_path, grp, jump, icon, protocol FROM hosts ORDER BY rowid")
            .map_err(s)?;
        let rows = st.query_map([], host_from_row).map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }

    /// Insere ou substitui varios servidores numa transacao (salvar e importar).
    pub fn upsert_hosts(&self, list: &[SavedHost]) -> Result<(), String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(s)?;
        for h in list {
            upsert_host_tx(&tx, h).map_err(s)?;
        }
        tx.commit().map_err(s)
    }

    pub fn delete_host(&self, name: &str) -> Result<(), String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(s)?;
        tx.execute("DELETE FROM hosts WHERE name = ?1", [name]).map_err(s)?;
        tx.execute("DELETE FROM favorites WHERE name = ?1", [name]).map_err(s)?;
        tx.commit().map_err(s)
    }

    // ---------- snippets ----------
    pub fn list_snippets(&self) -> Result<Vec<Snippet>, String> {
        let conn = self.lock();
        let mut st = conn
            .prepare("SELECT name, command, auto_enter FROM snippets ORDER BY rowid")
            .map_err(s)?;
        let rows = st
            .query_map([], |r| {
                Ok(Snippet { name: r.get(0)?, command: r.get(1)?, auto_enter: r.get(2)? })
            })
            .map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }

    pub fn upsert_snippet(&self, sn: &Snippet) -> Result<(), String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(s)?;
        upsert_snippet_tx(&tx, sn).map_err(s)?;
        tx.commit().map_err(s)
    }

    pub fn delete_snippet(&self, name: &str) -> Result<(), String> {
        self.lock().execute("DELETE FROM snippets WHERE name = ?1", [name]).map_err(s)?;
        Ok(())
    }

    // ---------- impressoes digitais (known hosts) ----------
    pub fn known_fingerprint(&self, id: &str) -> Result<Option<String>, String> {
        self.lock()
            .query_row("SELECT fingerprint FROM known_hosts WHERE id = ?1", [id], |r| r.get(0))
            .optional()
            .map_err(s)
    }

    /// Registra a impressao digital de um servidor novo. Nao substitui uma existente.
    pub fn remember_fingerprint(&self, id: &str, fingerprint: &str) -> Result<(), String> {
        self.lock()
            .execute(
                "INSERT OR IGNORE INTO known_hosts (id, fingerprint, added_at) VALUES (?1, ?2, ?3)",
                params![id, fingerprint, now_ms()],
            )
            .map_err(s)?;
        Ok(())
    }

    pub fn list_known_hosts(&self) -> Result<Vec<KnownHost>, String> {
        let conn = self.lock();
        let mut st = conn
            .prepare("SELECT id, fingerprint, added_at FROM known_hosts ORDER BY id")
            .map_err(s)?;
        let rows = st
            .query_map([], |r| Ok(KnownHost { id: r.get(0)?, fingerprint: r.get(1)?, added_at: r.get(2)? }))
            .map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }

    /// Esquece a impressao digital (a proxima conexao pergunta de novo).
    pub fn forget_known_host(&self, id: &str) -> Result<(), String> {
        self.lock().execute("DELETE FROM known_hosts WHERE id = ?1", [id]).map_err(s)?;
        Ok(())
    }

    // ---------- favoritos ----------
    pub fn favorites(&self) -> Result<Vec<String>, String> {
        let conn = self.lock();
        let mut st = conn.prepare("SELECT name FROM favorites ORDER BY rowid").map_err(s)?;
        let rows = st.query_map([], |r| r.get(0)).map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }

    pub fn set_favorite(&self, name: &str, on: bool) -> Result<(), String> {
        let conn = self.lock();
        if on {
            conn.execute("INSERT OR IGNORE INTO favorites (name) VALUES (?1)", [name])
        } else {
            conn.execute("DELETE FROM favorites WHERE name = ?1", [name])
        }
        .map_err(s)?;
        Ok(())
    }

    // ---------- recentes ----------
    /// Mais recentes primeiro. Guarda um registro por nome (a ultima conexao).
    pub fn recents(&self) -> Result<Vec<Recent>, String> {
        let conn = self.lock();
        let mut st = conn
            .prepare("SELECT name, host, port, user, key_path, grp, jump, protocol, ts FROM recents ORDER BY ts DESC")
            .map_err(s)?;
        let rows = st
            .query_map([], |r| Ok(Recent { host: host_from_row(r)?, ts: r.get("ts")? }))
            .map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }

    pub fn add_recent(&self, h: &SavedHost, ts: i64) -> Result<(), String> {
        self.lock()
            .execute(
                "INSERT INTO recents (name, host, port, user, key_path, grp, jump, ts, protocol)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(name) DO UPDATE SET host = excluded.host, port = excluded.port,
                     user = excluded.user, key_path = excluded.key_path, grp = excluded.grp,
                     jump = excluded.jump, protocol = excluded.protocol, ts = MAX(recents.ts, excluded.ts)",
                params![
                    h.name,
                    h.host,
                    h.port,
                    h.user,
                    h.key_path,
                    h.group,
                    h.jump,
                    ts,
                    crate::hosts::sanitize_protocol(h.protocol.clone())
                ],
            )
            .map_err(s)?;
        Ok(())
    }

    pub fn remove_recent(&self, name: &str) -> Result<(), String> {
        self.lock().execute("DELETE FROM recents WHERE name = ?1", [name]).map_err(s)?;
        Ok(())
    }

    pub fn clear_recents(&self) -> Result<(), String> {
        self.lock().execute("DELETE FROM recents", []).map_err(s)?;
        Ok(())
    }

    // ---------- preferencias da interface ----------
    pub fn prefs(&self) -> Result<BTreeMap<String, String>, String> {
        let conn = self.lock();
        let mut st = conn.prepare("SELECT key, value FROM prefs").map_err(s)?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }

    /// `None` apaga a preferencia.
    pub fn set_pref(&self, key: &str, value: Option<&str>) -> Result<(), String> {
        let conn = self.lock();
        match value {
            Some(v) => conn.execute(
                "INSERT INTO prefs (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, v],
            ),
            None => conn.execute("DELETE FROM prefs WHERE key = ?1", [key]),
        }
        .map_err(s)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("acessh-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn h(name: &str, port: u16) -> SavedHost {
        SavedHost {
            name: name.into(),
            host: "10.0.0.1".into(),
            port,
            user: "root".into(),
            key_path: None,
            group: Some("Prod".into()),
            jump: None,
            icon: None,
            protocol: None,
        }
    }

    #[test]
    fn importa_arquivos_antigos_e_apaga() {
        let dir = tmp("legado");
        std::fs::write(dir.join("hosts.json"), serde_json::to_string(&vec![h("b", 22), h("a", 2222)]).unwrap()).unwrap();
        std::fs::write(
            dir.join("snippets.json"),
            r#"[{"name":"disco","command":"df -h","auto_enter":true}]"#,
        )
        .unwrap();
        std::fs::write(dir.join("known_hosts"), "srv:22 SHA256:aaa\nsrv:22 SHA256:zzz\noutro:22 SHA256:bbb\n").unwrap();

        let st = Store::open(&dir).unwrap();
        let rep = st.take_migration().unwrap();
        assert_eq!((rep.hosts, rep.snippets, rep.known_hosts), (2, 1, 3));
        assert_eq!(rep.removed.len(), 3);
        assert!(rep.problems.is_empty());
        assert!(st.take_migration().is_none()); // entregue uma vez so
        let names: Vec<_> = st.list_hosts().unwrap().into_iter().map(|x| x.name).collect();
        assert_eq!(names, ["b", "a"]); // ordem do arquivo preservada
        assert_eq!(st.list_snippets().unwrap()[0].command, "df -h");
        assert!(st.list_snippets().unwrap()[0].auto_enter);
        assert_eq!(st.known_fingerprint("srv:22").unwrap().as_deref(), Some("SHA256:aaa"));
        assert_eq!(st.list_known_hosts().unwrap().len(), 2);
        assert!(!dir.join("hosts.json").exists());
        assert!(!dir.join("snippets.json").exists());
        assert!(!dir.join("known_hosts").exists());

        // Reabrir nao duplica nem perde nada.
        drop(st);
        let st = Store::open(&dir).unwrap();
        assert!(st.take_migration().is_none()); // sem arquivos antigos, sem resumo
        assert_eq!(st.list_hosts().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arquivo_corrompido_nao_e_apagado() {
        let dir = tmp("corrompido");
        std::fs::write(dir.join("hosts.json"), "[{\"name\": \"meio arquivo").unwrap();
        let st = Store::open(&dir).unwrap();
        assert!(st.list_hosts().unwrap().is_empty());
        assert!(dir.join("hosts.json").exists());
        let rep = st.take_migration().unwrap();
        assert_eq!(rep.problems.len(), 1);
        assert!(rep.removed.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_mantem_posicao_e_delete_limpa_favorito() {
        let dir = tmp("crud");
        let st = Store::open(&dir).unwrap();
        st.upsert_hosts(&[h("a", 22), h("b", 22)]).unwrap();
        st.upsert_hosts(&[h("a", 2222)]).unwrap();
        let list = st.list_hosts().unwrap();
        assert_eq!(list[0].name, "a");
        assert_eq!(list[0].port, 2222);
        st.set_favorite("b", true).unwrap();
        st.delete_host("b").unwrap();
        assert!(st.favorites().unwrap().is_empty());
        assert_eq!(st.list_hosts().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn icone_e_gravado_e_validado() {
        let dir = tmp("icone");
        let st = Store::open(&dir).unwrap();
        let mut a = h("a", 22);
        a.icon = Some("g:database".into());
        let mut b = h("b", 22);
        b.icon = Some("javascript:alert(1)".into()); // invalido: grava sem icone
        st.upsert_hosts(&[a, b]).unwrap();
        let list = st.list_hosts().unwrap();
        assert_eq!(list[0].icon.as_deref(), Some("g:database"));
        assert_eq!(list[1].icon, None);
        // recentes continuam funcionando sem a coluna
        st.add_recent(&list[0], 1).unwrap();
        assert_eq!(st.recents().unwrap()[0].host.icon, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn banco_v1_ganha_coluna_icon() {
        let dir = tmp("v1");
        {
            let c = Connection::open(dir.join(DB_FILE)).unwrap();
            c.execute_batch(SCHEMA_V1).unwrap();
            c.execute("INSERT INTO hosts (name, host, port, user) VALUES ('velho', 'h', 22, 'u')", []).unwrap();
            c.pragma_update(None, "user_version", 1).unwrap();
        }
        let st = Store::open(&dir).unwrap();
        let list = st.list_hosts().unwrap();
        assert_eq!(list[0].name, "velho");
        assert_eq!(list[0].icon, None);
        let mut v = list[0].clone();
        v.icon = Some("g:cloud".into());
        st.upsert_hosts(&[v]).unwrap();
        assert_eq!(st.list_hosts().unwrap()[0].icon.as_deref(), Some("g:cloud"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn protocolo_e_gravado_nos_servidores_e_recentes() {
        let dir = tmp("protocolo");
        let st = Store::open(&dir).unwrap();
        let mut a = h("a", 21);
        a.protocol = Some("FTPS".into());
        let mut b = h("b", 22);
        b.protocol = Some("ssh".into()); // SSH e o padrao: grava como None
        st.upsert_hosts(&[a, b]).unwrap();
        let list = st.list_hosts().unwrap();
        assert_eq!(list[0].protocol.as_deref(), Some("ftps"));
        assert_eq!(list[1].protocol, None);
        st.add_recent(&list[0], 1).unwrap();
        assert_eq!(st.recents().unwrap()[0].host.protocol.as_deref(), Some("ftps"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn impressao_digital_nao_e_substituida() {
        let dir = tmp("known");
        let st = Store::open(&dir).unwrap();
        st.remember_fingerprint("srv:22", "SHA256:aaa").unwrap();
        st.remember_fingerprint("srv:22", "SHA256:bbb").unwrap();
        assert_eq!(st.known_fingerprint("srv:22").unwrap().as_deref(), Some("SHA256:aaa"));
        st.forget_known_host("srv:22").unwrap();
        assert_eq!(st.known_fingerprint("srv:22").unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recentes_e_preferencias() {
        let dir = tmp("ui");
        let st = Store::open(&dir).unwrap();
        st.add_recent(&h("a", 22), 100).unwrap();
        st.add_recent(&h("b", 22), 200).unwrap();
        st.add_recent(&h("a", 22), 300).unwrap();
        let r = st.recents().unwrap();
        assert_eq!(r.iter().map(|x| x.host.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(r[0].ts, 300);
        st.set_pref("theme", Some("dracula")).unwrap();
        st.set_pref("theme", Some("claro")).unwrap();
        assert_eq!(st.prefs().unwrap().get("theme").map(String::as_str), Some("claro"));
        st.set_pref("theme", None).unwrap();
        assert!(st.prefs().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
