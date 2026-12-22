# Publicar uma versão com atualização automática

O app só instala uma atualização cuja assinatura confere com a chave pública gravada nele.

## Uma vez só: criar a chave

```powershell
cargo tauri signer generate -w "$HOME\.tauri\acessh.key"
```

- Defina uma senha quando for pedida.
- **Guarde a chave privada e a senha fora do repositório, com cópia de segurança.** Se forem perdidas, quem já instalou o app não recebe mais atualizações. Se vazarem, outra pessoa consegue assinar um instalador falso.
- Copie o conteúdo de `acessh.key.pub` para `plugins.updater.pubkey` em `src-tauri/tauri.conf.json`.

Enquanto `pubkey` estiver vazio, o menu **Ajuda → Verificar atualizações** informa que o recurso não está configurado.

## A cada versão

1. Suba a versão em `Cargo.toml`, `src-tauri/tauri.conf.json` e `ui/package.json`.
2. Gere o instalador assinado:

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content "$HOME\.tauri\acessh.key" -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = Read-Host "Senha da chave"
cargo tauri build --config src-tauri/tauri.release.conf.json
./scripts/latest-json.ps1 -Notes "O que mudou"
```

3. Crie no GitHub a release `vX.Y.Z` e anexe, de `target/release/bundle/nsis/`, o instalador, o `.sig` e o `latest.json`.

O app consulta `releases/latest/download/latest.json`. Com o repositório **privado** esse endereço não responde; a atualização só passa a funcionar quando o repositório (ou as releases) for público.

A assinatura do atualizador não é um certificado de assinatura de código: o Windows SmartScreen continua podendo avisar na primeira instalação.
