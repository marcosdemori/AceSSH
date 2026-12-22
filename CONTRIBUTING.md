# Contribuindo

Relatos de uso em servidores reais são a ajuda mais útil agora. Ao abrir uma issue, informe a versão do AceSSH,
o sistema do servidor e os passos para reproduzir. **Não cole chaves, senhas nem endereços reais.**

Antes de enviar um pull request:

```powershell
npm --prefix ui install
npm --prefix ui run build
cargo test --workspace
```

- O código é MIT: não copie trechos de projetos com licença incompatível (como GPL).
- Mantenha a mudança focada e explique como foi testada.
