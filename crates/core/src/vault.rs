//! Cofre com senha mestra: o banco inteiro cifrado em disco.
//!
//! Arquivo `acessh.vault`: `ACEVLT01` | custo de memoria, iteracoes e paralelismo do
//! Argon2id (3 x u32) | sal (16) | nonce (12) | banco SQLite cifrado com AES-256-GCM.
//! O cabecalho entra como dado autenticado: mexer nele tambem invalida o arquivo.

use std::io::Write;
use std::path::Path;

use argon2::{Algorithm, Argon2, Params, Version};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};

pub const VAULT_FILE: &str = "acessh.vault";
pub const MIN_PASSWORD: usize = 8;

const MAGIC: &[u8; 8] = b"ACEVLT01";
const SALT_LEN: usize = 16;
const HEADER_LEN: usize = 8 + 3 * 4 + SALT_LEN;

/// Custo do Argon2id para cofres novos: 64 MiB, 3 passadas (menor nos testes).
const M_COST: u32 = if cfg!(test) { 64 } else { 64 * 1024 };
const T_COST: u32 = if cfg!(test) { 1 } else { 3 };

/// Chave derivada da senha, junto com o que e preciso para deriva-la de novo.
pub struct VaultKey {
    header: [u8; HEADER_LEN],
    key: [u8; 32],
}

impl VaultKey {
    /// Chave nova (sal aleatorio).
    pub fn create(password: &str) -> Result<Self, String> {
        if password.chars().count() < MIN_PASSWORD {
            return Err(format!("a senha mestra precisa de pelo menos {MIN_PASSWORD} caracteres"));
        }
        let mut header = [0u8; HEADER_LEN];
        header[..8].copy_from_slice(MAGIC);
        header[8..12].copy_from_slice(&M_COST.to_le_bytes());
        header[12..16].copy_from_slice(&T_COST.to_le_bytes());
        header[16..20].copy_from_slice(&1u32.to_le_bytes());
        random(&mut header[20..])?;
        Self::derive(password, header)
    }

    fn derive(password: &str, header: [u8; HEADER_LEN]) -> Result<Self, String> {
        let word = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().expect("4 bytes"));
        let (m, t, p) = (word(8), word(12), word(16));
        // Um arquivo adulterado nao pode pedir memoria ou tempo sem limite.
        if m > 1 << 20 || t > 16 || p > 16 {
            return Err("o cofre está corrompido (parâmetros fora do limite)".into());
        }
        let params = Params::new(m, t, p, Some(32)).map_err(|e| format!("cofre: {e}"))?;
        let mut key = [0u8; 32];
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(password.as_bytes(), &header[20..], &mut key)
            .map_err(|e| format!("cofre: {e}"))?;
        Ok(Self { header, key })
    }

    /// Confere se `password` e a senha desta chave.
    pub fn matches(&self, password: &str) -> Result<bool, String> {
        Ok(Self::derive(password, self.header)?.key == self.key)
    }

    fn aead(&self) -> LessSafeKey {
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &self.key).expect("chave de 32 bytes"))
    }

    /// Grava `data` cifrado, trocando o arquivo de uma vez (temporario + rename).
    pub fn write(&self, path: &Path, data: &[u8]) -> Result<(), String> {
        let mut nonce = [0u8; NONCE_LEN];
        random(&mut nonce)?; // um nonce novo a cada gravacao
        let mut body = data.to_vec();
        self.aead()
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(self.header), &mut body)
            .map_err(|_| "falha ao cifrar o cofre".to_string())?;
        let tmp = path.with_extension("vault.tmp");
        let io = |e: std::io::Error| format!("não foi possível gravar o cofre: {e}");
        let mut file = std::fs::File::create(&tmp).map_err(io)?;
        file.write_all(&self.header).and_then(|_| file.write_all(&nonce)).and_then(|_| file.write_all(&body)).map_err(io)?;
        file.sync_all().map_err(io)?;
        drop(file);
        std::fs::rename(&tmp, path).map_err(io)
    }
}

/// Abre o cofre. Senha errada e arquivo alterado dao o mesmo erro (nao ha como distinguir).
pub fn read(path: &Path, password: &str) -> Result<(VaultKey, Vec<u8>), String> {
    let raw = std::fs::read(path).map_err(|e| format!("não foi possível ler o cofre: {e}"))?;
    if raw.len() < HEADER_LEN + NONCE_LEN || &raw[..8] != MAGIC {
        return Err("o arquivo do cofre está corrompido".into());
    }
    let header: [u8; HEADER_LEN] = raw[..HEADER_LEN].try_into().expect("tamanho conferido");
    let nonce: [u8; NONCE_LEN] = raw[HEADER_LEN..HEADER_LEN + NONCE_LEN].try_into().expect("tamanho conferido");
    let key = VaultKey::derive(password, header)?;
    let mut body = raw[HEADER_LEN + NONCE_LEN..].to_vec();
    let len = key
        .aead()
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(header), &mut body)
        .map_err(|_| "senha mestra incorreta (ou o cofre foi alterado)".to_string())?
        .len();
    body.truncate(len);
    Ok((key, body))
}

fn random(buf: &mut [u8]) -> Result<(), String> {
    SystemRandom::new().fill(buf).map_err(|_| "o sistema não forneceu números aleatórios".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cifra_recusa_senha_errada_e_adulteracao() {
        let path = std::env::temp_dir().join(format!("acessh-vault-{}.vault", std::process::id()));
        let key = VaultKey::create("senha-de-teste").unwrap();
        key.write(&path, b"conteudo secreto").unwrap();

        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(7).any(|w| w == b"secreto"));
        assert_eq!(read(&path, "senha-de-teste").unwrap().1, b"conteudo secreto");
        assert!(read(&path, "outra-senha").is_err());
        for i in [9, 25, raw.len() - 1] {
            let mut bad = raw.clone();
            bad[i] ^= 1;
            std::fs::write(&path, &bad).unwrap();
            assert!(read(&path, "senha-de-teste").is_err(), "byte {i}");
        }
        assert!(VaultKey::create("curta").is_err());
        let _ = std::fs::remove_file(&path);
    }
}
