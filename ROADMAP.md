# Roadmap

Nada aqui tem data. Cada item é implementado com código próprio: o AceSSH é MIT e não copia código de projetos GPL.

## Implementado, falta validar no uso real

| Item | O que falta conferir |
|---|---|
| Túnel remoto e SOCKS dinâmico | servidores SSH reais (testado com servidor de teste) |
| Mais importadores | arquivos exportados de verdade por cada programa |
| SFTP em dois painéis e `chmod` | uso no app desktop; `chmod` por FTP |
| Cofre com senha mestra | uso no app desktop; revisão de segurança por outra pessoa |
| Até quatro painéis e layout salvo | uso no app desktop |
| Atualização automática verificada | criar a chave, publicar uma release e atualizar de fato ([RELEASE.md](RELEASE.md)) |

## Para avaliar depois

- Acesso de programas de IA via MCP, com permissões por servidor, comando e caminho, aprovação e auditoria.
- Integração com gerenciadores de senha (Bitwarden, 1Password, KeePassXC).

## Fora do escopo por enquanto

RDP, VNC, armazenamento em nuvem e servidores de rede embutidos.
