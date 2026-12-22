# Novidades

## 0.4.0

**Novo**
- Layout com menu lateral, tela inicial compacta, conexão rápida, grupos e paleta de comandos (`Ctrl+Shift+P`).
- Até quatro painéis, com maximizar e disposição salva.
- Túnel remoto e proxy SOCKS5 dinâmico, além do túnel local.
- Importação de PuTTY, SecureCRT, mRemoteNG, SuperPuTTY, CSV e `known_hosts`.
- Arquivos em dois painéis (local e servidor) e permissões (`chmod`).
- Senha mestra opcional: banco cifrado com Argon2id e AES-256-GCM.
- Base para atualização com assinatura conferida (ainda não ativada neste instalador).

**Correções**
- Download não grava mais fora da pasta escolhida quando o servidor envia um nome malicioso.
- Sessões e túneis são liberados ao encerrar a conexão.
- Importar de outro programa não sobrescreve servidores diferentes com o mesmo nome.

## 0.3.0
- Acesso a servidores FTP e FTPS.

## 0.2.0
- Tela inicial e dados em SQLite.
