// Lado local do SFTP em dois paineis (so no app desktop) e a janela de permissoes.
// Recebe de main.js tudo o que precisa (`app`).

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text; // nomes de arquivos: sempre como texto
  return e;
}

function button(text, title, run, cls = "") {
  const b = el("button", cls, text);
  b.type = "button";
  b.title = title || text;
  b.addEventListener("click", run);
  return b;
}

const localJoin = (dir, name) => {
  const sep = dir.includes("\\") ? "\\" : "/";
  return dir.endsWith(sep) ? dir + name : dir + sep + name;
};

export function toggleDual(tab, app) {
  tab.dual = !tab.dual;
  tab.el.classList.toggle("dual", tab.dual);
  if (tab.dual && !tab.local_) build(tab, app);
  if (tab.local_) tab.local_.el.hidden = !tab.dual;
  if (tab.dual) {
    loadLocal(tab, app, tab.local_.path || null);
    if (!tab.cwd) app.loadFiles(tab, null);
  } else {
    requestAnimationFrame(() => tab.fit.fit());
  }
}

export async function loadLocal(tab, app, path) {
  const pane = tab.local_;
  if (!pane) return;
  try {
    const r = await app.invoke("local_list", { path });
    if (r.path !== pane.path) pane.picked.clear();
    Object.assign(pane, { path: r.path, parent: r.parent, entries: r.entries });
    for (const name of [...pane.picked]) if (!r.entries.some((e) => e.name === name)) pane.picked.delete(name);
    pane.input.value = r.path;
    render(tab, app);
    pane.status.className = "fstatus";
    pane.status.textContent = `${r.entries.length} itens`;
  } catch (e) {
    pane.status.className = "fstatus err";
    pane.status.textContent = String(e);
  }
}

function build(tab, app) {
  const pane = { el: el("div", "localpane"), path: null, parent: null, entries: [], picked: new Set() };
  tab.local_ = pane;
  const head = el("div", "fhead");
  head.append(
    el("strong", "local-title", "Este computador"),
    button("↑", "Pasta acima", () => pane.parent && loadLocal(tab, app, pane.parent)),
    button("⟳", "Atualizar", () => loadLocal(tab, app, pane.path)),
    button("Enviar →", "Copiar os selecionados para a pasta do servidor", () => send(tab, app), "primary"),
    button("← Baixar", "Copiar para cá os itens selecionados no servidor", () => fetchRemote(tab, app)),
  );
  pane.input = el("input", "local-path");
  pane.input.setAttribute("aria-label", "Pasta local (Enter para abrir)");
  pane.input.addEventListener("keydown", (e) => { if (e.key === "Enter") loadLocal(tab, app, pane.input.value); });
  pane.list = el("div", "flist");
  pane.status = el("div", "fstatus");
  pane.el.append(head, pane.input, pane.list, pane.status);
  tab.el.insertBefore(pane.el, tab.fp.el);
}

function render(tab, app) {
  const pane = tab.local_;
  pane.list.replaceChildren();
  for (const f of pane.entries) {
    const row = el("div", "frow" + (pane.picked.has(f.name) ? " sel" : ""));
    const chk = el("input", "fchk");
    chk.type = "checkbox";
    chk.checked = pane.picked.has(f.name);
    chk.addEventListener("change", () => {
      if (chk.checked) pane.picked.add(f.name); else pane.picked.delete(f.name);
      row.classList.toggle("sel", chk.checked);
    });
    const name = el("span", "fname" + (f.is_dir ? " dir" : ""), f.name);
    name.title = f.name;
    if (f.is_dir) name.addEventListener("click", () => loadLocal(tab, app, localJoin(pane.path, f.name)));
    row.append(chk, el("span", "fico", f.is_dir ? "📁" : "📄"), name,
      el("span", "fdate", app.humanDate(f.modified)), el("span", "fsize", f.is_dir ? "" : app.humanSize(f.size)));
    pane.list.appendChild(row);
  }
}

async function send(tab, app) {
  const pane = tab.local_;
  if (!pane.picked.size) return app.status(tab, "Marque os itens locais que quer enviar.", true);
  await app.uploadItems(tab, [...pane.picked].map((n) => localJoin(pane.path, n)));
  pane.picked.clear();
  render(tab, app);
}

async function fetchRemote(tab, app) {
  const pane = tab.local_;
  const picked = tab.entries.filter((f) => tab.selectedFiles.has(f.name));
  if (!picked.length) return app.status(tab, "Marque no lado do servidor o que quer baixar.", true);
  if (!pane.path) return;
  const dest = pane.path;
  const existing = new Set(pane.entries.map((e) => e.name.toLowerCase())); // Windows ignora maiusculas
  let replaceAll = false;
  for (const f of picked) {
    if (!app.safeLocalName(f.name)) { app.status(tab, `Nome recusado (sairia da pasta escolhida): ${f.name}`, true); continue; }
    if (!replaceAll && existing.has(f.name.toLowerCase())) {
      const go = await app.confirm("Substituir no computador", `"${f.name}" já existe em ${dest}. Substituir?`,
        "Substituir", true, false, picked.length > 1 ? "Substituir todos" : null);
      if (!go) continue;
      if (go === "all") replaceAll = true;
    }
    const remote = app.joinPath(tab.cwd, f.name);
    app.enqueue(tab, f.name, `⬇ ${f.name}${f.is_dir ? "/" : ""}`, (job) => f.is_dir
      ? app.invoke("sftp_download_dir", { id: tab.id, remote, localParent: dest, transferId: job.tid })
      : app.invoke("sftp_download", { id: tab.id, remote, local: localJoin(dest, f.name), transferId: job.tid }));
  }
  tab.selectedFiles.clear();
  app.renderFiles(tab);
}

/// Janela de permissoes Unix: caixas e valor octal sincronizados. Devolve o modo ou `null`.
export function permissionsDialog(name, mode) {
  return new Promise((resolve) => {
    const back = el("div", "modal-back");
    const box = el("form", "modal");
    const grid = el("div", "perm-grid");
    grid.append(el("span"), el("b", "", "Ler"), el("b", "", "Gravar"), el("b", "", "Executar"));
    const checks = [];
    ["Dono", "Grupo", "Outros"].forEach((who, row) => {
      grid.appendChild(el("span", "", who));
      for (let col = 0; col < 3; col++) {
        const c = el("input");
        c.type = "checkbox";
        c.dataset.bit = String(1 << (8 - (row * 3 + col)));
        c.setAttribute("aria-label", `${who}: ${["ler", "gravar", "executar"][col]}`);
        checks.push(c);
        grid.appendChild(c);
      }
    });
    const octal = el("input");
    octal.maxLength = 4;
    octal.placeholder = "ex.: 644";
    octal.setAttribute("aria-label", "Permissões em octal");
    // Bits especiais (setuid, setgid, sticky) nao tem caixa: preservados pelo valor octal.
    const paint = (value) => checks.forEach((c) => { c.checked = (value & Number(c.dataset.bit)) !== 0; });
    const show = (value) => { octal.value = value.toString(8).padStart(3, "0"); };
    const read = () => /^[0-7]{3,4}$/.test(octal.value) ? parseInt(octal.value, 8) : null;
    checks.forEach((c) => c.addEventListener("change", () => {
      const special = (read() ?? 0) & 0o7000;
      show(checks.reduce((n, x) => n | (x.checked ? Number(x.dataset.bit) : 0), special));
    }));
    octal.addEventListener("input", () => paint(read() ?? 0));
    if (mode !== null && mode !== undefined) { show(mode); paint(mode); }
    const close = (value) => { back.remove(); resolve(value); };
    const btns = el("div", "modal-btns");
    const ok = el("button", "primary", "Aplicar");
    ok.type = "submit";
    btns.append(button("Cancelar", "", () => close(null)), ok);
    box.addEventListener("submit", (e) => { e.preventDefault(); if (read() !== null) close(read()); else octal.focus(); });
    box.addEventListener("keydown", (e) => { if (e.key === "Escape") close(null); });
    const hint = el("p", "", mode === null || mode === undefined ? "O servidor não informou as permissões atuais." : "");
    box.append(el("h3", "", `Permissões de ${name}`), hint, grid, octal, btns);
    back.appendChild(box);
    document.body.appendChild(back);
    octal.focus();
  });
}
