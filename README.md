<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/acessh-horizontal-dark.png" />
    <img src="assets/brand/acessh-horizontal-light.png" alt="AceSSH" width="520" />
  </picture>
</p>

<p align="center">
  Cliente SSH, SFTP e FTP/FTPS para desktop e navegador, escrito em Rust.<br/>
  Terminal, gerenciador de servidores e editor de arquivos remotos em um só aplicativo.
</p>

---

> **Status: versão 0.3.0 (inicial).** O código compila e as partes principais foram exercitadas,
> mas o projeto é novo e **não passou por testes amplos em servidores variados**. Veja
> [Limitações conhecidas](#limitações-conhecidas) antes de usar em produção.

## Sumário

- [Recursos](#recursos)
- [Instalação](#instalação)
- [Primeiros passos](#primeiros-passos)
- [Atalhos de teclado](#atalhos-de-teclado)
- [Modo web](#modo-web)
- [Segurança](#segurança)
- [Onde ficam seus dados](#onde-ficam-seus-dados)
- [Exportar e importar entre máquinas](#exportar-e-importar-entre-máquinas)
- [Arquitetura](#arquitetura)
- [Desenvolvimento](#desenvolvimento)
- [Limitações conhecidas](#limitações-conhecidas)
- [Roadmap](#roadmap)
- [Contribuindo](#contribuindo)
- [Licença](#licença)
- [Créditos](#créditos)

## Recursos

**Terminal**
- Sessões SSH com terminal completo (xterm.js, 256 cores) em **abas**, com divisão de tela em duas sessões.
- **Terminal local** (PowerShell, Prompt de Comando, WSL) nas mesmas abas — somente no desktop.
- Copiar e colar (`Ctrl+C` com seleção, `Ctrl+Shift+C/V`, botão direito); colar várias linhas pede confirmação.
- Busca no terminal, temas (Escuro, Claro, Dracula, Solarized, Gruvbox) e zoom da fonte.
- **Modo broadcast**: envia a digitação para todas as sessões ativas (com confirmação).
- **Registro de sessão** em arquivo de texto (sem sequências de cor), no desktop.
- **Reconexão automática** com keepalive quando a rede cai, **desconexão por inatividade** configurável (`Exibir → Inatividade`) e botão **Reconectar** (ou `Enter`) na aba encerrada.
- Botão **Início** na barra de abas para voltar à tela inicial sem fechar as sessões abertas.

**Autenticação**
- Chave privada (OpenSSH e `.ppk`), **chave protegida por senha**, senha e **ssh-agent**
  (agente do OpenSSH do Windows, Pageant ou `SSH_AUTH_SOCK`).
- **2FA / keyboard-interactive**: pergunta o código quando o servidor pede.
- **Servidor intermediário (jump host)** por servidor salvo.
- **Cofre do Windows** (opcional): guarda senhas no Gerenciador de Credenciais; nada é gravado em arquivo do app.
- Confirmação da **impressão digital** do servidor na primeira conexão e bloqueio se ela mudar.

**Servidores**
- Lista com **grupos**, busca, latência (ping) e conexão com duplo clique.
- Tela inicial com busca por nome, host, usuário ou grupo, filtros (**Todos**, **Favoritos**, **Online**, **SSH**, **FTP/FTPS**), atalho direto **SFTP** nos cards SSH e **Atividade recente** (conexões e transferências).
- Importa de **exportações do MobaXterm**, de **`~/.ssh/config`** e de um backup JSON do próprio AceSSH.
- **Snippets**: comandos salvos que você dispara com um clique.

**Arquivos (SFTP)**
- Painel integrado à sessão: listar, navegar, criar pasta, renomear, excluir (pastas com todo o conteúdo, com confirmação).
- Envio e download de arquivos e **pastas inteiras**, com **fila**, progresso, **Substituir todos** em envios múltiplos e **cancelamento**.
- Janela **Transferências** com abas (*Todos*, *Em andamento*, *Sucesso*, *Erro*), erro completo, **Pausar/Retomar fila**, **Cancelar pendentes**, **Tentar de novo** e **toasts** flutuantes com saída automática.
- **Colunas Nome, Data e Tamanho** com ordenação por clique, **filtro** por nome na pasta atual e painel redimensionável (arraste a borda; duplo clique restaura).
- **Caminhos favoritos**: a estrela (☆/★) ao lado do caminho marca a pasta atual; os favoritos aparecem como atalhos abaixo do caminho (clique para ir, **×** para remover), separados por servidor.
- Arrastar e soltar arquivos ou pastas para a aba.
- **Editor de texto remoto** (até 2 MB, UTF-8): salva de volta ao servidor e recusa sobrescrever se o arquivo mudou por fora.
- **Comparador de arquivos (Diff Local ↔ Remoto)** linha a linha (no painel de arquivos e no editor) e **Comparar pasta** atual com pasta local (no desktop) para enviar apenas itens novos ou diferentes.

**FTP e FTPS**
- Escolha o **protocolo** no cadastro do servidor: SSH, **FTPS** (FTP com TLS explícito, `AUTH TLS`) ou **FTP**.
- A aba FTP abre direto no painel de arquivos, com as mesmas funções do SFTP (fila, pastas inteiras, editor).
- Certificado FTPS fora das autoridades reconhecidas (autoassinado, CA interna): o AceSSH mostra a impressão
  digital e pergunta, como na chave SSH; se mudar depois, a conexão é recusada.
- FTP sem criptografia mostra um aviso: senha e arquivos trafegam abertos na rede.
- Modo passivo; FTPS implícito (porta 990) ainda não é suportado.

**Monitoramento**
- Painel **Monitoramento** na aba SSH e cartões **Sessão Ativa** na tela inicial (para todas as sessões SSH conectadas, com atalhos para **Terminal** e **SFTP**): CPU, memória, swap, tráfego de rede (entrada e saída), uso de disco (`/` e `/var`), carga média, tempo ligado, sistema operacional e os processos que mais usam CPU.
- Gráficos com o histórico recente, atualizados a cada 2,5 s; o botão **Pausar** suspende a coleta.
- **Sem agente**: os dados são lidos por comandos curtos num canal SSH separado, sem interferir no terminal.
  Requer servidor Linux (lê `/proc`).
- **Ping dos servidores**: cartões e lista lateral mostram a latência em ms ou "offline". O teste abre uma
  conexão TCP na porta cadastrada (não usa ICMP), com tempo limite de 1,5 s; **↻ Ping** testa de novo.
  No modo web, o teste parte da máquina onde roda o servidor web.

**Rede**
- **Túneis de porta** locais (`127.0.0.1:porta → destino`) pelo servidor SSH, no desktop.

**Web**
- A mesma interface roda no navegador, com **contas de usuário** (Argon2) ou token único, e **HTTPS** opcional.

## Instalação

### Windows (instalador)

Baixe o `AceSSH_<versão>_x64-setup.exe` na página de *Releases* do repositório e execute.
A instalação é por usuário e não pede administrador.

> O instalador **não é assinado digitalmente**; o Windows SmartScreen pode exibir
> "editor desconhecido". Isso é esperado enquanto não houver um certificado de assinatura.

### A partir do código-fonte

Veja [Desenvolvimento](#desenvolvimento).

## Primeiros passos

1. **Novo servidor:** menu **Arquivo → Nova conexão** (ou `Ctrl+Shift+N`). Informe servidor, porta, usuário
   e, se usar, o caminho da chave privada. Clique em **Salvar** para guardar na lista e em **Conectar**.
2. **Autenticação:** deixe senha e chave vazias para tentar o **ssh-agent**; preencha a senha
   (e marque *Lembrar no cofre do Windows* se quiser); ou escolha uma chave. Chave com senha e 2FA
   são perguntados em janelas próprias.
3. **Primeira conexão:** o AceSSH mostra a **impressão digital** do servidor. Confirme com quem administra
   o servidor antes de aceitar. Se ela mudar depois, a conexão é recusada.
4. **Arquivos:** com a sessão aberta, use **Arquivos (SFTP)** na barra de abas. Clique no nome de um arquivo
   para abrir no editor. Servidores FTP/FTPS abrem direto no painel de arquivos.
5. **Monitoramento:** numa sessão SSH, clique em **Monitoramento** na barra de abas para ver CPU, memória,
   rede, discos e processos do servidor. A latência de cada servidor aparece na tela inicial e na barra lateral.
6. **Grupos e snippets:** preencha o campo *Grupo* ao salvar; use a aba **Snippets** da barra lateral para
   comandos repetidos.

### Servidor na nuvem (ex.: Oracle Cloud, AWS, etc.)

Instâncias de nuvem costumam aceitar **apenas chave**. Use o usuário padrão da imagem
(por exemplo `opc` ou `ubuntu` na Oracle Cloud — confira na documentação do seu provedor), aponte o campo
*chave privada* para o arquivo `.key`/`.pem` fornecido e confirme que a porta 22 está liberada no firewall
e nas regras de rede do provedor. O suporte a esse cenário depende de o servidor aceitar os algoritmos
modernos de SSH que a biblioteca usa.

## Atalhos de teclado

| Atalho | Ação |
| --- | --- |
| `Ctrl+Shift+N` | Nova conexão |
| `Ctrl+Shift+F` | Mostrar/ocultar painel de arquivos |
| `Ctrl+Shift+B` | Mostrar/ocultar barra lateral |
| `Ctrl+Shift+K` | Buscar no terminal |
| `Ctrl+C` / `Ctrl+Shift+C` | Copiar (o `Ctrl+C` só com texto selecionado; sem seleção é o `^C` normal) |
| `Ctrl+V` / `Ctrl+Shift+V` | Colar |
| Botão direito | Copiar a seleção ou, sem seleção, colar |
| `Ctrl+S` | Salvar (no editor de arquivos) |
| `Esc` | Fechar janela ou editor |

## Modo web

O mesmo núcleo roda como servidor HTTP/WebSocket que serve a interface no navegador.

```powershell
npm --prefix ui install
npm --prefix ui run build
cargo run -p acessh-server
```

Abra `http://127.0.0.1:8080`. Sem contas criadas, o servidor usa um **token único** (`ACESSH_TOKEN`, ou um
valor aleatório impresso no console).

### Contas de usuário

```powershell
cargo run -p acessh-server -- adduser ana      # pede a senha (mínimo de 10 caracteres)
cargo run -p acessh-server -- users            # lista contas
cargo run -p acessh-server -- deluser ana
```

- Com ao menos uma conta, o login é por **usuário e senha** (Argon2) e o token único deixa de valer.
- Cada conta tem seus próprios servidores, snippets e sessões (`data/users/<nome>`).
- 5 tentativas erradas bloqueiam o usuário por 5 minutos; sessões do navegador expiram em 12 horas.

### HTTPS

- Direto: defina `ACESSH_TLS_CERT` e `ACESSH_TLS_KEY` (arquivos PEM).
- Ou publique atrás de um proxy HTTPS (Caddy, nginx) mantendo o bind em `127.0.0.1`.
- Sem TLS, o servidor **recusa** escutar fora de loopback (a menos que `ACESSH_ALLOW_INSECURE_BIND=1`).

### Variáveis de ambiente

| Variável | Padrão | Descrição |
| --- | --- | --- |
| `ACESSH_BIND` | `127.0.0.1:8080` | Endereço e porta |
| `ACESSH_DATA` | `data` | Pasta de dados (`server.db` com as contas e `acessh.db` com servidores e impressões digitais) |
| `ACESSH_UI_DIR` | `ui/dist` | Interface compilada |
| `ACESSH_TOKEN` | aleatório | Token do modo sem contas |
| `ACESSH_TLS_CERT` / `ACESSH_TLS_KEY` | — | Certificado e chave PEM para HTTPS |
| `ACESSH_ALLOW_INSECURE_BIND` | — | Permite bind fora de loopback sem TLS (não recomendado) |

No modo web **não existem**: cofre de senhas, túneis de porta, terminal local, registro de sessão em arquivo
e transferência de pastas inteiras (recursos exclusivos do desktop).

## Segurança

O que o AceSSH faz:
- **Verificação do servidor:** impressão digital SHA256 confirmada pelo usuário na primeira conexão; chave diferente
  depois disso é recusada com explicação.
- **Senhas:** nunca vão para arquivos do app. No desktop, só são guardadas se você optar pelo cofre do Windows.
  A senha digitada fica **em memória**, na aba, apenas para reconectar, e some ao fechar a aba.
- **Senha de chave privada:** nunca é guardada.
- **Modo web:** token comparado em tempo constante, senhas com Argon2, bloqueio por tentativas, download por
  bilhete de uso único e nomes de arquivo validados.
- **Transferências:** nomes de arquivo vindos do servidor que sairiam da pasta de destino são recusados;
  links simbólicos não são seguidos ao copiar ou apagar pastas.

O que **não** faz (e você deve considerar):
- O banco local (`acessh.db`) fica **sem criptografia** no disco (sem senhas, mas com nomes, endereços,
  usuários e caminhos de chaves). Qualquer programa com acesso à sua pasta de usuário consegue lê-lo.
- Não há senha mestra nem bloqueio por inatividade do aplicativo.
- O modo **broadcast** envia o que você digita a todas as sessões: use com cuidado.
- O servidor web é pensado para poucos usuários de confiança; não é um serviço multiusuário endurecido.
- O projeto **não passou por auditoria de segurança**. Para reportar uma vulnerabilidade, abra um aviso privado
  de segurança no repositório (ou contate quem mantém o projeto) em vez de uma issue pública.

## Onde ficam seus dados

No desktop (Windows): `%APPDATA%\com.acessh.app\`

Tudo fica num banco **SQLite** (`acessh.db`), embutido no próprio AceSSH: não há nada para instalar.

| Tabela | Conteúdo |
| --- | --- |
| `hosts` | Servidores salvos (sem senhas) |
| `snippets` | Snippets |
| `known_hosts` | Impressões digitais confiáveis dos servidores (veja **Exibir → Servidores conhecidos**) |
| `favorites`, `recents` | Favoritos e conexões recentes da tela inicial |
| `prefs` | Preferências da interface (tema, fonte, grupos recolhidos, abas a reabrir, reconexão, caminhos favoritos por servidor) |

No servidor web, cada conta tem seu `acessh.db` em `ACESSH_DATA/users/<nome>` (o modo de token único usa
`ACESSH_DATA/acessh.db`), e as contas ficam em `ACESSH_DATA/server.db`.
As senhas guardadas ficam no **Gerenciador de Credenciais do Windows**, sob o serviço `acessh`.

**Atualizando de uma versão anterior:** na primeira abertura, o AceSSH importa `hosts.json`, `snippets.json`
e `known_hosts` para o banco numa única transação e **apaga os arquivos antigos** depois de gravar.
Um arquivo ilegível não é importado nem apagado (o aviso sai no console). O servidor web faz o mesmo com o
`users.json` e se recusa a iniciar se ele estiver ilegível. Favoritos, recentes e preferências que estavam
no navegador (`localStorage`) também vão para o banco.

**Backup:** feche o AceSSH e copie o `acessh.db` (no servidor web, pare o serviço e copie a pasta
`ACESSH_DATA`). Para restaurar, coloque a cópia de volta no mesmo lugar com o app fechado.

## Exportar e importar entre máquinas

- **Exportar:** menu **Arquivo → Exportar servidores…** grava um arquivo JSON **sem senhas**.
- **Importar:** menu **Arquivo → Importar servidores…** aceita esse JSON, uma exportação do MobaXterm ou um
  arquivo `~/.ssh/config`. Servidores com o mesmo nome são atualizados.

O que **não** vai junto e precisa ser refeito na outra máquina:
- **Senhas** (inclusive as do cofre do Windows): digite novamente.
- **Chaves privadas:** o arquivo guarda só o **caminho** da chave. Copie a chave para a outra máquina
  (de forma segura) e ajuste o caminho se ele for diferente.
- **Snippets, favoritos e impressões digitais**: a exportação cobre só os servidores. Para levar tudo,
  copie o `acessh.db` inteiro (com o app fechado). Sem ele, as impressões digitais serão confirmadas de novo.

## Arquitetura

```
acessh/
├─ crates/
│  ├─ core/      acessh-core: SSH (russh), SFTP, FTP/FTPS, servidores, snippets, motor compartilhado
│  └─ server/    acessh-server: HTTP + WebSocket, contas, HTTPS
├─ src-tauri/    acessh-desktop: aplicativo Tauri v2 (cofre, terminal local, diálogos nativos)
├─ ui/           interface (Vite + xterm.js), a mesma no desktop e na web
└─ assets/brand/ logo e identidade visual
```

O motor (`acessh_core::engine`) é usado tanto pelo desktop quanto pelo servidor web: a interface fala com ele
por comandos e eventos, trocando apenas o transporte (Tauri no desktop, WebSocket no navegador).

Principais bibliotecas: [russh](https://github.com/Eugeny/russh) e russh-sftp (SSH/SFTP), [suppaftp](https://github.com/veeso/suppaftp) (FTP/FTPS),
[Tauri](https://tauri.app) v2, [xterm.js](https://xtermjs.org), [axum](https://github.com/tokio-rs/axum),
Argon2 e [portable-pty](https://github.com/wez/wezterm/tree/main/pty) (terminal local).

## Desenvolvimento

**Requisitos**
- [Rust](https://rustup.rs) (toolchain estável) e `cargo`
- [Node.js](https://nodejs.org) e `npm`
- Para o desktop: `cargo install tauri-cli --version "^2"`
- No Windows: WebView2 (já incluído no Windows 11)

**Rodar o desktop em modo desenvolvimento**
```powershell
npm --prefix ui install
cargo tauri dev
```

**Gerar o instalador (Windows)**
```powershell
cargo tauri build
# saída: target/release/bundle/nsis/AceSSH_<versão>_x64-setup.exe
```

**Testes**
```powershell
cargo test --workspace
```

**Rodar o servidor web a partir do código** — veja [Modo web](#modo-web).

A criptografia do SSH usa o backend `ring` (e não `aws-lc-rs`) para evitar dependência do NASM no Windows.

## Limitações conhecidas

- **Pouco testado em servidores reais**: 2FA, jump host, túneis, ssh-agent, chave com senha, cofre e transferência
  de pastas foram implementados mas não validados em ambientes variados. Relate o que encontrar.
- **Servidores antigos** que só aceitam algoritmos legados de SSH podem não conectar.
- **Sem autenticação por certificados SSH**, X11, Telnet, serial, RDP ou VNC.
- **Túneis**: apenas encaminhamento local (não há SOCKS dinâmico nem encaminhamento remoto).
- **Editor remoto**: texto UTF-8 de até 2 MB, sem colorização de sintaxe; grava o arquivo no lugar, sem backup.
- **Divisão de tela**: apenas duas sessões lado a lado.
- **Monitoramento**: só em servidores Linux; em outros sistemas os valores podem aparecer vazios ou zerados.
  O ping indica se a porta responde, não se o login vai funcionar.
- **Plataformas**: o desktop foi construído e usado no Windows; macOS e Linux não foram testados
  (o cofre de senhas hoje só existe no Windows).
- **Formato do MobaXterm**: a importação foi inferida de exemplos reais, sem documentação oficial.
- Sem atualização automática e instalador sem assinatura digital.

## Roadmap

- Atualização automática e assinatura do instalador
- Senha mestra e criptografia da lista de servidores
- Exportação de snippets e tela de gerenciamento de servidores confiáveis
- SOCKS dinâmico e encaminhamento remoto de portas
- SFTP com dois painéis (local e remoto) e permissões (`chmod`)
- Mais testes automatizados (interface e integração com servidores SSH de teste)
- Validação em macOS e Linux

## Contribuindo

Contribuições são bem-vindas: abra uma *issue* descrevendo o problema ou a ideia antes de enviar um *pull request*.
Para mudanças de código, rode `cargo test --workspace` e `cargo check --workspace`, e descreva como testou.

## Licença

A licença ainda **não foi definida**. Até que um arquivo `LICENSE` seja adicionado ao repositório, todos os
direitos permanecem com o autor. Se pretende abrir o código, escolha uma licença (por exemplo MIT ou
Apache-2.0) antes de publicar.

## Créditos

Construído com Rust, [Tauri](https://tauri.app), [russh](https://github.com/Eugeny/russh),
[xterm.js](https://xtermjs.org) e [axum](https://github.com/tokio-rs/axum).
