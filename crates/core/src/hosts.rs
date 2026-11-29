//! Servidores salvos e importacao de sessoes do MobaXterm.
//! Senhas NUNCA sao guardadas aqui (os servidores ficam no banco, ver `store`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedHost {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub key_path: Option<String>,
    /// Grupo (pasta) do servidor na lista; `None` = sem grupo.
    #[serde(default)]
    pub group: Option<String>,
    /// Nome de outro servidor salvo usado como intermediario (jump host).
    #[serde(default)]
    pub jump: Option<String>,
    /// Icone do servidor: `g:<nome>` (galeria da interface) ou uma imagem
    /// `data:image/png;base64,...` ja reduzida pela interface. `None` = letra do nome.
    #[serde(default)]
    pub icon: Option<String>,
    /// Protocolo: `None` = SSH; `Some("ftp")` ou `Some("ftps")` = so arquivos.
    #[serde(default)]
    pub protocol: Option<String>,
}

/// So "ftp" e "ftps" sao gravados; qualquer outra coisa (inclusive "ssh") vira `None`.
pub fn sanitize_protocol(p: Option<String>) -> Option<String> {
    let p = p?.trim().to_ascii_lowercase();
    matches!(p.as_str(), "ftp" | "ftps").then_some(p)
}

/// Tamanho maximo do icone em imagem (texto base64). A interface reduz para 64x64 PNG,
/// que fica bem abaixo disso; o limite so impede que um arquivo importado encha o banco.
pub const MAX_ICON_LEN: usize = 48 * 1024;

/// Aceita so os formatos que a interface sabe desenhar com seguranca.
/// Icone invalido vira `None` (o servidor continua salvo, com a letra do nome).
pub fn sanitize_icon(icon: Option<String>) -> Option<String> {
    let icon = icon?.trim().to_string();
    if let Some(name) = icon.strip_prefix("g:") {
        let ok = !name.is_empty() && name.len() <= 32 && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        return ok.then_some(icon);
    }
    if let Some(b64) = icon.strip_prefix("data:image/png;base64,") {
        let ok = icon.len() <= MAX_ICON_LEN
            && !b64.is_empty()
            && b64.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/' || c == b'=');
        return ok.then_some(icon);
    }
    None
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportResult {
    pub hosts: Vec<SavedHost>,
    /// Sessoes que nao sao SSH (RDP, VNC, etc.) ou que estavam incompletas.
    pub skipped: usize,
}

/// Le o texto de uma exportacao do MobaXterm (arquivo .mobaxterm / .ini).
/// Formato inferido de um exemplo real: `nome = #109#0%host%porta%usuario%...%chave%...`.
/// Nao ha especificacao oficial; campos desconhecidos sao ignorados.
pub fn parse_mobaxterm(text: &str) -> ImportResult {
    let mut out = ImportResult::default();
    // `SubRep=` guarda a pasta das sessoes seguintes (inferido do exemplo real).
    let mut group: Option<String> = None;
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.starts_with('[') {
            group = None;
            continue;
        }
        if let Some(rep) = line.strip_prefix("SubRep=") {
            let g = rep.trim().replace('\\', " / ");
            group = if g.is_empty() { None } else { Some(g) };
            continue;
        }
        let Some((name, rest)) = line.split_once(" = ") else {
            continue;
        };
        let rest = rest.trim();
        // So linhas de sessao comecam com "#<tipo>#".
        let Some(after_hash) = rest.strip_prefix('#') else {
            continue;
        };
        let Some((kind, body)) = after_hash.split_once('#') else {
            continue;
        };
        if kind != "109" {
            // Outro tipo de sessao (nao SSH).
            if kind.chars().all(|c| c.is_ascii_digit()) {
                out.skipped += 1;
            }
            continue;
        }
        let fields: Vec<&str> = body.split('%').collect();
        // fields[0] = flag, [1] = host, [2] = porta, [3] = usuario
        let host = fields.get(1).copied().unwrap_or("").trim();
        if host.is_empty() {
            out.skipped += 1;
            continue;
        }
        let port = fields
            .get(2)
            .and_then(|p| p.trim().parse::<u16>().ok())
            .unwrap_or(22);
        let user = fields.get(3).copied().unwrap_or("").trim().to_string();
        let key_path = fields
            .iter()
            .skip(4)
            .find(|f| {
                let l = f.to_ascii_lowercase();
                l.ends_with(".ppk")
                    || l.ends_with(".pem")
                    || l.ends_with(".key")
                    || f.contains('\\')
                    || f.contains('/')
            })
            .map(|f| f.to_string());

        out.hosts.push(SavedHost {
            name: name.trim().to_string(),
            host: host.to_string(),
            port,
            user,
            key_path,
            group: group.clone(),
            jump: None,
            icon: None,
            protocol: None,
        });
    }
    out
}

/// Expande `~` no inicio de um caminho (HOME / USERPROFILE).
fn expand_home(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            return format!("{}/{}", home.to_string_lossy().trim_end_matches(['/', '\\']), rest);
        }
    }
    p.to_string()
}

/// Le um arquivo `~/.ssh/config`: blocos `Host` com HostName, Port, User,
/// IdentityFile e ProxyJump (so o primeiro salto). Padroes com `*`, `?` ou `!` sao ignorados.
pub fn parse_ssh_config(text: &str) -> ImportResult {
    #[derive(Default)]
    struct Block {
        aliases: Vec<String>,
        hostname: Option<String>,
        port: Option<u16>,
        user: Option<String>,
        key: Option<String>,
        jump: Option<String>,
    }
    fn flush(b: &Block, out: &mut ImportResult) {
        for alias in &b.aliases {
            if alias.contains(['*', '?', '!']) {
                out.skipped += 1;
                continue;
            }
            let user = b
                .user
                .clone()
                .or_else(|| std::env::var("USERNAME").ok())
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_default();
            out.hosts.push(SavedHost {
                name: alias.clone(),
                host: b.hostname.clone().unwrap_or_else(|| alias.clone()),
                port: b.port.unwrap_or(22),
                user,
                key_path: b.key.clone(),
                group: None,
                jump: b.jump.clone(),
                icon: None,
                protocol: None,
            });
        }
    }
    let mut out = ImportResult::default();
    let mut cur: Option<Block> = None;
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, val) = match line.split_once(|c: char| c.is_whitespace() || c == '=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().trim_start_matches('=').trim()),
            None => continue,
        };
        let val = val.trim_matches('"');
        match key.as_str() {
            "host" => {
                if let Some(b) = cur.take() {
                    flush(&b, &mut out);
                }
                cur = Some(Block {
                    aliases: val.split_whitespace().map(str::to_string).collect(),
                    ..Default::default()
                });
            }
            "match" => {
                if let Some(b) = cur.take() {
                    flush(&b, &mut out);
                }
            }
            _ => {
                let Some(b) = cur.as_mut() else { continue };
                match key.as_str() {
                    "hostname" => b.hostname = Some(val.to_string()),
                    "port" => b.port = val.parse().ok(),
                    "user" => b.user = Some(val.to_string()),
                    "identityfile" if b.key.is_none() => b.key = Some(expand_home(val)),
                    "proxyjump" => {
                        let first = val.split(',').next().unwrap_or("").trim();
                        if !first.is_empty() && !first.eq_ignore_ascii_case("none") {
                            b.jump = Some(first.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(b) = cur.take() {
        flush(&b, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "[Bookmarks]\nSubRep=\nImgNum=42\nmeu-srv = #109#0%10.0.0.1%65002%usuario%%-1%0%%%22%%0%-1%0%D:\\chaves\\k.ppk%%0%-1%0%0%%1080%%0%0%0%%0%%%%0%-1%-1%0%%%0%#MobaFont%10%0%0%-1%15%236,236,236%30,30,30%180,180,192%0%-1%0%%xterm%-1%0%_Std_Colors_0_%80%24%0%1%-1%<none>%%0%0%-1%0%#0# #-1\nrdp-x = #91#4%10.0.0.2%3389%u%\n";

    #[test]
    fn importa_sessao_ssh_e_pula_outras() {
        let r = parse_mobaxterm(SAMPLE);
        assert_eq!(r.skipped, 1);
        assert_eq!(
            r.hosts,
            vec![SavedHost {
                name: "meu-srv".into(),
                host: "10.0.0.1".into(),
                port: 65002,
                user: "usuario".into(),
                key_path: Some("D:\\chaves\\k.ppk".into()),
                group: None,
                jump: None,
                icon: None,
                protocol: None,
            }]
        );
    }

    #[test]
    fn subrep_vira_grupo() {
        let txt = "[Bookmarks_1]\nSubRep=Clientes\\Hostinger\nImgNum=42\nsrv = #109#0%h%22%u%%-1%0%\n[Bookmarks_2]\nSubRep=\nsolto = #109#0%h2%22%u%%-1%0%\n";
        let r = parse_mobaxterm(txt);
        assert_eq!(r.hosts[0].group.as_deref(), Some("Clientes / Hostinger"));
        assert_eq!(r.hosts[1].group, None);
    }

    #[test]
    fn icone_so_aceita_formatos_conhecidos() {
        assert_eq!(sanitize_icon(Some("g:database".into())).as_deref(), Some("g:database"));
        assert_eq!(sanitize_icon(Some("data:image/png;base64,iVBORw0KGgo=".into())).as_deref(), Some("data:image/png;base64,iVBORw0KGgo="));
        assert_eq!(sanitize_icon(Some("g:<script>".into())), None);
        assert_eq!(sanitize_icon(Some("data:image/svg+xml;base64,PHN2Zz4=".into())), None);
        assert_eq!(sanitize_icon(Some("javascript:alert(1)".into())), None);
        assert_eq!(sanitize_icon(Some(format!("data:image/png;base64,{}", "A".repeat(MAX_ICON_LEN)))), None);
        assert_eq!(sanitize_icon(None), None);
    }

    #[test]
    fn importa_ssh_config_com_jump() {
        let txt = "Host *\n  ServerAliveInterval 30\n\nHost bastion\n  HostName 1.2.3.4\n  User ops\n  Port 2200\n  IdentityFile /k/id\n\nHost interno db\n  HostName 10.0.0.5\n  User app\n  ProxyJump bastion\n";
        let r = parse_ssh_config(txt);
        assert_eq!(r.skipped, 1);
        assert_eq!(r.hosts.len(), 3);
        assert_eq!(r.hosts[0].port, 2200);
        assert_eq!(r.hosts[0].key_path.as_deref(), Some("/k/id"));
        assert_eq!(r.hosts[1].jump.as_deref(), Some("bastion"));
        assert_eq!(r.hosts[2].name, "db");
    }
}
