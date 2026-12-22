// Moldura do aplicativo: menu lateral, barra da sessao, medidores do rodape
// e a paleta "Ir para ou executar". Recebe de main.js tudo o que precisa (`app`).
import "./shell.css";

// Icones de traco (24x24), desenhados para o AceSSH.
const ICONS = {
  terminal: "M4 5h16v14H4zM7 9l3 3-3 3M13 15h4",
  servers: "M4 5h16v6H4zM4 13h16v6H4zM8 8h.01M8 16h.01",
  snippets: "M9 7l-5 5 5 5M15 7l5 5-5 5",
  files: "M3 7h7l2 2h9v10H3z",
  tunnel: "M4 9h13l-3-3M20 15H7l3 3",
  transfers: "M8 19V6m0 0L4 10m4-4l4 4M16 5v13m0 0l-4-4m4 4l4-4",
  shield: "M12 3l7 3v5c0 5-3 8-7 10-4-2-7-5-7-10V6zM9 12l2 2 4-4",
  help: "M9.5 9a2.5 2.5 0 1 1 3.5 2.3c-.7.3-1 .9-1 1.7M12 17h.01M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18z",
  monitor: "M3 12h4l3-7 4 14 3-7h4",
  split: "M4 5h16v14H4zM12 5v14",
  merge: "M4 5h16v14H4zM9 12h6",
  broadcast: "M12 12h.01M8.5 8.5a5 5 0 0 0 0 7M15.5 8.5a5 5 0 0 1 0 7M5.6 5.6a9 9 0 0 0 0 12.8M18.4 5.6a9 9 0 0 1 0 12.8",
  search: "M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM20 20l-4-4",
  record: "M12 4a8 8 0 1 0 0 16 8 8 0 0 0 0-16zM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z",
  reload: "M20 11a8 8 0 1 0-2 6M20 5v6h-6",
};

function icon(name) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(ns, "path");
  path.setAttribute("d", ICONS[name]);
  svg.appendChild(path);
  return svg;
}

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

function button(cls, iconName, label, title, run) {
  const b = el("button", cls);
  b.type = "button";
  b.title = title || label;
  b.append(icon(iconName), el("span", "", label));
  b.addEventListener("click", run);
  return b;
}

export function initShell(app) {
  const rail = document.getElementById("rail");
  const toolbar = document.getElementById("toolbar");
  const gauges = document.getElementById("st-mid");

  // ---------- trilho ----------
  const sidebarHidden = () => document.body.classList.contains("no-sidebar");
  const paneShown = (which) => !sidebarHidden() && app.sidebarPane() === which;
  const togglePane = (which) => {
    if (paneShown(which)) return app.toggleSidebar();
    app.showSidebarTab(which);
    if (sidebarHidden()) app.toggleSidebar();
    else render();
  };
  const sshSession = () => {
    const t = app.activeTab();
    return t && !t.closed && !t.local && !t.ftp && t.id !== null ? t : null;
  };

  const items = [
    { id: "servers", label: "Servidores", title: "Tela inicial", on: () => !app.activeTab(), run: () => app.activate(null) },
    { id: "terminal", label: "Terminais", title: "Sessões abertas", on: () => !!app.activeTab(), off: () => !app.sessionCount(), badge: app.sessionCount, run: app.showSessions },
    { id: "snippets", label: "Snippets", open: () => paneShown("snips"), run: () => togglePane("snips") },
    { id: "files", label: "Arquivos", open: () => !!sshSession()?.filesOpen, off: () => !sshSession(), run: app.toggleActiveFiles },
    ...(app.isTauri ? [{ id: "tunnel", label: "Túneis", off: () => !sshSession(), run: app.showTunnels }] : []),
    { id: "transfers", label: "Filas", title: "Transferências", badge: app.pendingTransfers, run: () => app.openTransfers() },
    { spacer: true },
    { id: "shield", label: "Chaves", title: "Servidores conhecidos", run: app.showKnownHosts },
    { id: "help", label: "Ajuda", title: "Atalhos de teclado", run: app.showShortcuts },
  ];
  for (const it of items) {
    if (it.spacer) { rail.appendChild(el("div", "rail-gap")); continue; }
    it.el = button("rail-btn", it.id, it.label, it.title, () => it.run());
    if (it.badge) { it.badgeEl = el("b", "rail-badge"); it.el.appendChild(it.badgeEl); }
    rail.appendChild(it.el);
  }
  function renderRail() {
    for (const it of items) {
      if (!it.el) continue;
      it.el.classList.toggle("on", !!it.on?.());
      it.el.classList.toggle("open", !!it.open?.());
      it.el.classList.toggle("dim", !!it.off?.());
      if (it.badgeEl) {
        const n = it.badge();
        it.badgeEl.textContent = n ? String(n) : "";
      }
    }
  }

  // ---------- barra da sessao ----------
  function renderToolbar() {
    const t = app.activeTab();
    toolbar.hidden = !t;
    toolbar.replaceChildren();
    if (!t) return;
    const who = el("div", "tb-who");
    const where = t.local ? "terminal local" : t.host ? `${t.host.user}@${t.host.host}:${t.host.port}` : "";
    who.append(el("span", "state" + (t.closed ? " off" : "")), el("strong", "", t.title), el("span", "tb-where", where));
    const acts = el("div", "tb-actions");
    const add = (iconName, label, run, cls = "", title) => acts.appendChild(button(`tb-btn ${cls}`, iconName, label, title, run));
    if (t.closed && t.host && !t.local && !t.reconnecting) add("reload", "Reconectar", () => app.reconnect(t), "primary");
    if (sshSession()) {
      add("files", "Arquivos", app.toggleActiveFiles, t.filesOpen ? "on" : "", "Painel de arquivos SFTP (Ctrl+Shift+F)");
      add("monitor", "Monitor", () => app.toggleMonitor(t), t.monOpen ? "on" : "", "Monitoramento do servidor");
    }
    if (!t.ftp) {
      add("split", "Dividir", app.addPane, app.isSplit() ? "on" : "", "Adicionar um painel (até quatro sessões)");
      if (app.isSplit()) add("merge", "Unir", app.unsplit, "", "Voltar a um painel só");
      add("broadcast", "Broadcast", app.toggleBroadcast, app.isBroadcast() ? "alert" : "", "Digitar em todas as sessões");
      add("search", "Buscar", app.openSearch, "", "Buscar no terminal (Ctrl+Shift+K)");
    }
    if (app.isTauri && !t.ftp && !t.closed) add("record", "Registrar", app.toggleLog, t.logging ? "alert" : "", "Registrar a sessão em arquivo");
    toolbar.append(who, acts);
  }

  // ---------- medidores do rodape ----------
  function gauge(label, pct) {
    const g = el("span", "gauge" + (pct >= 90 ? " danger" : pct >= 80 ? " warn" : ""));
    const bar = el("i");
    const fill = el("b");
    fill.style.width = `${Math.max(0, Math.min(100, pct))}%`;
    bar.appendChild(fill);
    g.append(bar, el("span", "", `${label} ${Math.round(pct)}%`));
    return g;
  }
  function renderGauges() {
    gauges.replaceChildren();
    const t = sshSession();
    const m = t?.metrics;
    if (!m) return;
    gauges.appendChild(gauge("CPU", m.cpu_pct));
    if (m.mem_total_bytes) gauges.appendChild(gauge("RAM", (m.mem_used_bytes / m.mem_total_bytes) * 100));
    for (const d of m.disks.slice(0, 2)) gauges.appendChild(gauge(d.mount, d.pct));
    gauges.append(
      el("span", "gauge", `↓ ${app.humanSize(m.rx_bps)}/s ↑ ${app.humanSize(m.tx_bps)}/s`),
      el("span", "gauge", `Ligado há ${m.uptime}`),
    );
  }

  // ---------- paleta "Ir para ou executar" ----------
  let palette = null;
  function closePalette() {
    palette?.remove();
    palette = null;
    app.activeTab()?.term.focus();
  }
  function openPalette() {
    if (palette) return closePalette();
    if (document.querySelector(".modal-back")) return; // nao empilha sobre outra janela
    const all = app.commands();
    let shown = [];
    let pick = 0;
    palette = el("div", "pal-back");
    const box = el("div", "pal");
    const input = el("input");
    input.type = "search";
    input.placeholder = "Ir para um servidor, sessão, snippet ou ação…";
    input.setAttribute("aria-label", "Ir para ou executar");
    const list = el("div", "pal-list");
    const run = (c) => { closePalette(); c.run(); };
    const mark = () => {
      [...list.children].forEach((row, i) => row.classList.toggle("on", i === pick));
      list.children[pick]?.scrollIntoView({ block: "nearest" });
    };
    const draw = () => {
      const words = input.value.toLowerCase().split(/\s+/).filter(Boolean);
      shown = all.filter((c) => words.every((w) => `${c.kind} ${c.label} ${c.detail || ""}`.toLowerCase().includes(w))).slice(0, 50);
      pick = 0;
      list.replaceChildren();
      if (!shown.length) list.appendChild(el("div", "pal-empty", "Nada encontrado."));
      for (const c of shown) {
        const row = el("button", "pal-row");
        row.type = "button";
        row.append(el("span", "pal-kind", c.kind), el("span", "pal-label", c.label), el("span", "pal-detail", c.detail || ""));
        row.addEventListener("click", () => run(c));
        list.appendChild(row);
      }
      mark();
    };
    input.addEventListener("input", draw);
    input.addEventListener("keydown", (e) => {
      if (e.key === "Escape") { e.preventDefault(); closePalette(); }
      else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        if (!shown.length) return;
        pick = (pick + (e.key === "ArrowDown" ? 1 : shown.length - 1)) % shown.length;
        mark();
      } else if (e.key === "Enter" && shown[pick]) { e.preventDefault(); run(shown[pick]); }
    });
    palette.addEventListener("mousedown", (e) => { if (e.target === palette) closePalette(); });
    box.append(input, list);
    palette.appendChild(box);
    document.body.appendChild(palette);
    draw();
    input.focus();
  }

  function render() {
    renderRail();
    renderToolbar();
    renderGauges();
  }
  // Atualizacao periodica: so o que muda sozinho, sem recriar botoes.
  function tick() {
    renderRail();
    renderGauges();
  }
  render();
  return { render, tick, openPalette };
}
