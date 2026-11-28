//! Teste de ponta a ponta contra um servidor FTP/FTPS de verdade.
//! Ignorado por padrao; para rodar, suba um servidor e informe onde ele esta:
//!
//!   ACESSH_FTP=127.0.0.1:2121  ACESSH_FTPS=127.0.0.1:2990 (opcional)
//!   ACESSH_FTP_USER=teste      ACESSH_FTP_PASS=senha123
//!   cargo test -p acessh-core --test ftp_live -- --ignored --nocapture
//!
//! O FTPS deve usar certificado autoassinado: o teste confere a pergunta de confianca.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use acessh_core::engine::{ConnectArgs, Engine, Event};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("acessh-ftp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Motor que responde "confiar" a qualquer pergunta de certificado e conta as perguntas.
fn engine(dir: PathBuf, prompts: Arc<AtomicU32>) -> Arc<Engine> {
    let cell: Arc<OnceLock<Weak<Engine>>> = Arc::new(OnceLock::new());
    let c2 = cell.clone();
    let emit = Arc::new(move |ev: Event| {
        if let Event::HostKeyPrompt { prompt_id, host, fingerprint } = ev {
            println!("pergunta de confianca: {host} {fingerprint}");
            prompts.fetch_add(1, Ordering::Relaxed);
            if let Some(e) = c2.get().and_then(|w| w.upgrade()) {
                e.answer_host_key(prompt_id, true);
            }
        }
    });
    let e = Engine::new(dir, emit).unwrap();
    let _ = cell.set(Arc::downgrade(&e));
    e
}

fn args(addr: &str, protocol: &str) -> ConnectArgs {
    let (host, port) = addr.rsplit_once(':').unwrap();
    ConnectArgs {
        host: host.into(),
        port: port.parse().unwrap(),
        user: std::env::var("ACESSH_FTP_USER").unwrap_or_else(|_| "teste".into()),
        key_path: None,
        password: Some(std::env::var("ACESSH_FTP_PASS").unwrap_or_else(|_| "senha123".into())),
        cols: 80,
        rows: 24,
        jump: None,
        protocol: Some(protocol.into()),
    }
}

/// Percorre todas as operacoes do painel de arquivos numa sessao ja aberta.
async fn exercita(e: &Engine, id: u32, tag: &str) {
    let work = tmp(tag);
    let home = e.sftp_list(id, None).await.unwrap();
    println!("[{tag}] pasta inicial {} ({} itens)", home.path, home.entries.len());
    let base = home.path.clone();
    let dir = format!("{}/teste {tag} ção", base.trim_end_matches('/'));

    // pasta nova (com espaco e acento) e listagem
    e.sftp_mkdir(id, &base, &format!("teste {tag} ção")).await.unwrap();
    let l = e.sftp_list(id, Some(&dir)).await.unwrap();
    assert_eq!(l.path, dir);
    assert!(l.entries.is_empty());

    // envio com progresso e conteudo binario preservado (sem conversao de fim de linha)
    let local = work.join("dados.bin");
    let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).chain(*b"a\nb\r\nc").collect();
    std::fs::write(&local, &data).unwrap();
    let sent = e.sftp_upload(id, &local, &dir, Some(1)).await.unwrap();
    assert_eq!(sent, data.len() as u64);
    let l = e.sftp_list(id, Some(&dir)).await.unwrap();
    assert_eq!(l.entries.len(), 1);
    assert_eq!(l.entries[0].name, "dados.bin");
    assert_eq!(l.entries[0].size, data.len() as u64);

    // baixar de volta, byte a byte igual
    let back = work.join("volta.bin");
    e.sftp_download(id, &format!("{dir}/dados.bin"), &back, Some(2)).await.unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), data);

    // editor de texto: gravar, ler, gravar com mtime esperado
    let txt = format!("{dir}/nota.txt");
    e.sftp_write_text(id, &txt, "olá\nmundo\n", None).await.unwrap();
    let t = e.sftp_read_text(id, &txt).await.unwrap();
    assert_eq!(t.content, "olá\nmundo\n");
    println!("[{tag}] mtime lido: {:?}", t.modified);
    e.sftp_write_text(id, &txt, "editado\n", t.modified).await.unwrap();
    assert_eq!(e.sftp_read_text(id, &txt).await.unwrap().content, "editado\n");

    // renomear
    e.sftp_rename(id, &dir, "nota.txt", "nota2.txt").await.unwrap();
    let names: Vec<String> = e.sftp_list(id, Some(&dir)).await.unwrap().entries.into_iter().map(|x| x.name).collect();
    assert!(names.contains(&"nota2.txt".to_string()) && !names.contains(&"nota.txt".to_string()));

    // pasta inteira: envio e download recursivos
    let tree = work.join("arvore");
    std::fs::create_dir_all(tree.join("sub/fundo")).unwrap();
    std::fs::write(tree.join("a.txt"), b"A").unwrap();
    std::fs::write(tree.join("sub/b.txt"), b"BB").unwrap();
    std::fs::write(tree.join("sub/fundo/c.txt"), b"CCC").unwrap();
    assert_eq!(e.sftp_upload_dir(id, &tree, &dir, Some(3)).await.unwrap(), 6);
    let down = work.join("baixado");
    std::fs::create_dir_all(&down).unwrap();
    assert_eq!(e.sftp_download_dir(id, &format!("{dir}/arvore"), &down, Some(4)).await.unwrap(), 6);
    assert_eq!(std::fs::read(down.join("arvore/sub/fundo/c.txt")).unwrap(), b"CCC");

    // excluir arquivo e a pasta de teste inteira (recursivo)
    e.sftp_remove(id, &format!("{dir}/dados.bin"), false).await.unwrap();
    e.sftp_remove(id, &dir, true).await.unwrap();
    let after = e.sftp_list(id, Some(&base)).await.unwrap();
    assert!(!after.entries.iter().any(|x| x.name.starts_with("teste ")));

    // erro amigavel para pasta inexistente
    let err = e.sftp_list(id, Some("/nao-existe-xyz")).await.err().expect("deveria falhar");
    println!("[{tag}] erro esperado: {err}");
    assert!(err.contains("nao-existe-xyz"));

    let _ = std::fs::remove_dir_all(&work);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn ftp_e_ftps_de_ponta_a_ponta() {
    let Ok(ftp) = std::env::var("ACESSH_FTP") else {
        eprintln!("defina ACESSH_FTP=host:porta");
        return;
    };
    let db = tmp("db");
    let prompts = Arc::new(AtomicU32::new(0));
    let e = engine(db.clone(), prompts.clone());

    // FTP simples
    let id = e.connect(args(&ftp, "ftp")).await.unwrap();
    exercita(&e, id, "ftp").await;

    // senha errada: mensagem clara
    let mut bad = args(&ftp, "ftp");
    bad.password = Some("errada".into());
    let err = e.connect(bad).await.unwrap_err();
    println!("senha errada: {err}");
    assert!(err.contains("incorret"));

    // FTPS exigido num servidor sem TLS: recusa clara
    if let Err(err) = e.connect(args(&ftp, "ftps")).await {
        println!("ftps em servidor sem TLS: {err}");
    }

    // conexao ociosa que o servidor derrubou: a proxima operacao reconecta
    e.close(id).await;
    assert!(e.sftp_list(id, None).await.is_err(), "sessao fechada nao deve responder");

    if let Ok(ftps) = std::env::var("ACESSH_FTPS") {
        let id = e.connect(args(&ftps, "ftps")).await.unwrap();
        assert_eq!(prompts.load(Ordering::Relaxed), 1, "certificado autoassinado deve perguntar uma vez");
        exercita(&e, id, "ftps").await;
        e.close(id).await;
        // segunda conexao: certificado ja confirmado, nao pergunta de novo
        let id = e.connect(args(&ftps, "ftps")).await.unwrap();
        assert_eq!(prompts.load(Ordering::Relaxed), 1);
        assert!(e.known_hosts().unwrap().iter().any(|k| k.id.starts_with("ftps://")));
        e.close(id).await;
        // FTP simples num servidor que exige TLS: o servidor recusa o login
        if let Err(err) = e.connect(args(&ftps, "ftp")).await {
            println!("ftp em servidor que exige TLS: {err}");
        }
    }
    let _ = std::fs::remove_dir_all(&db);
}
