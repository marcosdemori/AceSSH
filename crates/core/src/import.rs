//! Importacao de servidores de outros programas. Senhas nunca sao lidas.
//! Os formatos de terceiros foram escritos a partir de como os programas os gravam,
//! sem especificacao oficial: campos desconhecidos sao ignorados.

use std::collections::{BTreeMap, HashMap, HashSet};

use russh::keys::HashAlg;

use crate::hosts::{self, ImportResult, SavedHost};

/// O que foi encontrado num arquivo.
#[derive(Debug, Default)]
pub struct Imported {
    /// Nome do formato reconhecido (vai para a mensagem da interface).
    pub format: &'static str,
    pub hosts: Vec<SavedHost>,
    /// Impressoes digitais `("host:porta", "SHA256:...")` vindas de um `known_hosts`.
    pub fingerprints: Vec<(String, String)>,
    pub skipped: usize,
}

/// Reconhece o formato pelo conteudo e le o arquivo.
pub fn parse(text: &str) -> Result<Imported, String> {
    let text = text.trim_start_matches('\u{feff}');
    let start = text.trim_start();
    let mut out = if let Ok(list) = serde_json::from_str::<Vec<SavedHost>>(text) {
        Imported { format: "JSON do AceSSH", hosts: list, ..Default::default() }
    } else if start.starts_with('<') {
        parse_xml(text)?
    } else if text.contains("\\SimonTatham\\PuTTY\\Sessions\\") {
        from_result("PuTTY", parse_putty(text))
    } else if is_known_hosts(text) {
        parse_known_hosts(text)
    } else if let Some(csv) = parse_csv(text) {
        csv
    } else {
        let moba = hosts::parse_mobaxterm(text);
        if moba.hosts.is_empty() {
            from_result("~/.ssh/config", hosts::parse_ssh_config(text))
        } else {
            from_result("MobaXterm", moba)
        }
    };
    // O JSON do proprio AceSSH e um backup: os nomes ja sao unicos.
    if out.format != "JSON do AceSSH" {
        unique_names(&mut out.hosts);
    }
    Ok(out)
}

fn from_result(format: &'static str, r: ImportResult) -> Imported {
    Imported { format, hosts: r.hosts, skipped: r.skipped, ..Default::default() }
}

/// Sessoes de pastas diferentes podem ter o mesmo nome; a lista usa o nome como chave.
/// Ajusta os importados para nao sobrescrever servidores salvos: mesmo nome com outro
/// destino ganha " (2)"; o mesmo destino mantem chave, grupo, jump e icone que faltarem.
pub fn keep_existing(list: &mut [SavedHost], saved: &[SavedHost]) {
    let mut taken: HashSet<String> = list.iter().map(|h| h.name.clone()).collect();
    let mut renamed: HashMap<String, String> = HashMap::new();
    for h in list.iter_mut() {
        let base = h.name.clone();
        let mut n = 1;
        while let Some(old) = saved.iter().find(|s| s.name == h.name) {
            if (&old.host, old.port, &old.user, &old.protocol) == (&h.host, h.port, &h.user, &h.protocol) {
                h.key_path = h.key_path.take().or_else(|| old.key_path.clone());
                h.group = h.group.take().or_else(|| old.group.clone());
                h.jump = h.jump.take().or_else(|| old.jump.clone());
                h.icon = h.icon.take().or_else(|| old.icon.clone());
                break;
            }
            loop {
                n += 1;
                h.name = format!("{base} ({n})");
                if !taken.contains(&h.name) {
                    break;
                }
            }
            taken.insert(h.name.clone());
        }
        if h.name != base {
            renamed.insert(base, h.name.clone());
        }
    }
    // Quem usava um renomeado como servidor intermediario continua apontando para ele.
    for h in list {
        if let Some(new) = h.jump.as_ref().and_then(|j| renamed.get(j)) {
            h.jump = Some(new.clone());
        }
    }
}

fn unique_names(list: &mut [SavedHost]) {
    let mut seen: HashMap<String, u32> = HashMap::new();
    for h in list {
        let n = seen.entry(h.name.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            h.name = format!("{} ({n})", h.name);
        }
    }
}

fn saved(name: &str, host: &str, port: u16, user: &str) -> SavedHost {
    SavedHost {
        name: if name.trim().is_empty() { host.trim().into() } else { name.trim().into() },
        host: host.trim().into(),
        port,
        user: user.trim().into(),
        key_path: None,
        group: None,
        jump: None,
        icon: None,
        protocol: None,
    }
}

fn some(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

// ---------- PuTTY (exportacao do Registro, .reg) ----------

/// `%20` e afins nos nomes de sessao do PuTTY.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| b.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_putty(text: &str) -> ImportResult {
    let mut sessions: Vec<(String, HashMap<String, String>)> = Vec::new();
    let mut current = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            current = false;
            if let Some((_, name)) = line.trim_end_matches(']').split_once("\\SimonTatham\\PuTTY\\Sessions\\") {
                sessions.push((percent_decode(name), HashMap::new()));
                current = true;
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        if !current {
            continue;
        }
        let value = if let Some(hex) = value.strip_prefix("dword:") {
            u32::from_str_radix(hex, 16).map(|n| n.to_string()).unwrap_or_default()
        } else {
            value.trim_matches('"').replace("\\\\", "\\").replace("\\\"", "\"")
        };
        if let Some((_, map)) = sessions.last_mut() {
            map.insert(key.trim_matches('"').to_string(), value);
        }
    }
    let mut out = ImportResult::default();
    for (name, map) in sessions {
        let get = |k: &str| map.get(k).map(String::as_str).unwrap_or("").trim();
        let protocol = get("Protocol");
        let mut host = get("HostName");
        // A sessao de modelo nao tem endereco.
        if host.is_empty() || !(protocol.is_empty() || protocol.eq_ignore_ascii_case("ssh")) {
            if name != "Default Settings" {
                out.skipped += 1;
            }
            continue;
        }
        let mut user = get("UserName");
        if let Some((u, h)) = host.rsplit_once('@') {
            if user.is_empty() {
                user = u;
            }
            host = h;
        }
        let mut h = saved(&name, host, get("PortNumber").parse().unwrap_or(22), user);
        h.key_path = some(get("PublicKeyFile"));
        out.hosts.push(h);
    }
    out
}

// ---------- XML: mRemoteNG, SuperPuTTY e SecureCRT ----------

fn parse_xml(text: &str) -> Result<Imported, String> {
    let doc = roxmltree::Document::parse(text).map_err(|e| format!("arquivo XML inválido: {e}"))?;
    let root = doc.root_element();
    match root.tag_name().name() {
        "Connections" => mremoteng(root),
        "ArrayOfSessionData" => Ok(superputty(root)),
        "VanDyke" => Ok(securecrt(root)),
        other => Err(format!("formato XML não reconhecido (elemento <{other}>)")),
    }
}

fn mremoteng(root: roxmltree::Node) -> Result<Imported, String> {
    if root.attribute("FullFileEncryption").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        return Err("o arquivo do mRemoteNG está totalmente criptografado; desative a criptografia \
                    completa e exporte de novo"
            .into());
    }
    let mut out = Imported { format: "mRemoteNG", ..Default::default() };
    for node in root.descendants().filter(|n| n.has_tag_name("Node")) {
        if node.attribute("Type") != Some("Connection") {
            continue;
        }
        let host = node.attribute("Hostname").unwrap_or("").trim();
        let ssh = node.attribute("Protocol").is_some_and(|p| p.starts_with("SSH"));
        if !ssh || host.is_empty() {
            out.skipped += 1;
            continue;
        }
        let port = node.attribute("Port").and_then(|p| p.parse().ok()).unwrap_or(22);
        let mut h = saved(node.attribute("Name").unwrap_or(""), host, port, node.attribute("Username").unwrap_or(""));
        let mut folders: Vec<&str> = node
            .ancestors()
            .skip(1)
            .filter(|a| a.attribute("Type") == Some("Container"))
            .filter_map(|a| a.attribute("Name"))
            .collect();
        folders.reverse();
        h.group = some(&folders.join(" / "));
        out.hosts.push(h);
    }
    Ok(out)
}

fn superputty(root: roxmltree::Node) -> Imported {
    let mut out = Imported { format: "SuperPuTTY", ..Default::default() };
    for node in root.children().filter(|n| n.has_tag_name("SessionData")) {
        let attr = |k: &str| node.attribute(k).unwrap_or("").trim();
        let proto = attr("Proto");
        if attr("Host").is_empty() || !(proto.is_empty() || proto.eq_ignore_ascii_case("SSH")) {
            out.skipped += 1;
            continue;
        }
        let mut h = saved(attr("SessionName"), attr("Host"), attr("Port").parse().unwrap_or(22), attr("Username"));
        // SessionId = "pasta/subpasta/nome".
        if let Some((folders, _)) = attr("SessionId").rsplit_once('/') {
            h.group = some(&folders.replace('/', " / "));
        }
        out.hosts.push(h);
    }
    out
}

fn securecrt(root: roxmltree::Node) -> Imported {
    let mut out = Imported { format: "SecureCRT", ..Default::default() };
    let sessions = root
        .children()
        .find(|n| n.has_tag_name("key") && n.attribute("name") == Some("Sessions"));
    if let Some(sessions) = sessions {
        securecrt_folder(sessions, &mut Vec::new(), &mut out);
    }
    out
}

fn securecrt_folder<'a>(node: roxmltree::Node<'a, '_>, path: &mut Vec<&'a str>, out: &mut Imported) {
    for key in node.children().filter(|n| n.has_tag_name("key")) {
        let name = key.attribute("name").unwrap_or("");
        let value = |wanted: &str| {
            key.children()
                .find(|c| c.attribute("name") == Some(wanted))
                .and_then(|c| c.text())
                .unwrap_or("")
                .trim()
        };
        let host = value("Hostname");
        let protocol = value("Protocol Name");
        if host.is_empty() && protocol.is_empty() {
            path.push(name);
            securecrt_folder(key, path, out);
            path.pop();
            continue;
        }
        if name == "Default" {
            continue;
        }
        if host.is_empty() || !protocol.starts_with("SSH") {
            out.skipped += 1;
            continue;
        }
        let port = value("[SSH2] Port").parse().unwrap_or(22);
        let mut h = saved(name, host, port, value("Username"));
        h.group = some(&path.join(" / "));
        out.hosts.push(h);
    }
}

// ---------- CSV ----------

/// Uma linha em campos (aspas duplas como no RFC 4180; sem quebra de linha no campo).
fn csv_fields(line: &str, sep: char) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        let cur = fields.last_mut().expect("sempre ha um campo");
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if cur.is_empty() => quoted = true,
            c if c == sep && !quoted => fields.push(String::new()),
            c => cur.push(c),
        }
    }
    fields
}

/// CSV com cabecalho; precisa ao menos de uma coluna de endereco (`host`).
fn parse_csv(text: &str) -> Option<Imported> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = lines.next()?;
    let sep = if header.contains(';') { ';' } else { ',' };
    let columns: Vec<String> = csv_fields(header, sep).iter().map(|c| c.trim().to_lowercase()).collect();
    let col = |names: &[&str]| columns.iter().position(|c| names.contains(&c.as_str()));
    let host = col(&["host", "hostname", "address", "ip", "servidor", "endereco", "endereço"])?;
    let name = col(&["name", "nome", "label", "session"]);
    let port = col(&["port", "porta"]);
    let user = col(&["user", "username", "usuario", "usuário", "login"]);
    let group = col(&["group", "grupo", "folder", "pasta"]);
    let protocol = col(&["protocol", "protocolo"]);
    let key = col(&["key_path", "key", "chave", "identityfile"]);

    let mut out = Imported { format: "CSV", ..Default::default() };
    for line in lines {
        let f = csv_fields(line, sep);
        let get = |i: Option<usize>| i.and_then(|i| f.get(i)).map(|s| s.trim()).unwrap_or("");
        let address = get(Some(host));
        let proto = get(protocol).to_lowercase();
        if address.is_empty() || !matches!(proto.as_str(), "" | "ssh" | "sftp" | "ftp" | "ftps") {
            out.skipped += 1;
            continue;
        }
        let protocol = hosts::sanitize_protocol(Some(proto.clone()));
        let default_port = if protocol.is_some() { 21 } else { 22 };
        let mut h = saved(get(name), address, get(port).parse().unwrap_or(default_port), get(user));
        h.group = some(get(group));
        h.key_path = some(get(key));
        h.protocol = protocol;
        out.hosts.push(h);
    }
    Some(out)
}

// ---------- known_hosts do OpenSSH ----------

fn known_hosts_fields(line: &str) -> Option<(Option<&str>, &str, &str, &str)> {
    let mut parts = line.split_whitespace();
    let mut first = parts.next()?;
    let marker = first.starts_with('@').then_some(first);
    if marker.is_some() {
        first = parts.next()?;
    }
    let kind = parts.next()?;
    let key = parts.next()?;
    let known = kind.starts_with("ssh-") || kind.starts_with("ecdsa-sha2-") || kind.starts_with("sk-");
    (known && key.starts_with("AAAA")).then_some((marker, first, kind, key))
}

fn is_known_hosts(text: &str) -> bool {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).peekable();
    lines.peek().is_some() && lines.all(|l| known_hosts_fields(l).is_some())
}

/// So entram chaves Ed25519, que o cliente SSH prefere na negociacao. Gravar a chave
/// RSA/ECDSA de um servidor que tambem tem Ed25519 faria a conexao seguinte acusar
/// "a chave mudou" sem ter mudado. Os demais continuam pedindo confirmacao normal.
fn parse_known_hosts(text: &str) -> Imported {
    let mut found = BTreeMap::new();
    let mut skipped = 0;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some((marker, patterns, kind, key)) = known_hosts_fields(line) else { continue };
        let public = (marker.is_none() && kind == "ssh-ed25519")
            .then(|| russh::keys::parse_public_key_base64(key).ok())
            .flatten();
        let Some(public) = public else {
            skipped += 1;
            continue;
        };
        let fingerprint = public.fingerprint(HashAlg::Sha256).to_string();
        for pattern in patterns.split(',') {
            // Nomes em hash (`|1|...`) e curingas nao dizem qual e o servidor.
            if pattern.starts_with('|') || pattern.contains(['*', '?', '!']) {
                skipped += 1;
                continue;
            }
            let id = match pattern.strip_prefix('[').and_then(|p| p.split_once("]:")) {
                Some((host, port)) => format!("{host}:{port}"),
                None => format!("{pattern}:22"),
            };
            found.entry(id).or_insert_with(|| fingerprint.clone());
        }
    }
    Imported { format: "known_hosts", fingerprints: found.into_iter().collect(), skipped, ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(h: &SavedHost) -> (&str, &str, u16, &str, Option<&str>) {
        (&h.name, &h.host, h.port, &h.user, h.group.as_deref())
    }

    #[test]
    fn putty_reg() {
        let reg = "Windows Registry Editor Version 5.00\r\n\r\n\
            [HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\Default%20Settings]\r\n\
            \"HostName\"=\"\"\r\n\r\n\
            [HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\Web%20Loja]\r\n\
            \"HostName\"=\"deploy@web.exemplo.test\"\r\n\
            \"PortNumber\"=dword:00000936\r\n\
            \"Protocol\"=\"ssh\"\r\n\
            \"PublicKeyFile\"=\"C:\\\\chaves\\\\web.ppk\"\r\n\r\n\
            [HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\serial]\r\n\
            \"HostName\"=\"com1\"\r\n\"Protocol\"=\"serial\"\r\n";
        let r = parse(reg).unwrap();
        assert_eq!((r.format, r.skipped, r.hosts.len()), ("PuTTY", 1, 1));
        assert_eq!(summary(&r.hosts[0]), ("Web Loja", "web.exemplo.test", 2358, "deploy", None));
        assert_eq!(r.hosts[0].key_path.as_deref(), Some("C:\\chaves\\web.ppk"));
    }

    #[test]
    fn mremoteng_xml() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
            <mrng:Connections xmlns:mrng="http://mremoteng.org" Name="Connections" FullFileEncryption="false">
              <Node Name="Clientes" Type="Container"><Node Name="Norte" Type="Container">
                <Node Name="app" Type="Connection" Protocol="SSH2" Hostname="app.exemplo.test" Port="22" Username="ana" Password="nao-lida"/>
              </Node></Node>
              <Node Name="area" Type="Connection" Protocol="RDP" Hostname="win.exemplo.test" Port="3389"/>
            </mrng:Connections>"#;
        let r = parse(xml).unwrap();
        assert_eq!((r.format, r.skipped, r.hosts.len()), ("mRemoteNG", 1, 1));
        assert_eq!(summary(&r.hosts[0]), ("app", "app.exemplo.test", 22, "ana", Some("Clientes / Norte")));
        let locked = r#"<Connections FullFileEncryption="true">abc</Connections>"#;
        assert!(parse(locked).unwrap_err().contains("criptografado"));
    }

    #[test]
    fn superputty_xml() {
        let xml = r#"<ArrayOfSessionData>
              <SessionData SessionId="Prod/db" SessionName="db" Host="db.exemplo.test" Port="2222" Proto="SSH" Username="root"/>
              <SessionData SessionId="db" SessionName="db" Host="outro.exemplo.test" Port="22" Proto="SSH" Username="x"/>
              <SessionData SessionId="t" SessionName="t" Host="velho.exemplo.test" Port="23" Proto="Telnet"/>
            </ArrayOfSessionData>"#;
        let r = parse(xml).unwrap();
        assert_eq!((r.format, r.skipped, r.hosts.len()), ("SuperPuTTY", 1, 2));
        assert_eq!(summary(&r.hosts[0]), ("db", "db.exemplo.test", 2222, "root", Some("Prod")));
        assert_eq!(r.hosts[1].name, "db (2)"); // nomes repetidos nao se sobrescrevem
    }

    #[test]
    fn securecrt_xml() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
            <VanDyke version="3.0"><key name="Sessions">
              <key name="Default"><string name="Hostname"/><string name="Protocol Name">SSH2</string></key>
              <key name="Filial"><key name="gw">
                <string name="Hostname">gw.exemplo.test</string>
                <string name="Username">op</string>
                <dword name="[SSH2] Port">2022</dword>
                <string name="Protocol Name">SSH2</string>
              </key></key>
              <key name="com"><string name="Hostname">x</string><string name="Protocol Name">Serial</string></key>
            </key></VanDyke>"#;
        let r = parse(xml).unwrap();
        assert_eq!((r.format, r.skipped, r.hosts.len()), ("SecureCRT", 1, 1));
        assert_eq!(summary(&r.hosts[0]), ("gw", "gw.exemplo.test", 2022, "op", Some("Filial")));
        assert!(parse("<outra/>").is_err());
    }

    #[test]
    fn csv_com_cabecalho() {
        let csv = "Nome;Host;Porta;Usuario;Grupo;Protocolo\n\
                   \"Loja; matriz\";loja.exemplo.test;;ana;Lojas;\n\
                   arq;ftp.exemplo.test;;bia;;ftps\n\
                   x;r.exemplo.test;3389;c;;rdp\n";
        let r = parse(csv).unwrap();
        assert_eq!((r.format, r.skipped, r.hosts.len()), ("CSV", 1, 2));
        assert_eq!(summary(&r.hosts[0]), ("Loja; matriz", "loja.exemplo.test", 22, "ana", Some("Lojas")));
        assert_eq!((r.hosts[1].port, r.hosts[1].protocol.as_deref()), (21, Some("ftps")));
    }

    #[test]
    fn known_hosts_so_ed25519() {
        // Chave publica de exemplo (32 bytes zero), sem par privado conhecido.
        let ed = "AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let text = format!(
            "a.exemplo.test,10.0.0.9 ssh-ed25519 {ed}\n\
             [b.exemplo.test]:2222 ssh-ed25519 {ed}\n\
             |1|c2Fs|aGFzaA== ssh-ed25519 {ed}\n\
             c.exemplo.test ssh-rsa AAAAB3NzaC1yc2E=\n\
             @revoked d.exemplo.test ssh-ed25519 {ed}\n"
        );
        let r = parse(&text).unwrap();
        assert_eq!((r.format, r.skipped, r.hosts.len()), ("known_hosts", 3, 0));
        let ids: Vec<&str> = r.fingerprints.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(ids, ["10.0.0.9:22", "a.exemplo.test:22", "b.exemplo.test:2222"]);
        assert!(r.fingerprints[0].1.starts_with("SHA256:"));
    }

    #[test]
    fn formatos_antigos_continuam_reconhecidos() {
        let ssh = "Host web\n  HostName 10.0.0.1\n  User ana\n";
        assert_eq!(parse(ssh).unwrap().format, "~/.ssh/config");
        let moba = "srv = #109#0%h.exemplo.test%22%u%%-1%0%\n";
        assert_eq!(parse(moba).unwrap().format, "MobaXterm");
        assert_eq!(parse("[]").unwrap().format, "JSON do AceSSH");
    }

    #[test]
    fn importar_nao_sobrescreve_servidor_diferente() {
        let h = |name: &str, host: &str, jump: Option<&str>| SavedHost {
            name: name.into(),
            host: host.into(),
            port: 22,
            user: "u".into(),
            key_path: None,
            group: None,
            jump: jump.map(Into::into),
            icon: None,
            protocol: None,
        };
        let mut saved = vec![h("web", "a", None), h("db", "b", None)];
        saved[1].group = Some("Prod".into());
        let mut new = vec![h("web", "outro", None), h("db", "b", None), h("app", "c", Some("web"))];
        keep_existing(&mut new, &saved);
        assert_eq!(new[0].name, "web (2)");
        assert_eq!(new[1].group.as_deref(), Some("Prod"));
        assert_eq!(new[2].jump.as_deref(), Some("web (2)"));
    }
}
