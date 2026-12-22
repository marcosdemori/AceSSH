# Gera o latest.json que o atualizador consulta, a partir do instalador ja assinado.
# Uso (na raiz do projeto, depois do `cargo tauri build` de release):
#   ./scripts/latest-json.ps1 -Notes "O que mudou"
param([string]$Notes = "")
$ErrorActionPreference = "Stop"

$version = (Get-Content "src-tauri/tauri.conf.json" -Raw | ConvertFrom-Json).version
$installer = "AceSSH_${version}_x64-setup.exe"
$dir = "target/release/bundle/nsis"
$sig = Join-Path $dir "$installer.sig"
if (-not (Test-Path $sig)) {
    throw "Assinatura não encontrada: $sig. Gere o instalador com --config src-tauri/tauri.release.conf.json e a chave privada definida."
}

$manifest = [ordered]@{
    version   = $version
    notes     = $Notes
    pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    platforms = @{
        "windows-x86_64" = @{
            signature = (Get-Content $sig -Raw).Trim()
            url       = "https://github.com/marcosdemori/AceSSH/releases/download/v$version/$installer"
        }
    }
}
$out = Join-Path $dir "latest.json"
# Sem BOM: o leitor de JSON do atualizador não o aceita.
[IO.File]::WriteAllText((Join-Path (Get-Location) $out), ($manifest | ConvertTo-Json -Depth 5))
Write-Output "Gerado: $out"
