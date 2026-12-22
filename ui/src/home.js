// Tela inicial: conexao rapida, cartoes de grupo e menu dos cartoes de servidor.

/** "ssh usuario@host[:porta]" (o "ssh" e opcional, e aceita "-p porta"). Senao, null. */
export function parseQuick(text) {
  const m = /^(?:ssh\s+)?(?:-p\s*(\d+)\s+)?([^\s@]+)@(\[[^\]\s]+\]|[^\s:@[\]]+)(?::(\d+)|\s+-p\s*(\d+))?$/i.exec(text.trim());
  if (!m) return null;
  const port = Number(m[1] || m[4] || m[5] || 22);
  if (port < 1 || port > 65535) return null;
  return { user: m[2], host: m[3].replace(/^\[|\]$/g, ""), port };
}

/** Menu suspenso ancorado num botao. `items`: [{ label, run, danger }]. */
export function popMenu(anchor, items) {
  document.querySelector(".popmenu")?.remove();
  const menu = document.createElement("div");
  menu.className = "popmenu";
  menu.setAttribute("role", "menu");
  const close = () => {
    menu.remove();
    document.removeEventListener("mousedown", outside, true);
    document.removeEventListener("keydown", onKey, true);
  };
  const outside = (e) => { if (!menu.contains(e.target)) close(); };
  const onKey = (e) => { if (e.key === "Escape") { e.preventDefault(); close(); anchor.focus(); } };
  for (const it of items) {
    const b = document.createElement("button");
    b.type = "button";
    b.setAttribute("role", "menuitem");
    if (it.danger) b.className = "danger";
    b.textContent = it.label;
    b.addEventListener("click", (e) => { e.stopPropagation(); close(); it.run(); });
    menu.appendChild(b);
  }
  menu.addEventListener("click", (e) => e.stopPropagation());
  document.body.appendChild(menu);
  const r = anchor.getBoundingClientRect();
  const top = r.bottom + 4 + menu.offsetHeight > innerHeight ? r.top - menu.offsetHeight - 4 : r.bottom + 4;
  menu.style.top = `${Math.max(4, top)}px`;
  menu.style.left = `${Math.max(4, Math.min(r.right - menu.offsetWidth, innerWidth - menu.offsetWidth - 4))}px`;
  document.addEventListener("mousedown", outside, true);
  document.addEventListener("keydown", onKey, true);
  menu.querySelector("button")?.focus();
}

/** Cartoes "Grupos": clique filtra; botoes abrem todos ou renomeiam. */
export function groupCards(groups, { select, openAll, rename }) {
  const make = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  };
  const sec = make("div", "srv-group");
  const cards = make("div", "grp-cards");
  for (const [name, items] of groups) {
    const card = make("div", "grp");
    const main = make("button", "grp-main");
    main.type = "button";
    main.title = `Mostrar só o grupo ${name}`;
    const info = make("span", "grp-info");
    info.append(make("strong", "", name), make("small", "", `${items.length} ${items.length === 1 ? "servidor" : "servidores"}`));
    main.append(make("span", "grp-ico", "▤"), info);
    main.addEventListener("click", () => select(name));
    const act = (glyph, label, run) => {
      const b = make("button", "ibtn", glyph);
      b.type = "button";
      b.title = label;
      b.setAttribute("aria-label", `${label}: ${name}`);
      b.addEventListener("click", () => run(name, items));
      return b;
    };
    card.append(main, act("▷", "Abrir todos", openAll), act("✎", "Renomear grupo", rename));
    cards.appendChild(card);
  }
  sec.append(make("h4", "", "Grupos"), cards);
  return sec;
}
