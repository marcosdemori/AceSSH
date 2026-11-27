//! Registro de sessao em arquivo: grava a saida do terminal como texto legivel
//! (sem as sequencias de escape ANSI de cores e cursor).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
enum St {
    Normal,
    Esc,
    /// ESC seguido de um caractere intermediario (ex.: `ESC ( B`): consome mais um.
    EscInter,
    Csi,
    Osc,
    OscEsc,
}

pub struct LogSink {
    file: File,
    st: St,
}

impl LogSink {
    /// Abre `path` para acrescentar (cria se nao existir) e escreve um cabecalho.
    pub fn open(path: &Path, header: &str) -> std::io::Result<Self> {
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(file, "\n===== {header} =====")?;
        Ok(Self { file, st: St::Normal })
    }

    /// Filtra `bytes` (estado da sequencia de escape persiste entre chamadas) e grava.
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut out = Vec::with_capacity(bytes.len());
        for &b in bytes {
            self.st = match self.st {
                St::Normal => match b {
                    0x1b => St::Esc,
                    b'\r' | 0x07 | 0x08 => St::Normal,
                    _ => {
                        out.push(b);
                        St::Normal
                    }
                },
                St::Esc => match b {
                    b'[' => St::Csi,
                    b']' => St::Osc,
                    b'(' | b')' | b'#' | b'%' | b'*' | b'+' | b'-' | b'.' | b'/' => St::EscInter,
                    _ => St::Normal,
                },
                St::EscInter => St::Normal,
                St::Csi => {
                    if (0x40..=0x7e).contains(&b) { St::Normal } else { St::Csi }
                }
                St::Osc => match b {
                    0x07 => St::Normal,
                    0x1b => St::OscEsc,
                    _ => St::Osc,
                },
                St::OscEsc => St::Normal,
            };
        }
        let _ = self.file.write_all(&out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&[u8]]) -> String {
        let path = std::env::temp_dir().join(format!("acessh-log-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut s = LogSink::open(&path, "t").unwrap();
        for c in chunks {
            s.feed(c);
        }
        drop(s);
        let t = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        t.split_once("=====\n").unwrap().1.to_string()
    }

    #[test]
    fn remove_cores_e_titulos_mesmo_entre_blocos() {
        let out = run(&[b"\x1b[32mol", b"\xc3\xa1\x1b[0m\r\n", b"\x1b]0;titulo\x07$ ls\r\n"]);
        assert_eq!(out, "ol\u{e1}\n$ ls\n");
    }
}
