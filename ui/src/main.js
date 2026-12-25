import { invoke, listen, isTauri, webToken } from "./backend.js";
import { open, save } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import "@xterm/xterm/css/xterm.css";
import { initShell } from "./shell.js";
import { parseQuick, popMenu, groupCards } from "./home.js";
import { toggleDual, loadLocal, permissionsDialog } from "./dual.js";

const $ = (id) => document.getElementById(id);
const form = $("connect");
const tabsEl = $("tabs");
const termsEl = $("terms");
const encoder = new TextEncoder();

// A saida do terminal chega em base64.
function decodeB64(str) {
  const bin = atob(str);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

// Arquivos de texto de outros programas: o Registro do Windows exporta em UTF-16.
function decodeText(bytes) {
  const utf16 = bytes[0] === 0xff && bytes[1] === 0xfe ? "utf-16le" : bytes[0] === 0xfe && bytes[1] === 0xff ? "utf-16be" : null;
  if (utf16) return new TextDecoder(utf16).decode(bytes);
  try { return new TextDecoder("utf-8", { fatal: true }).decode(bytes); }
  catch { return new TextDecoder("windows-1252").decode(bytes); }
}

// Terminais locais usam comandos "local_*"; sessoes SSH, "ssh_*".
const sendTo = (t, bytes) => invoke(t.local ? "local_write" : "ssh_write", { id: t.id, data: bytes });

// Preferencias da interface: ficam no banco SQLite (comandos prefs_get / pref_set).
// `prefs` e um cache carregado na partida (boot); gravar e "dispara e esquece".
let prefs = {};
const getPref = (k, def) => (Object.prototype.hasOwnProperty.call(prefs, k) ? prefs[k] : def);
function setPref(k, v) {
  const value = v === null || v === undefined ? null : String(v);
  if (value === null) delete prefs[k]; else prefs[k] = value;
  invoke("pref_set", { key: k, value }).catch((e) => statusNote(`Preferência não salva: ${e}`));
}
// Nome vindo do servidor que pode ser juntado a uma pasta local sem sair dela.
const safeLocalName = (n) => !!n && n !== "." && n !== ".." && !/[\\/:\0]/.test(n);
const parseList = (text) => { try { const v = JSON.parse(text || "[]"); return Array.isArray(v) ? v : []; } catch { return []; } };

let collapsedGroups = new Set(); // grupos recolhidos na barra lateral
const THEMES = {
  padrao: { label: "Escuro (padrão)", theme: { background: "#0f172a" } },
  claro: { label: "Claro", theme: { background: "#fafafa", foreground: "#1f2937", cursor: "#1f2937", selectionBackground: "#bfdbfe" } },
  dracula: { label: "Dracula", theme: { background: "#282a36", foreground: "#f8f8f2", cursor: "#f8f8f2", selectionBackground: "#44475a" } },
  solarized: { label: "Solarized Dark", theme: { background: "#002b36", foreground: "#93a1a1", cursor: "#93a1a1", selectionBackground: "#073642" } },
  gruvbox: { label: "Gruvbox", theme: { background: "#282828", foreground: "#ebdbb2", cursor: "#ebdbb2", selectionBackground: "#504945" } },
};
let themeName = "padrao";
const currentTheme = () => THEMES[themeName].theme;
let termFont = 14; // tamanho da fonte do terminal

let hosts = [];
let selected = null;
let homeReady = false; // a tela inicial so desenha depois de tudo declarado

function msg(text, isErr = false) {
  const m = $("msg");
  m.textContent = text;
  m.className = isErr ? "err" : "";
  if (homeReady && !formOpen) homeNote(text, isErr);
}


// Janela de confirmacao. Resolve true/false (ou "all" se extraText for informado). Textos entram via textContent.
function confirmDialog(title, message, okText = "Confirmar", danger = false, focusCancel = false, extraText = null) {
  return new Promise((resolve) => {
    const back = document.createElement("div");
    back.className = "modal-back";
    const box = document.createElement("div");
    box.className = "modal";
    box.setAttribute("role", "dialog");
    box.setAttribute("aria-modal", "true");
    const h = document.createElement("h3");
    h.textContent = title;
    const p = document.createElement("p");
    p.textContent = message;
    const btns = document.createElement("div");
    btns.className = "modal-btns";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.textContent = "Cancelar";
    const ok = document.createElement("button");
    ok.type = "button";
    ok.textContent = okText;
    ok.className = danger ? "danger-solid" : "primary";
    btns.append(cancel, ok);
    let extra = null;
    if (extraText) {
      extra = document.createElement("button");
      extra.type = "button";
      extra.textContent = extraText;
      extra.className = danger ? "danger" : "";
      btns.append(extra);
    }
    box.append(h, p, btns);
    back.appendChild(box);
    document.body.appendChild(back);
    const done = (v) => {
      document.removeEventListener("keydown", onKey, true);
      back.remove();
      resolve(v);
    };
    const onKey = (e) => {
      if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); done(false); }
    };
    if (extra) extra.addEventListener("click", () => done("all"));
    document.addEventListener("keydown", onKey, true);
    cancel.addEventListener("click", () => done(false));
    ok.addEventListener("click", () => done(true));
    back.addEventListener("mousedown", (e) => { if (e.target === back) done(false); });
    (danger || focusCancel ? cancel : ok).focus(); // acao destrutiva: foco no Cancelar
  });
}

// ---------- servidores salvos ----------
// Tom do avatar por grupo (classes g1..g6 no CSS). Sem grupo: verde-agua padrao.
// Grupos em ordem alfabetica recebem tons diferentes ate o sexto; depois repetem.
function groupTone(group) {
  const g = (group || "").trim();
  if (!g) return "";
  const names = [...new Set(hosts.map((h) => (h.group || "").trim()).filter(Boolean))]
    .sort((a, b) => a.localeCompare(b, "pt-BR", { sensitivity: "base" }));
  let i = names.indexOf(g);
  if (i < 0) { i = 0; for (const c of g) i = (i * 31 + c.charCodeAt(0)) >>> 0; } // grupo de um recente nao salvo
  return `g${(i % 6) + 1}`;
}

function renderList() {
  const ul = $("list");
  ul.replaceChildren();
  const q = $("search").value.trim().toLowerCase();
  const shown = hosts.filter((h) =>
    !q || `${h.name} ${h.host} ${h.user}`.toLowerCase().includes(q));
  if (!shown.length) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = hosts.length
      ? "Nenhum servidor encontrado."
      : "Nenhum servidor salvo. Use Novo ou Importar.";
    ul.appendChild(li);
  }
  const addHost = (h) => {
    const li = document.createElement("li"); // textContent: nomes vem de arquivo importado
    const av = document.createElement("span");
    av.className = `avatar ${groupTone(h.group)}`;
    fillAvatar(av, h.name, h.icon);
    const info = document.createElement("div");
    info.className = "li-info";
    const name = document.createElement("div");
    name.className = "li-name";
    name.textContent = h.name;
    const small = document.createElement("small");
    small.textContent = (isFtp(h) ? `${h.protocol.toUpperCase()} · ` : "") + `${h.user}@${h.host}:${h.port}`;
    info.append(name, small);
    li.append(av, info);
    const ping = pingMap.get(pingKey(h));
    if (ping) {
      const sp = document.createElement("span");
      sp.className = "side-ping" + (ping.online ? "" : " off");
      sp.textContent = ping.online ? `${ping.latency_ms}ms` : "off";
      li.appendChild(sp);
    }
    li.title = `${h.name} — duplo clique para conectar`;
    if (h.name === selected) li.className = "active";
    li.addEventListener("click", () => selectHost(h));
    li.addEventListener("dblclick", () => connectHost(h));
    ul.appendChild(li);
  };

  // Agrupa por `group`; "Sem grupo" por ultimo. Com busca ativa, tudo fica aberto.
  const byGroup = new Map();
  for (const h of shown) {
    const g = (h.group || "").trim();
    if (!byGroup.has(g)) byGroup.set(g, []);
    byGroup.get(g).push(h);
  }
  const names = [...byGroup.keys()].sort((x, y) =>
    x === "" ? 1 : y === "" ? -1 : x.localeCompare(y, "pt-BR", { sensitivity: "base" }));
  const onlyUngrouped = names.length === 1 && names[0] === "";
  for (const g of names) {
    const items = byGroup.get(g);
    if (onlyUngrouped) { items.forEach(addHost); continue; }
    const collapsed = !q && collapsedGroups.has(g);
    const head = document.createElement("li");
    head.className = "grp";
    const arrow = document.createElement("span");
    arrow.className = "arrow";
    arrow.textContent = collapsed ? "▸" : "▾";
    const label = document.createElement("span");
    label.className = "grp-name";
    label.textContent = g || "Sem grupo";
    const count = document.createElement("span");
    count.className = "grp-count";
    count.textContent = String(items.length);
    head.append(arrow, label, count);
    head.addEventListener("click", () => {
      if (collapsedGroups.has(g)) collapsedGroups.delete(g); else collapsedGroups.add(g);
      setPref("groups.collapsed", JSON.stringify([...collapsedGroups]));
      renderList();
    });
    ul.appendChild(head);
    if (!collapsed) items.forEach(addHost);
  }
  renderGroupOptions();
  renderJumpOptions();
  renderHome();
}

function renderJumpOptions() {
  const sel = $("jump");
  const cur = sel.value;
  sel.replaceChildren();
  const none = document.createElement("option");
  none.value = "";
  none.textContent = "(conexão direta)";
  sel.appendChild(none);
  for (const h of hosts) {
    if (h.name === selected) continue; // um servidor nao e intermediario de si mesmo
    const o = document.createElement("option");
    o.value = h.name;
    o.textContent = h.name;
    sel.appendChild(o);
  }
  sel.value = [...sel.options].some((o) => o.value === cur) ? cur : "";
}

function renderGroupOptions() {
  const dl = $("groups");
  dl.replaceChildren();
  const all = [...new Set(hosts.map((h) => (h.group || "").trim()).filter(Boolean))].sort();
  for (const g of all) {
    const o = document.createElement("option");
    o.value = g;
    dl.appendChild(o);
  }
}
$("search").addEventListener("input", renderList);

function selectHost(h) {
  selected = h.name;
  $("name").value = h.name;
  $("host").value = h.host;
  $("port").value = h.port;
  $("user").value = h.user;
  $("protocol").value = h.protocol || "ssh";
  $("key").value = h.key_path || "";
  $("group").value = h.group || "";
  formIcon = h.icon || null;
  refreshIconPick();
  $("password").value = "";
  renderList();
  $("jump").value = h.jump || "";
  $("remember").checked = false;
  $("password").placeholder = PW_PLACEHOLDER;
  setFormOpen(true, `Editar: ${h.name}`);
  applyProtocol(false);
  msg("");
  renderHome();
  if (activeTab) activate(null); // mostra o formulario para conectar em nova aba
  return vaultGet(h).then((pw) => { // senha ja guardada no cofre?
    if (pw && selected === h.name) {
      $("remember").checked = true;
      $("password").placeholder = "Senha salva no cofre (deixe vazio para usá-la)";
    }
  });
}

// ---------- icones dos servidores ----------
// Galeria propria (tracos simples, desenhados na cor do grupo) ou imagem enviada pelo
// usuario, reduzida aqui para 64x64 PNG antes de gravar. O valor salvo e "g:<nome>" ou
// "data:image/png;base64,..."; o backend recusa qualquer outra coisa.
const ICONS = {
  server: ["Servidor", '<rect x="3" y="4" width="18" height="7" rx="2"/><rect x="3" y="13" width="18" height="7" rx="2"/><path d="M7 7.5h.01M7 16.5h.01"/>'],
  database: ["Banco de dados", '<ellipse cx="12" cy="5" rx="8" ry="3"/><path d="M4 5v14c0 1.7 3.6 3 8 3s8-1.3 8-3V5"/><path d="M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3"/>'],
  cloud: ["Nuvem", '<path d="M7 18h10a4 4 0 0 0 .5-7.97A6 6 0 0 0 6.1 9.2 4.5 4.5 0 0 0 7 18z"/>'],
  web: ["Web", '<circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3c2.5 2.7 3.8 5.7 3.8 9s-1.3 6.3-3.8 9c-2.5-2.7-3.8-5.7-3.8-9S9.5 5.7 12 3z"/>'],
  container: ["Container", '<path d="M21 8l-9-5-9 5 9 5 9-5z"/><path d="M3 8v8l9 5 9-5V8"/><path d="M12 13v8"/>'],
  terminal: ["Terminal", '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M7 9l3 3-3 3"/><path d="M13 15h4"/>'],
  desktop: ["Computador", '<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8"/><path d="M12 16v4"/>'],
  chip: ["Placa / IoT", '<rect x="7" y="7" width="10" height="10" rx="1"/><path d="M10 3v4M14 3v4M10 17v4M14 17v4M3 10h4M3 14h4M17 10h4M17 14h4"/>'],
  router: ["Rede / roteador", '<rect x="3" y="14" width="18" height="6" rx="2"/><path d="M7 17h.01M11 17h.01"/><path d="M8.5 10.5a5 5 0 0 1 7 0"/><path d="M6 8a8.5 8.5 0 0 1 12 0"/>'],
  shield: ["Firewall / segurança", '<path d="M12 3l8 3v6c0 4.5-3.4 8.3-8 9-4.6-.7-8-4.5-8-9V6l8-3z"/>'],
  storage: ["Armazenamento", '<rect x="3" y="13" width="18" height="7" rx="2"/><path d="M5 13l2.5-8h9L19 13"/><path d="M7 16.5h.01"/>'],
  code: ["Desenvolvimento", '<path d="M8 8l-4 4 4 4"/><path d="M16 8l4 4-4 4"/><path d="M14 5l-4 14"/>'],
  mail: ["E-mail", '<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M3 7l9 6 9-6"/>'],
  home: ["Casa / local", '<path d="M3 11l9-7 9 7"/><path d="M5 10v10h14V10"/><path d="M10 20v-6h4v6"/>'],
  lock: ["Restrito", '<rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V7a4 4 0 0 1 8 0v4"/>'],
  monitor: ["Monitoramento", '<path d="M3 12h4l3-8 4 16 3-8h4"/>'],
  bolt: ["Produção / crítico", '<path d="M13 2L4 14h7l-1 8 9-12h-7l1-8z"/>'],
  config: ["Configuração", '<path d="M4 6h10M18 6h2M4 12h4M12 12h8M4 18h12"/><circle cx="16" cy="6" r="2"/><circle cx="10" cy="12" r="2"/><circle cx="18" cy="18" r="2"/>'],
};
const IMG_PREFIX = "data:image/png;base64,";

// Desenha o conteudo do avatar: icone da galeria, imagem ou a inicial do nome.
// innerHTML so recebe as strings fixas de ICONS (nunca texto do usuario).
function fillAvatar(av, name, icon) {
  av.replaceChildren();
  av.classList.remove("has-img");
  const g = typeof icon === "string" && icon.startsWith("g:") ? ICONS[icon.slice(2)] : null;
  if (g) {
    av.innerHTML = `<svg viewBox="0 0 24 24" aria-hidden="true">${g[1]}</svg>`;
  } else if (typeof icon === "string" && icon.startsWith(IMG_PREFIX)) {
    const img = document.createElement("img");
    img.src = icon;
    img.alt = "";
    av.appendChild(img);
    av.classList.add("has-img");
  } else {
    av.textContent = ((name || "").trim()[0] || "?").toUpperCase();
  }
}

// Reduz a imagem escolhida para 64x64 PNG (sem cortar: logos ficam inteiros).
async function imageToIcon(file) {
  if (file.size > 5 * 1024 * 1024) throw new Error("imagem muito grande (máximo 5 MB)");
  const url = URL.createObjectURL(file);
  try {
    const img = new Image();
    img.src = url;
    await img.decode();
    const S = 64;
    const c = document.createElement("canvas");
    c.width = S;
    c.height = S;
    const ctx = c.getContext("2d");
    const w = img.naturalWidth || S;
    const h = img.naturalHeight || S;
    const k = Math.min(S / w, S / h);
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(img, (S - w * k) / 2, (S - h * k) / 2, w * k, h * k);
    const data = c.toDataURL("image/png");
    if (!data.startsWith(IMG_PREFIX) || data.length > 48 * 1024) throw new Error("não foi possível converter a imagem");
    return data;
  } catch (e) {
    throw new Error(e instanceof Error && e.message.startsWith("imagem") ? e.message : "não foi possível ler essa imagem");
  } finally {
    URL.revokeObjectURL(url);
  }
}

// Janela de escolha. Resolve com o novo valor (null = sem icone) ou undefined (cancelado).
function pickIcon(current, name, group) {
  return new Promise((resolve) => {
    const back = document.createElement("div");
    back.className = "modal-back";
    const box = document.createElement("div");
    box.className = "modal modal-wide";
    box.setAttribute("role", "dialog");
    box.setAttribute("aria-modal", "true");
    const h = document.createElement("h3");
    h.textContent = "Ícone do servidor";
    const hint = document.createElement("p");
    hint.className = "icon-hint";
    hint.textContent = "Os ícones da galeria usam a cor do grupo. Depois de escolher, clique em Salvar no formulário.";
    const grid = document.createElement("div");
    grid.className = "icon-grid";
    const tone = groupTone(group);
    const done = (v) => { document.removeEventListener("keydown", onKey, true); back.remove(); resolve(v); };
    const onKey = (e) => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); done(undefined); } };
    for (const [key, [label]] of Object.entries(ICONS)) {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "icon-opt" + (current === `g:${key}` ? " on" : "");
      b.title = label;
      b.setAttribute("aria-label", label);
      const av = document.createElement("span");
      av.className = `avatar ${tone}`.trim();
      fillAvatar(av, name, `g:${key}`);
      b.appendChild(av);
      b.addEventListener("click", () => done(`g:${key}`));
      grid.appendChild(b);
    }
    const extra = document.createElement("div");
    extra.className = "icon-extra";
    const file = Object.assign(document.createElement("input"), { type: "file", accept: "image/png,image/jpeg,image/webp,image/gif,image/svg+xml", hidden: true });
    const up = mkBtn("Enviar imagem…", "PNG, JPG, WebP, GIF ou SVG; reduzida para 64×64");
    up.addEventListener("click", () => file.click());
    file.addEventListener("change", async () => {
      const f = file.files[0];
      file.value = "";
      if (!f) return;
      try { done(await imageToIcon(f)); } catch (e) { hint.textContent = String(e.message || e); hint.style.color = "var(--danger)"; }
    });
    const none = mkBtn("Sem ícone (letra)", "Volta a mostrar a inicial do nome");
    none.addEventListener("click", () => done(null));
    extra.append(up, none, file);
    if (current && current.startsWith(IMG_PREFIX)) {
      const cur = document.createElement("span");
      cur.className = `avatar ${tone}`.trim();
      fillAvatar(cur, name, current);
      cur.title = "Imagem atual";
      extra.prepend(cur);
    }
    const btns = document.createElement("div");
    btns.className = "modal-btns";
    const cancel = mkBtn("Cancelar");
    cancel.addEventListener("click", () => done(undefined));
    btns.appendChild(cancel);
    box.append(h, hint, grid, extra, btns);
    back.appendChild(box);
    document.body.appendChild(back);
    document.addEventListener("keydown", onKey, true);
    back.addEventListener("mousedown", (e) => { if (e.target === back) done(undefined); });
    (grid.querySelector(".on") || grid.firstChild).focus();
  });
}

// Icone em edicao no formulario (vai junto ao salvar/conectar).
let formIcon = null;
function refreshIconPick() {
  const b = $("iconPick");
  b.replaceChildren();
  const av = document.createElement("span");
  av.className = `avatar ${groupTone($("group").value)}`.trim();
  fillAvatar(av, $("name").value || $("host").value, formIcon);
  b.appendChild(av);
  b.title = formIcon ? "Trocar ícone" : "Escolher ícone";
}
$("iconPick").addEventListener("click", async () => {
  const v = await pickIcon(formIcon, $("name").value || $("host").value, $("group").value);
  if (v === undefined) return;
  formIcon = v;
  refreshIconPick();
});
for (const id of ["name", "group", "host"]) $(id).addEventListener("input", refreshIconPick);

// ---------- protocolo: SSH (terminal + SFTP), FTPS ou FTP (so arquivos) ----------
const PROTO_PORT = { ssh: 22, ftps: 21, ftp: 21 };
const isFtp = (h) => !!h && (h.protocol === "ftp" || h.protocol === "ftps");

// Ajusta o formulario ao protocolo. `changed` = o usuario trocou agora (corrige a porta padrao).
let lastProto = "ssh";
function applyProtocol(changed) {
  const p = $("protocol").value;
  const ftp = p !== "ssh";
  if (changed && Number($("port").value) === PROTO_PORT[lastProto]) $("port").value = PROTO_PORT[p];
  lastProto = p;
  $("keyRow").style.display = ftp ? "none" : "";
  $("jumpRow").style.display = ftp ? "none" : "";
  $("ftpWarn").hidden = p !== "ftp";
  $("user").placeholder = ftp ? "Usuário (vazio: anonymous)" : "Usuário";
  $("user").required = !ftp;
  if (!$("remember").checked) $("password").placeholder = ftp ? "Senha" : PW_PLACEHOLDER;
}
$("protocol").addEventListener("change", () => applyProtocol(true));

function currentHost() {
  const proto = $("protocol").value;
  const ftp = proto !== "ssh";
  const user = $("user").value.trim() || (ftp ? "anonymous" : "");
  return {
    name: $("name").value.trim() || `${user}@${$("host").value.trim()}`,
    host: $("host").value.trim(),
    port: Number($("port").value) || PROTO_PORT[proto],
    user,
    key_path: ftp ? null : $("key").value.trim() || null,
    group: $("group").value.trim() || null,
    jump: ftp ? null : $("jump").value || null,
    icon: formIcon,
    protocol: ftp ? proto : null,
  };
}


async function loadHosts() {
  try {
    hosts = await invoke("list_hosts");
    renderList();
    if (!hosts.length) setFormOpen(true, "Nova conexão");
  } catch (e) { msg(String(e), true); }
}

// Limpa o formulario e mostra a tela de nova conexao (menu, atalho e botao "+").
function newConnection() {
  selected = null;
  form.reset();
  $("port").value = 22;
  $("protocol").value = "ssh";
  applyProtocol(false);
  formIcon = null;
  refreshIconPick();
  setFormOpen(true, "Nova conexão");
  msg("");
  renderList();
  activate(null);
  $("host").focus();
}

$("save").addEventListener("click", async () => {
  const h = currentHost();
  if (!h.host || !h.user) return msg("Informe servidor e usuário.", true);
  const oldName = selected;
  const renaming = oldName && oldName !== h.name;
  if (renaming && hosts.some((x) => x.name === h.name)) {
    const ok = await confirmDialog("Substituir servidor", `Já existe um servidor chamado "${h.name}". Substituir?`, "Substituir", true);
    if (!ok) return;
  }
  try {
    const wasFav = renaming && favorites.has(oldName);
    hosts = await invoke("save_host", { host: h });
    if (renaming) {
      hosts = await invoke("delete_host", { name: oldName });
      if (wasFav) {
        favorites.delete(oldName);
        try { favorites = new Set(await invoke("favorite_set", { name: h.name, on: true })); } catch {}
      }
    }
    selected = h.name;
    $("formTitle").textContent = `Editar: ${h.name}`;
    renderList();
    msg(`Salvo: ${h.name}`);
  } catch (e) { msg(String(e), true); }
});

$("delete").addEventListener("click", async () => {
  if (!selected) return msg("Selecione um servidor na lista.", true);
  if (!(await confirmDialog("Excluir servidor", `Excluir "${selected}" da lista? A conexão não será afetada.`, "Excluir", true))) return;
  try {
    const gone = hosts.find((h) => h.name === selected);
    hosts = await invoke("delete_host", { name: selected });
    favorites.delete(selected); // o banco tambem remove o favorito
    if (gone) vaultDelete(gone);
    selected = null;
    renderList();
    msg("Excluído.");
  } catch (e) { msg(String(e), true); }
});

if (!isTauri) $("pickKey").style.display = "none"; // no web a chave e um caminho no servidor
$("pickKey").addEventListener("click", async () => {
  try {
    const path = await open({ multiple: false, directory: false, title: "Escolha a chave privada" });
    if (path) $("key").value = path;
  } catch (e) { msg(String(e), true); }
});

$("file").addEventListener("change", async (ev) => {
  const file = ev.target.files[0];
  ev.target.value = "";
  if (!file) return;
  try {
    const text = decodeText(new Uint8Array(await file.arrayBuffer()));
    const r = await invoke("import_file", { text });
    hosts = r.hosts;
    renderList();
    const what = r.format === "known_hosts" ? `Impressões digitais novas: ${r.fingerprints}` : `Importados: ${r.imported}`;
    msg(`${r.format} — ${what}. Ignorados: ${r.skipped}.`);
  } catch (e) { msg(String(e), true); }
});

// ---------- abas ----------
const tabs = [];              // ordem das abas
const tabsById = new Map();   // id da sessao -> aba
const pending = new Map();    // id -> { chunks, ts }: saidas que chegaram antes da aba ter id
const PENDING_TTL_MS = 60_000;
const PENDING_MAX_CHUNKS = 2000;
function flushPending(tab, id) {
  const entry = pending.get(id);
  if (!entry) return;
  pending.delete(id);
  for (const chunk of entry.chunks) tab.term.write(chunk);
}
function prunePending() {
  const now = Date.now();
  for (const [id, entry] of pending) {
    if (now - entry.ts > PENDING_TTL_MS) pending.delete(id);
  }
}
let activeTab = null;         // null = formulario
let shell = null;             // moldura (trilho, barra da sessao, paleta): ver shell.js

function renderTabs() {
  tabsEl.style.display = tabs.length ? "flex" : "none";
  tabsEl.replaceChildren();
  for (const t of tabs) {
    const el = document.createElement("div");
    el.className = "tab" + (t === activeTab ? " active" : "") + (t.closed ? " closed" : "");
    const label = document.createElement("span");
    label.textContent = (t.logging ? "\u23FA " : "") + t.title;
    const x = document.createElement("button");
    x.type = "button";
    x.textContent = "×";
    x.title = "Fechar aba";
    x.addEventListener("click", (e) => { e.stopPropagation(); closeTab(t); });
    const dot = document.createElement("i");
    dot.className = "state" + (t.closed ? " off" : "");
    el.append(dot, label, x);
    el.addEventListener("click", () => activate(t));
    tabsEl.appendChild(el);
  }
  const plus = document.createElement("button");
  plus.id = "newtab";
  plus.type = "button";
  plus.textContent = "+";
  plus.title = "Nova conexão";
  plus.addEventListener("click", newConnection);
  tabsEl.appendChild(plus);
  updateStatus();
}

// ---------- painel de arquivos (SFTP) ----------
// O que o lado local (dual.js) usa daqui. Getters porque as funcoes vem mais abaixo.
const dualApp = { safeLocalName,
  invoke, humanSize, humanDate, joinPath,
  status: (...a) => fstatus(...a),
  confirm: (...a) => confirmDialog(...a),
  loadFiles: (...a) => loadFiles(...a),
  renderFiles: (...a) => renderFiles(...a),
  uploadItems: (...a) => uploadItems(...a),
  enqueue: (...a) => enqueue(...a),
};
function humanSize(n) {
  if (n < 1024) return `${n} B`;
  const u = ["KB", "MB", "GB", "TB"];
  let i = -1;
  do { n /= 1024; i++; } while (n >= 1024 && i < u.length - 1);
  return `${n.toFixed(n < 10 ? 1 : 0)} ${u[i]}`;
}

function humanDate(ts) {
  if (!ts) return "";
  const d = new Date(ts * 1000);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (v) => String(v).padStart(2, "0");
  return `${pad(d.getDate())}/${pad(d.getMonth() + 1)}/${String(d.getFullYear()).slice(-2)} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function joinPath(dir, name) {
  return dir.endsWith("/") ? dir + name : `${dir}/${name}`;
}

function parentPath(p) {
  const up = p.replace(/\/[^/]*\/?$/, "");
  return up === "" ? "/" : up;
}

function mkBtn(text, title) {
  const b = document.createElement("button");
  b.type = "button";
  b.textContent = text;
  if (title) b.title = title;
  return b;
}

function fstatus(tab, text, isErr = false) {
  tab.fp.status.textContent = text;
  tab.fp.status.className = "fstatus" + (isErr ? " err" : "");
  tab.fp.bar.style.display = "none";
}

function fprogress(tab, name, done, total) {
  const pct = total > 0 ? Math.min(100, Math.floor((done / total) * 100)) : 0;
  tab.fp.status.textContent = `${name}: ${humanSize(done)}${total ? ` / ${humanSize(total)} (${pct}%)` : ""}`;
  tab.fp.status.className = "fstatus";
  tab.fp.bar.style.display = "block";
  tab.fp.bar.firstChild.style.width = `${pct}%`;
}

// ---------- fila de transferencias, historico e toasts ----------
let nextTransfer = 0;
const transferLog = [];
let refreshTransfersModal = null;

function showToast(kind, title, detail, onClick) {
  const box = $("toasts");
  if (!box) return;
  while (box.children.length >= 4) box.firstChild.remove();
  const t = el("div", "toast" + (kind === "err" ? " err" : ""));
  const ic = el("span", "toast-ic", kind === "err" ? "✕" : "✓");
  const body = el("div", "toast-body");
  body.append(el("div", "toast-title", title));
  if (detail) body.append(el("div", "toast-sub", detail));
  const x = el("button", "toast-x", "×");
  x.type = "button";
  const close = () => {
    if (!t.isConnected) return;
    t.classList.add("out");
    setTimeout(() => t.remove(), 350);
  };
  x.addEventListener("click", (e) => { e.stopPropagation(); close(); });
  t.addEventListener("click", () => { close(); if (onClick) onClick(); });
  t.append(ic, body, x);
  box.appendChild(t);
  setTimeout(close, kind === "err" ? 7000 : 3500);
}

function openTransfersModal(scopeTab = null) {
  let filter = "all"; // all | active | done | error
  const back = document.createElement("div");
  back.className = "modal-back";
  const box = document.createElement("div");
  box.className = "modal modal-wide";
  box.setAttribute("role", "dialog");
  box.setAttribute("aria-modal", "true");
  const head = el("div", "form-head");
  const title = el("h3", "", scopeTab ? `Transferências — ${scopeTab.title}` : "Transferências");
  const x = el("button", "iconbtn", "×");
  x.type = "button";
  head.append(title, x);

  const tabsRow = el("div", "tr-tabs");
  const list = el("div", "tr-list");
  const foot = el("div", "modal-btns");
  foot.style.marginTop = "12px";
  const pauseBtn = el("button", "", "Pausar fila");
  pauseBtn.type = "button";
  const cancelAllBtn = el("button", "danger", "Cancelar pendentes");
  cancelAllBtn.type = "button";
  const clearBtn = el("button", "", "Limpar concluídos");
  clearBtn.type = "button";
  const closeBtn = el("button", "primary", "Fechar");
  closeBtn.type = "button";
  foot.append(pauseBtn, cancelAllBtn, clearBtn, closeBtn);
  box.append(head, tabsRow, list, foot);
  back.appendChild(box);
  document.body.appendChild(back);

  const render = () => {
    const items = scopeTab ? transferLog.filter((j) => j.tab === scopeTab) : transferLog;
    const cActive = items.filter((j) => j.state === "running" || j.state === "queued").length;
    const cQueued = items.filter((j) => j.state === "queued").length;
    const cDone = items.filter((j) => j.state === "done").length;
    const cErr = items.filter((j) => j.state === "error").length;

    const targetTab = scopeTab || items.find((j) => j.state === "queued" || j.state === "running" || j.tab?.queuePaused)?.tab || null;
    pauseBtn.hidden = !targetTab || (!cQueued && !targetTab.queuePaused);
    if (targetTab) {
      pauseBtn.textContent = targetTab.queuePaused ? "Retomar fila" : "Pausar fila";
      pauseBtn.className = targetTab.queuePaused ? "primary" : "";
    }
    cancelAllBtn.hidden = !cActive;

    tabsRow.replaceChildren();
    for (const [k, lbl] of [
      ["all", `Todos (${items.length})`],
      ["active", `Em andamento (${cActive})`],
      ["done", `Sucesso (${cDone})`],
      ["error", `Erro (${cErr})`],
    ]) {
      const b = el("button", "pill" + (filter === k ? " on" : ""), lbl);
      b.type = "button";
      b.addEventListener("click", () => { filter = k; render(); });
      tabsRow.appendChild(b);
    }

    const shown = items.filter((j) => {
      if (filter === "active") return j.state === "running" || j.state === "queued";
      if (filter === "done") return j.state === "done";
      if (filter === "error") return j.state === "error";
      return true;
    });

    list.replaceChildren();
    if (!shown.length) {
      list.appendChild(el("div", "telem-sub", "Nenhuma transferência nesta categoria."));
      return;
    }
    for (const j of shown) {
      const row = el("div", "tr-row" + (j.state === "error" ? " err" : ""));
      const stCls = j.state === "done" ? "done" : j.state === "error" ? "err" : j.state === "running" ? "run" : "wait";
      const stTxt = j.state === "done" ? "✓" : j.state === "error" ? "✕" : j.state === "running" ? "↻" : "⏳";
      const pct = j.total > 0 ? Math.min(100, Math.floor((j.done / j.total) * 100)) : 0;
      const info = el("div", "tr-info");
      info.appendChild(el("div", "tr-name", j.label));
      const subText = j.state === "error"
        ? j.error
        : j.state === "running"
          ? `${j.serverName} · ${j.total ? `${pct}% (${humanSize(j.done)} / ${humanSize(j.total)})` : "transferindo…"}`
          : j.state === "done"
            ? `${j.serverName} · concluído (${ago(j.ts)})${j.total ? ` · ${humanSize(j.total)}` : ""}`
            : j.state === "cancelled"
              ? `${j.serverName} · cancelado`
              : `${j.serverName} · pendente na fila`;
      info.appendChild(el("div", "tr-sub", subText));

      const acts = el("div", "tr-acts");
      if (j.state === "running" || j.state === "queued") {
        const cb = el("button", "", "Cancelar");
        cb.type = "button";
        cb.addEventListener("click", () => { cancelJob(j.tab, j); render(); });
        acts.appendChild(cb);
      } else if (j.state === "error" && !j.tab.closed) {
        const rb = el("button", "", "Tentar de novo");
        rb.type = "button";
        rb.addEventListener("click", () => { enqueue(j.tab, j.name, j.label, j.run); render(); });
        acts.appendChild(rb);
      }
      row.append(el("span", `tr-st ${stCls}`, stTxt), info, acts);
      if (j.state === "running") {
        const bar = el("div", "tr-bar");
        const fill = document.createElement("div");
        fill.style.width = `${pct}%`;
        bar.appendChild(fill);
        row.appendChild(bar);
      }
      list.appendChild(row);
    }
  };

  refreshTransfersModal = render;
  const close = () => {
    refreshTransfersModal = null;
    document.removeEventListener("keydown", onKey, true);
    back.remove();
  };
  const onKey = (e) => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); close(); } };
  document.addEventListener("keydown", onKey, true);
  x.addEventListener("click", close);
  closeBtn.addEventListener("click", close);
  back.addEventListener("click", (e) => { if (e.target === back) close(); });
  pauseBtn.addEventListener("click", () => {
    const items = scopeTab ? transferLog.filter((j) => j.tab === scopeTab) : transferLog;
    const targetTab = scopeTab || items.find((j) => j.state === "queued" || j.state === "running" || j.tab?.queuePaused)?.tab;
    if (!targetTab) return;
    targetTab.queuePaused = !targetTab.queuePaused;
    renderQueue(targetTab);
    if (!targetTab.queuePaused) pump(targetTab);
    render();
  });
  cancelAllBtn.addEventListener("click", () => {
    const items = (scopeTab ? transferLog.filter((j) => j.tab === scopeTab) : transferLog)
      .filter((j) => j.state === "queued" || j.state === "running");
    for (const j of items) cancelJob(j.tab, j);
    render();
  });
  clearBtn.addEventListener("click", () => {
    for (let i = transferLog.length - 1; i >= 0; i--) {
      const s = transferLog[i].state;
      if ((s === "done" || s === "cancelled" || s === "error") && (!scopeTab || transferLog[i].tab === scopeTab)) {
        transferLog.splice(i, 1);
      }
    }
    render();
    if (scopeTab) renderQueue(scopeTab);
  });
  render();
}

function enqueue(tab, name, label, run) {
  const job = { tid: ++nextTransfer, tab, serverName: tab.title, name, label, run, state: "queued", done: 0, total: 0, error: "", ts: Date.now(), abort: null };
  tab.queue.push(job);
  transferLog.unshift(job);
  if (transferLog.length > 120) transferLog.length = 120;
  renderQueue(tab);
  pump(tab);
}

async function pump(tab) {
  if (tab.pumping) return;
  tab.pumping = true;
  let any = false;
  for (;;) {
    if (tab.queuePaused) break;
    const job = tab.queue.find((j) => j.state === "queued");
    if (!job) break;
    job.state = "running";
    renderQueue(tab);
    try {
      await job.run(job);
      job.state = "done";
      job.ts = Date.now();
      any = true;
      showToast("ok", `${job.name} concluído`, `${tab.title}${job.total ? ` · ${humanSize(job.total)}` : ""}`, () => openTransfersModal(tab));
      logActivity("sftp", job.name, `Transferido · ${tab.title}`);
    } catch (e) {
      const m = e instanceof Error ? e.message : String(e);
      job.state = /cancelad|abort/i.test(m) ? "cancelled" : "error";
      job.error = m;
      job.ts = Date.now();
      if (job.state === "error") {
        showToast("err", `Erro ao transferir ${job.name}`, m, () => openTransfersModal(tab));
      }
    }
    renderQueue(tab);
    if (job.state !== "error") setTimeout(() => dropJob(tab, job), 3500);
  }
  tab.pumping = false;
  if (any && tab.cwd) await loadFiles(tab, tab.cwd);
  if (any && tab.dual) await loadLocal(tab, dualApp, tab.local_.path);
}

function dropJob(tab, job) {
  const i = tab.queue.indexOf(job);
  if (i >= 0) tab.queue.splice(i, 1);
  renderQueue(tab);
}

function cancelJob(tab, job) {
  if (job.state === "queued") { job.state = "cancelled"; dropJob(tab, job); return; }
  if (job.state !== "running") return dropJob(tab, job); // concluido/erro: so dispensa
  if (isTauri) invoke("transfer_cancel", { transferId: job.tid }).catch(() => {});
  else if (job.abort) job.abort.abort();
}

function renderQueue(tab) {
  if (homeReady && !activeTab) renderLive();
  if (refreshTransfersModal) refreshTransfersModal();
  if (tab.fp.trBtn) {
    const mine = transferLog.filter((j) => j.tab === tab);
    const active = mine.filter((j) => j.state === "running" || j.state === "queued").length;
    const errs = mine.filter((j) => j.state === "error").length;
    tab.fp.trBtn.textContent = tab.queuePaused
      ? `Transferências (Pausado · ${active})`
      : active
        ? `Transferências (${active})`
        : errs
          ? `Transferências (${errs} erro${errs > 1 ? "s" : ""})`
          : mine.length
            ? `Transferências (${mine.length})`
            : "Transferências";
    tab.fp.trBtn.style.color = errs ? "var(--danger)" : active ? "var(--accent)" : "";
  }
  const box = tab.fp.queue;
  box.replaceChildren();
  box.style.display = tab.queue.length ? "block" : "none";
  for (const j of tab.queue) {
    const row = document.createElement("div");
    row.className = "fq-row" + (j.state === "error" ? " err" : "");
    row.style.cursor = "pointer";
    row.title = "Clique para ver detalhes das transferências";
    row.addEventListener("click", () => openTransfersModal(tab));
    const label = document.createElement("span");
    label.className = "fq-name";
    label.textContent = j.label;
    const info = document.createElement("span");
    info.className = "fq-info";
    const pct = j.total > 0 ? Math.min(100, Math.floor((j.done / j.total) * 100)) : 0;
    info.textContent = {
      queued: "na fila",
      running: j.total ? `${pct}% · ${humanSize(j.done)}/${humanSize(j.total)}` : "enviando…",
      done: "concluído",
      cancelled: "cancelado",
      error: j.error,
    }[j.state];
    info.title = j.error || "";
    const x = mkBtn(j.state === "running" || j.state === "queued" ? "Cancelar" : "✕", j.state === "error" ? "Dispensar" : "Cancelar");
    x.addEventListener("click", (e) => { e.stopPropagation(); cancelJob(tab, j); });
    row.append(label, info, x);
    if (j.state === "running") {
      const bar = document.createElement("div");
      bar.className = "fq-bar";
      const fill = document.createElement("div");
      fill.style.width = `${pct}%`;
      bar.appendChild(fill);
      row.appendChild(bar);
    }
    box.appendChild(row);
  }
}

// Envia arquivos/pastas para a pasta atual (desktop: caminhos locais; web: objetos File).
async function uploadItems(tab, items) {
  if (tab.id === null || !tab.cwd) return;
  const dir = tab.cwd;
  const existing = new Set(tab.entries.map((e) => e.name));
  const conflicts = items.filter((it) => existing.has(isTauri ? it.split(/[\\/]/).pop() : it.name)).length;
  let replaceAll = false;
  for (const it of items) {
    const name = isTauri ? it.split(/[\\/]/).pop() : it.name;
    if (!replaceAll && existing.has(name)) {
      const go = await confirmDialog(
        "Substituir arquivo",
        `"${name}" já existe nesta pasta. Substituir?`,
        "Substituir",
        true,
        false,
        conflicts > 1 ? `Substituir todos (${conflicts})` : null
      );
      if (!go) continue;
      if (go === "all") replaceAll = true;
    }
    enqueue(tab, name, `\u2B06 ${name}`, async (job) => {
      if (isTauri) {
        await invoke("sftp_upload", { id: tab.id, local: it, remoteDir: dir, transferId: job.tid });
      } else {
        job.abort = new AbortController();
        const q = new URLSearchParams({ id: tab.id, dir, name });
        const r = await fetch(`/api/upload?${q}`, {
          method: "POST",
          headers: { Authorization: `Bearer ${webToken()}` },
          body: it,
          signal: job.abort.signal,
        });
        if (!r.ok) throw new Error(await r.text());
      }
    });
  }
}

function buildFilesPanel(tab) {
  const el = document.createElement("div");
  el.className = "files";
  const savedW = Number(localStorage.getItem("acessh_files_width") || 0);
  if (savedW >= 260) el.style.width = `${savedW}px`;
  const resizer = document.createElement("div");
  resizer.className = "fresize";
  resizer.title = "Arraste para redimensionar (duplo clique para restaurar)";
  resizer.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || tab.ftp) return;
    e.preventDefault();
    resizer.setPointerCapture(e.pointerId);
    resizer.classList.add("on");
    document.body.style.userSelect = "none";
    document.body.style.cursor = "col-resize";
    const startX = e.clientX;
    const startW = el.getBoundingClientRect().width;
    const onMove = (ev) => {
      const maxW = Math.max(480, Math.floor((tab.el.clientWidth || window.innerWidth) * 0.75));
      const w = Math.max(260, Math.min(maxW, Math.round(startW + (startX - ev.clientX))));
      el.style.width = `${w}px`;
      localStorage.setItem("acessh_files_width", String(w));
    };
    const onUp = () => {
      resizer.classList.remove("on");
      document.body.style.userSelect = "";
      document.body.style.cursor = "";
      resizer.removeEventListener("pointermove", onMove);
      resizer.removeEventListener("pointerup", onUp);
      resizer.removeEventListener("pointercancel", onUp);
      if (tab.fit) requestAnimationFrame(() => tab.fit.fit());
    };
    resizer.addEventListener("pointermove", onMove);
    resizer.addEventListener("pointerup", onUp);
    resizer.addEventListener("pointercancel", onUp);
  });
  resizer.addEventListener("dblclick", () => {
    el.style.width = "";
    localStorage.removeItem("acessh_files_width");
    if (tab.fit) requestAnimationFrame(() => tab.fit.fit());
  });
  const head = document.createElement("div");
  head.className = "fhead";
  const up = mkBtn("↑", "Pasta acima");
  const refresh = mkBtn("⟳", "Atualizar");
  const upload = mkBtn("Enviar", "Enviar arquivos para esta pasta");
  const mk = mkBtn("Nova pasta");
  head.append(up, refresh, upload);
  if (isTauri) {
    const upDir = mkBtn("Enviar pasta", "Enviar uma pasta inteira para esta pasta");
    upDir.addEventListener("click", async () => {
      try {
        const dir = await open({ multiple: false, directory: true, title: "Escolha a pasta para enviar" });
        if (!dir) return;
        await uploadItems(tab, [dir]);
      } catch (e) { fstatus(tab, String(e), true); }
    });
    const cmpDir = mkBtn("Comparar pasta", "Comparar esta pasta do servidor com uma pasta local");
    cmpDir.addEventListener("click", () => openFolderCompareModal(tab));
    head.append(upDir, cmpDir);
  }
  head.append(mk);
  if (isTauri) {
    const dual = mkBtn("Dois painéis", "Mostrar este computador ao lado do servidor");
    dual.addEventListener("click", () => {
      toggleDual(tab, dualApp);
      dual.classList.toggle("on", tab.dual);
    });
    head.append(dual);
  }
  const trBtn = mkBtn("Transferências", "Ver transferências em andamento, concluídas e com erro");
  trBtn.addEventListener("click", () => openTransfersModal(tab));
  head.append(trBtn);
  const path = document.createElement("div");
  path.className = "fpath";
  const pathRow = document.createElement("div");
  pathRow.className = "fpathrow";
  const favStar = document.createElement("button");
  favStar.type = "button";
  favStar.className = "fstar";
  favStar.addEventListener("click", () => toggleFavPath(tab));
  pathRow.append(favStar, path);
  const favBar = document.createElement("div");
  favBar.className = "ffavs";
  favBar.style.display = "none";
  const filterRow = document.createElement("div");
  filterRow.className = "ffilter";
  const filterInput = document.createElement("input");
  filterInput.type = "search";
  filterInput.placeholder = "Filtrar nesta pasta…";
  filterInput.addEventListener("input", () => {
    tab.fileFilter = filterInput.value;
    tab.lastCheckedIdx = -1;
    renderFiles(tab);
  });
  filterInput.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && filterInput.value) {
      e.stopPropagation();
      filterInput.value = "";
      tab.fileFilter = "";
      tab.lastCheckedIdx = -1;
      renderFiles(tab);
    }
  });
  filterRow.appendChild(filterInput);
  const mkrow = document.createElement("div");
  mkrow.className = "fmk";
  const mkinput = document.createElement("input");
  mkinput.placeholder = "Nome da nova pasta";
  const mkok = mkBtn("Criar");
  mkrow.append(mkinput, mkok);
  const selBar = document.createElement("div");
  selBar.className = "fsel";
  const selAllChk = document.createElement("input");
  selAllChk.type = "checkbox";
  selAllChk.className = "fchk";
  selAllChk.title = "Selecionar todos";
  const selInfo = document.createElement("span");
  selInfo.className = "fsel-info";
  const selDl = mkBtn("Baixar", "Baixar todos os selecionados");
  const selDel = mkBtn("Excluir", "Excluir todos os selecionados");
  selDel.className = "danger";
  const selClr = mkBtn("×", "Limpar seleção");
  selBar.append(selAllChk, selInfo, selDl, selDel, selClr);
  const colsBar = document.createElement("div");
  colsBar.className = "fcols";
  const mkCol = (key, label, cls) => {
    const b = document.createElement("button");
    b.type = "button";
    b.className = `fcol ${cls}`;
    b.dataset.key = key;
    b.dataset.label = label;
    b.textContent = label;
    b.addEventListener("click", () => {
      if (tab.fileSort.by === key) {
        tab.fileSort.dir = tab.fileSort.dir === "asc" ? "desc" : "asc";
      } else {
        tab.fileSort = { by: key, dir: key === "name" ? "asc" : "desc" };
      }
      tab.lastCheckedIdx = -1;
      renderFiles(tab);
    });
    return b;
  };
  const colsLead = document.createElement("span");
  colsLead.className = "fcols-lead";
  const colName = mkCol("name", "Nome", "fcol-name");
  const colDate = mkCol("modified", "Data", "fcol-date");
  const colSize = mkCol("size", "Tamanho", "fcol-size");
  const colsActs = document.createElement("span");
  colsActs.className = "fcols-acts";
  colsBar.append(colsLead, colName, colDate, colSize, colsActs);
  const listWrap = document.createElement("div");
  listWrap.className = "flist";
  const list = document.createElement("div");
  list.className = "flist-body";
  listWrap.append(colsBar, list);
  const bar = document.createElement("div");
  bar.className = "fbar";
  bar.appendChild(document.createElement("div"));
  const status = document.createElement("div");
  status.className = "fstatus";
  const webFile = document.createElement("input"); // seletor de arquivos no modo web
  webFile.type = "file";
  webFile.multiple = true;
  webFile.hidden = true;
  const queue = document.createElement("div");
  queue.className = "fq";
  queue.style.display = "none";
  el.append(resizer, head, pathRow, favBar, filterRow, mkrow, selBar, listWrap, queue, bar, status, webFile);
  tab.selectedFiles = new Set();
  tab.lastCheckedIdx = -1;
  tab.fileSort = { by: "name", dir: "asc" };
  tab.fileFilter = "";
  tab.fp = { el, path, favStar, favBar, filterInput, colsBar, list, status, bar, queue, trBtn, selBar, selAllChk, selInfo, selDl, selDel };

  selAllChk.addEventListener("change", () => {
    tab.selectedFiles.clear();
    if (selAllChk.checked) for (const f of visibleEntries(tab)) tab.selectedFiles.add(f.name);
    renderFiles(tab);
  });
  selClr.addEventListener("click", () => {
    tab.selectedFiles.clear();
    tab.lastCheckedIdx = -1;
    renderFiles(tab);
  });
  selDl.addEventListener("click", async () => {
    const picked = tab.entries.filter((f) => tab.selectedFiles.has(f.name));
    if (!picked.length) return;
    if (!isTauri) {
      for (const f of picked.filter((x) => !x.is_dir)) {
        try {
          const remote = joinPath(tab.cwd, f.name);
          const ticket = await invoke("download_ticket", { id: tab.id, remote });
          const a = document.createElement("a");
          a.href = `/api/download?ticket=${encodeURIComponent(ticket)}`;
          a.download = f.name;
          a.click();
        } catch (e) { fstatus(tab, String(e), true); }
      }
      return;
    }
    try {
      const dest = await open({ multiple: false, directory: true, title: `Onde salvar ${picked.length} itens?` });
      if (!dest) return;
      const sep = dest.includes("\\") ? "\\" : "/";
      for (const f of picked) {
        const remote = joinPath(tab.cwd, f.name);
        if (!safeLocalName(f.name)) { fstatus(tab, `Nome recusado (sairia da pasta escolhida): ${f.name}`, true); continue; }
        if (f.is_dir) {
          enqueue(tab, f.name, `\u2B07 ${f.name}/`, (job) =>
            invoke("sftp_download_dir", { id: tab.id, remote, localParent: dest, transferId: job.tid }));
        } else {
          const local = dest.endsWith(sep) ? dest + f.name : dest + sep + f.name;
          enqueue(tab, f.name, `\u2B07 ${f.name}`, (job) =>
            invoke("sftp_download", { id: tab.id, remote, local, transferId: job.tid }));
        }
      }
      tab.selectedFiles.clear();
      renderFiles(tab);
    } catch (e) { fstatus(tab, String(e), true); }
  });
  selDel.addEventListener("click", async () => {
    const picked = tab.entries.filter((f) => tab.selectedFiles.has(f.name));
    if (!picked.length) return;
    const dirs = picked.filter((f) => f.is_dir).length;
    const extra = dirs ? ` (inclui ${pl(dirs, "pasta", "pastas")} com todo o conteúdo)` : "";
    const ok = await confirmDialog(
      "Excluir selecionados",
      `Excluir ${pl(picked.length, "item", "itens")}${extra}? Essa ação não pode ser desfeita.`,
      `Excluir (${picked.length})`,
      true,
      true
    );
    if (!ok) return;
    let errs = 0;
    for (let i = 0; i < picked.length; i++) {
      const f = picked[i];
      fstatus(tab, `Excluindo ${i + 1}/${picked.length}: ${f.name}…`);
      try {
        await invoke("sftp_remove", { id: tab.id, path: joinPath(tab.cwd, f.name), isDir: f.is_dir });
      } catch (e) {
        errs++;
        showToast("err", `Erro ao excluir ${f.name}`, String(e));
      }
    }
    tab.selectedFiles.clear();
    tab.lastCheckedIdx = -1;
    await loadFiles(tab, tab.cwd);
    if (!errs) showToast("ok", `${pl(picked.length, "item excluído", "itens excluídos")}`, tab.title);
  });
  webFile.addEventListener("change", () => {
    const files = [...webFile.files];
    webFile.value = "";
    if (files.length) uploadItems(tab, files);
  });
  if (!isTauri) { // arrastar e soltar no modo web
    el.addEventListener("dragover", (e) => e.preventDefault());
    el.addEventListener("drop", (e) => {
      e.preventDefault();
      const files = [...e.dataTransfer.files];
      if (files.length) uploadItems(tab, files);
    });
  }

  up.addEventListener("click", () => { tab.selectedFiles.clear(); tab.lastCheckedIdx = -1; if (tab.cwd) loadFiles(tab, parentPath(tab.cwd)); });
  refresh.addEventListener("click", () => loadFiles(tab, tab.cwd));
  mk.addEventListener("click", () => {
    mkrow.style.display = mkrow.style.display === "flex" ? "none" : "flex";
    mkinput.focus();
  });
  const doMk = async () => {
    const name = mkinput.value.trim();
    if (!name) return;
    try {
      await invoke("sftp_mkdir", { id: tab.id, dir: tab.cwd, name });
      mkinput.value = "";
      mkrow.style.display = "none";
      await loadFiles(tab, tab.cwd);
    } catch (e) { fstatus(tab, String(e), true); }
  };
  mkok.addEventListener("click", doMk);
  mkinput.addEventListener("keydown", (e) => { if (e.key === "Enter") doMk(); });
  upload.addEventListener("click", async () => {
    if (!isTauri) return webFile.click();
    try {
      let picked = await open({ multiple: true, directory: false, title: "Escolha arquivos para enviar" });
      if (!picked) return;
      if (!Array.isArray(picked)) picked = [picked];
      await uploadItems(tab, picked);
    } catch (e) { fstatus(tab, String(e), true); }
  });
}


// ---------- editor de arquivos de texto ----------
let editorOpen = false;

async function openEditor(tab, f) {
  if (editorOpen) return;
  const remote = joinPath(tab.cwd, f.name);
  fstatus(tab, `Abrindo ${f.name}…`);
  let file;
  try {
    file = await invoke("sftp_read_text", { id: tab.id, path: remote });
  } catch (e) { return fstatus(tab, String(e), true); }
  fstatus(tab, "");
  editorOpen = true;

  const crlf = file.content.includes("\r\n"); // preserva o fim de linha original
  const back = document.createElement("div");
  back.className = "modal-back";
  const box = document.createElement("div");
  box.className = "editor";
  const head = document.createElement("div");
  head.className = "editor-head";
  const title = document.createElement("span");
  title.className = "editor-title";
  title.textContent = remote;
  const state = document.createElement("span");
  state.className = "editor-state";
  const save_ = document.createElement("button");
  save_.type = "button";
  save_.className = "primary";
  save_.textContent = "Salvar";
  const cmp = document.createElement("button");
  cmp.type = "button";
  cmp.textContent = "Comparar com local";
  cmp.addEventListener("click", () => compareWithLocal(tab, f, ta.value));
  const reload = document.createElement("button");
  reload.type = "button";
  reload.textContent = "Recarregar";
  const close = document.createElement("button");
  close.type = "button";
  close.textContent = "Fechar";
  head.append(title, state, cmp, reload, save_, close);
  const ta = document.createElement("textarea");
  ta.className = "editor-text";
  ta.spellcheck = false;
  ta.value = file.content;
  const foot = document.createElement("div");
  foot.className = "editor-foot";
  box.append(head, ta, foot);
  back.appendChild(box);
  document.body.appendChild(back);
  ta.focus();

  let saved = ta.value;
  let modified = file.modified;
  const dirty = () => ta.value !== saved;
  const refresh = () => {
    state.textContent = dirty() ? "● não salvo" : "";
    foot.textContent = `${ta.value.split("\n").length} linhas${crlf ? " · CRLF" : ""} · UTF-8`;
  };
  refresh();
  ta.addEventListener("input", refresh);

  const doSave = async () => {
    try {
      const text = crlf ? ta.value.replace(/\n/g, "\r\n") : ta.value;
      modified = await invoke("sftp_write_text", {
        id: tab.id, path: remote, content: text, expectedModified: modified,
      });
      saved = ta.value;
      refresh();
      foot.textContent = "Salvo. " + foot.textContent;
    } catch (e) { foot.textContent = `Erro ao salvar: ${e}`; }
  };
  const doClose = async () => {
    if (dirty() && !(await confirmDialog("Descartar alterações", "Há alterações não salvas. Fechar mesmo assim?", "Descartar", true))) return;
    back.remove();
    editorOpen = false;
    loadFiles(tab, tab.cwd);
  };
  const doReload = async () => {
    if (dirty() && !(await confirmDialog("Recarregar", "Isso descarta as alterações não salvas. Continuar?", "Recarregar", true))) return;
    try {
      const fresh = await invoke("sftp_read_text", { id: tab.id, path: remote });
      ta.value = fresh.content;
      saved = fresh.content;
      modified = fresh.modified;
      refresh();
    } catch (e) { foot.textContent = String(e); }
  };
  save_.addEventListener("click", doSave);
  close.addEventListener("click", doClose);
  reload.addEventListener("click", doReload);
  ta.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") { e.preventDefault(); doSave(); }
    else if (e.key === "Escape") { e.preventDefault(); doClose(); }
    else if (e.key === "Tab") { e.preventDefault(); ta.setRangeText("\t", ta.selectionStart, ta.selectionEnd, "end"); refresh(); }
  });
}

// ---------- comparador de arquivos e pastas (Diff Local <-> Remoto) ----------
function computeLineDiff(remoteText, localText) {
  const a = remoteText.replace(/\r\n/g, "\n").split("\n");
  const b = localText.replace(/\r\n/g, "\n").split("\n");
  // Trim prefixo/sufixo comum para manter LCS rapido mesmo em arquivos grandes
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length - 1;
  let endB = b.length - 1;
  while (endA >= start && endB >= start && a[endA] === b[endB]) { endA--; endB--; }

  const out = [];
  for (let i = 0; i < start; i++) out.push({ type: "ctx", la: i + 1, lb: i + 1, text: a[i] });

  const midA = a.slice(start, endA + 1);
  const midB = b.slice(start, endB + 1);
  if (midA.length * midB.length > 2_000_000) {
    for (let i = 0; i < midA.length; i++) out.push({ type: "del", la: start + i + 1, lb: "", text: midA[i] });
    for (let j = 0; j < midB.length; j++) out.push({ type: "add", la: "", lb: start + j + 1, text: midB[j] });
  } else {
    const m = midA.length;
    const n = midB.length;
    const dp = Array.from({ length: m + 1 }, () => new Uint32Array(n + 1));
    for (let i = m - 1; i >= 0; i--) {
      for (let j = n - 1; j >= 0; j--) {
        dp[i][j] = midA[i] === midB[j] ? 1 + dp[i + 1][j + 1] : Math.max(dp[i + 1][j], dp[i][j + 1]);
      }
    }
    let i = 0;
    let j = 0;
    while (i < m && j < n) {
      if (midA[i] === midB[j]) {
        out.push({ type: "ctx", la: start + i + 1, lb: start + j + 1, text: midA[i] });
        i++; j++;
      } else if (dp[i + 1][j] >= dp[i][j + 1]) {
        out.push({ type: "del", la: start + i + 1, lb: "", text: midA[i] });
        i++;
      } else {
        out.push({ type: "add", la: "", lb: start + j + 1, text: midB[j] });
        j++;
      }
    }
    while (i < m) { out.push({ type: "del", la: start + i + 1, lb: "", text: midA[i] }); i++; }
    while (j < n) { out.push({ type: "add", la: "", lb: start + j + 1, text: midB[j] }); j++; }
  }

  for (let k = 1; endA + k < a.length; k++) {
    out.push({ type: "ctx", la: endA + k + 1, lb: endB + k + 1, text: a[endA + k] });
  }
  return out;
}

function showDiffModal(tab, remotePath, remoteContent, localName, localContent, onUploadLocal = null) {
  const rows = computeLineDiff(remoteContent, localContent);
  const adds = rows.filter((r) => r.type === "add").length;
  const dels = rows.filter((r) => r.type === "del").length;
  let onlyChanges = false;

  const back = document.createElement("div");
  back.className = "modal-back";
  const box = document.createElement("div");
  box.className = "modal diff-modal";
  box.setAttribute("role", "dialog");
  box.setAttribute("aria-modal", "true");

  const head = el("div", "form-head");
  const h = el("h3", "", `Comparar: ${remotePath.split("/").pop()} (Remoto ↔ ${localName})`);
  const x = el("button", "iconbtn", "×");
  x.type = "button";
  head.append(h, x);

  const summary = el("div", "diff-summary");
  const counts = el("div", "diff-counts");
  if (!adds && !dels) {
    counts.appendChild(el("span", "diff-add", "✓ Arquivos idênticos"));
  } else {
    counts.append(
      el("span", "diff-add", `+${adds} no local`),
      el("span", "diff-del", `-${dels} no servidor`)
    );
  }
  const toggleBtn = el("button", "pill", "Só alterações");
  toggleBtn.type = "button";
  summary.append(counts, toggleBtn);

  const view = el("div", "diff-view");
  const renderRows = () => {
    view.replaceChildren();
    const list = onlyChanges ? rows.filter((r) => r.type !== "ctx") : rows;
    if (!list.length) {
      view.appendChild(el("div", "telem-sub", "Nenhuma diferença encontrada."));
      return;
    }
    const frag = document.createDocumentFragment();
    for (const r of list) {
      const line = el("div", `diff-line ${r.type}`);
      const sig = r.type === "add" ? "+" : r.type === "del" ? "-" : " ";
      line.append(el("span", "ln", String(r.la)), el("span", "ln", String(r.lb)), el("span", "", sig), el("span", "", r.text));
      frag.appendChild(line);
    }
    view.appendChild(frag);
  };

  const foot = el("div", "modal-btns");
  foot.style.marginTop = "12px";
  if ((adds || dels) && onUploadLocal) {
    const pushBtn = el("button", "primary", "Enviar local para o servidor");
    pushBtn.type = "button";
    pushBtn.addEventListener("click", async () => {
      if (!(await confirmDialog("Sobrescrever no servidor", `Enviar "${localName}" para substituir "${remotePath}"?`, "Enviar", true))) return;
      close();
      await onUploadLocal();
    });
    foot.appendChild(pushBtn);
  }
  const closeBtn = el("button", "", "Fechar");
  closeBtn.type = "button";
  foot.appendChild(closeBtn);
  box.append(head, summary, view, foot);
  back.appendChild(box);
  document.body.appendChild(back);

  const close = () => { document.removeEventListener("keydown", onKey, true); back.remove(); };
  const onKey = (e) => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); close(); } };
  document.addEventListener("keydown", onKey, true);
  x.addEventListener("click", close);
  closeBtn.addEventListener("click", close);
  back.addEventListener("click", (e) => { if (e.target === back) close(); });
  toggleBtn.addEventListener("click", () => {
    onlyChanges = !onlyChanges;
    toggleBtn.classList.toggle("on", onlyChanges);
    renderRows();
  });
  renderRows();
}

async function compareWithLocal(tab, f, overrideRemoteContent = null) {
  const remotePath = joinPath(tab.cwd, f.name);
  let localName = "";
  let localContent = "";
  let localPath = null;
  let webFileObj = null;

  if (isTauri) {
    try {
      localPath = await open({ multiple: false, directory: false, title: `Comparar "${f.name}" com arquivo local` });
      if (!localPath) return;
      localName = localPath.split(/[\\/]/).pop();
      fstatus(tab, `Comparando ${f.name}…`);
      localContent = await invoke("local_read_text", { path: localPath });
    } catch (e) { return fstatus(tab, String(e), true); }
  } else {
    const inp = document.createElement("input");
    inp.type = "file";
    const picked = await new Promise((resolve) => {
      inp.onchange = () => resolve(inp.files?.[0] || null);
      inp.click();
    });
    if (!picked) return;
    webFileObj = picked;
    localName = picked.name;
    if (picked.size > 2 * 1024 * 1024) return fstatus(tab, "arquivo local maior que 2 MB", true);
    localContent = await picked.text();
  }

  let remoteContent = overrideRemoteContent;
  if (remoteContent === null) {
    try {
      const rf = await invoke("sftp_read_text", { id: tab.id, path: remotePath });
      remoteContent = rf.content;
    } catch (e) { return fstatus(tab, String(e), true); }
  }
  fstatus(tab, "");

  showDiffModal(tab, remotePath, remoteContent, localName, localContent, async () => {
    if (isTauri && localPath) {
      enqueue(tab, f.name, `⬆ ${f.name}`, (job) =>
        invoke("sftp_upload", { id: tab.id, local: localPath, remoteDir: tab.cwd, transferId: job.tid }));
    } else if (webFileObj) {
      enqueue(tab, f.name, `⬆ ${f.name}`, async (job) => {
        job.abort = new AbortController();
        const q = new URLSearchParams({ id: tab.id, dir: tab.cwd, name: f.name });
        const r = await fetch(`/api/upload?${q}`, {
          method: "POST",
          headers: { Authorization: `Bearer ${webToken()}` },
          body: webFileObj,
          signal: job.abort.signal,
        });
        if (!r.ok) throw new Error(await r.text());
      });
    }
  });
}

async function openFolderCompareModal(tab) {
  if (!isTauri || !tab.cwd) return;
  let localDir = null;
  let localEntries = [];
  try {
    localDir = await open({ multiple: false, directory: true, title: `Comparar "${tab.cwd}" com pasta local` });
    if (!localDir) return;
    fstatus(tab, "Comparando pastas…");
    localEntries = await invoke("local_list_dir", { path: localDir });
  } catch (e) { return fstatus(tab, String(e), true); }
  fstatus(tab, "");

  const sep = localDir.includes("\\") ? "\\" : "/";
  const joinLocal = (n) => (localDir.endsWith(sep) ? localDir + n : localDir + sep + n);
  const remoteMap = new Map(tab.entries.map((e) => [e.name, e]));
  const localMap = new Map(localEntries.map((e) => [e.name, e]));
  const names = [...new Set([...localMap.keys(), ...remoteMap.keys()])].sort((a, b) => a.localeCompare(b, "pt-BR"));
  const items = names.map((name) => {
    const l = localMap.get(name);
    const r = remoteMap.get(name);
    let status = "same";
    if (l && !r) status = "local";
    else if (!l && r) status = "remote";
    else if (l.is_dir !== r.is_dir || (!l.is_dir && l.size !== r.size)) status = "diff";
    return { name, l, r, status };
  });

  let filter = "changed"; // all | changed | local | remote | same
  const back = document.createElement("div");
  back.className = "modal-back";
  const box = document.createElement("div");
  box.className = "modal diff-modal";
  box.setAttribute("role", "dialog");
  box.setAttribute("aria-modal", "true");

  const head = el("div", "form-head");
  head.append(el("h3", "", `Comparar pasta — ${tab.cwd}`), (() => { const b = el("button", "iconbtn", "×"); b.type = "button"; b.addEventListener("click", close); return b; })());
  const sub = el("div", "telem-sub", `Local: ${localDir}`);
  sub.style.marginBottom = "10px";

  const tabsRow = el("div", "tr-tabs");
  const list = el("div", "tr-list");
  const foot = el("div", "modal-btns");
  foot.style.marginTop = "12px";

  const sendChanged = items.filter((x) => x.status === "local" || x.status === "diff");
  if (sendChanged.length) {
    const sendAllBtn = el("button", "primary", `Enviar novos e diferentes (${sendChanged.length})`);
    sendAllBtn.type = "button";
    sendAllBtn.addEventListener("click", () => {
      for (const it of sendChanged) {
        const lp = joinLocal(it.name);
        enqueue(tab, it.name, `⬆ ${it.name}`, (job) =>
          invoke("sftp_upload", { id: tab.id, local: lp, remoteDir: tab.cwd, transferId: job.tid }));
      }
      close();
    });
    foot.appendChild(sendAllBtn);
  }
  const closeBtn = el("button", "", "Fechar");
  closeBtn.type = "button";
  closeBtn.addEventListener("click", close);
  foot.appendChild(closeBtn);
  box.append(head, sub, tabsRow, list, foot);
  back.appendChild(box);
  document.body.appendChild(back);

  function close() { document.removeEventListener("keydown", onKey, true); back.remove(); }
  const onKey = (e) => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); close(); } };
  document.addEventListener("keydown", onKey, true);
  back.addEventListener("click", (e) => { if (e.target === back) close(); });

  const render = () => {
    const cChanged = items.filter((x) => x.status === "local" || x.status === "diff").length;
    const cLocal = items.filter((x) => x.status === "local").length;
    const cRemote = items.filter((x) => x.status === "remote").length;
    const cSame = items.filter((x) => x.status === "same").length;
    tabsRow.replaceChildren();
    for (const [k, lbl] of [
      ["changed", `Novos/Diferentes (${cChanged})`],
      ["all", `Todos (${items.length})`],
      ["local", `Só no local (${cLocal})`],
      ["remote", `Só no servidor (${cRemote})`],
      ["same", `Iguais (${cSame})`],
    ]) {
      const b = el("button", "pill" + (filter === k ? " on" : ""), lbl);
      b.type = "button";
      b.addEventListener("click", () => { filter = k; render(); });
      tabsRow.appendChild(b);
    }

    const shown = items.filter((x) => filter === "all" || (filter === "changed" ? (x.status === "local" || x.status === "diff") : x.status === filter));
    list.replaceChildren();
    if (!shown.length) {
      list.appendChild(el("div", "telem-sub", "Nenhum item nesta categoria."));
      return;
    }
    for (const it of shown) {
      const row = el("div", "tr-row");
      const badgeTxt = { local: "Só no local", remote: "Só no servidor", diff: "Diferente", same: "Igual" }[it.status];
      const badge = el("span", `cmp-badge ${it.status}`, badgeTxt);
      const info = el("div", "tr-info");
      const isDir = it.l?.is_dir || it.r?.is_dir;
      info.appendChild(el("div", "tr-name", (isDir ? "📁 " : "") + it.name));
      const fmtSide = (e) => {
        if (!e) return "—";
        const sz = e.is_dir ? "pasta" : humanSize(e.size);
        const dt = humanDate(e.modified);
        return dt ? `${sz} (${dt})` : sz;
      };
      let newer = "";
      if (it.l?.modified && it.r?.modified && Math.abs(it.l.modified - it.r.modified) > 2) {
        newer = it.l.modified > it.r.modified ? " · local mais novo" : " · servidor mais novo";
      }
      info.appendChild(el("div", "tr-sub", `Local: ${fmtSide(it.l)} · Servidor: ${fmtSide(it.r)}${newer}`));

      const acts = el("div", "tr-acts");
      if (it.l && it.r && !isDir) {
        const diffBtn = el("button", "", "Diff");
        diffBtn.type = "button";
        diffBtn.addEventListener("click", async () => {
          try {
            const lp = joinLocal(it.name);
            const lc = await invoke("local_read_text", { path: lp });
            const rp = joinPath(tab.cwd, it.name);
            const rf = await invoke("sftp_read_text", { id: tab.id, path: rp });
            showDiffModal(tab, rp, rf.content, it.name, lc, async () => {
              enqueue(tab, it.name, `⬆ ${it.name}`, (job) =>
                invoke("sftp_upload", { id: tab.id, local: lp, remoteDir: tab.cwd, transferId: job.tid }));
            });
          } catch (e) { statusNote(String(e)); }
        });
        acts.appendChild(diffBtn);
      }
      if (it.status === "local" || it.status === "diff") {
        const upBtn = el("button", "", "Enviar");
        upBtn.type = "button";
        upBtn.addEventListener("click", () => {
          const lp = joinLocal(it.name);
          enqueue(tab, it.name, `⬆ ${it.name}`, (job) =>
            invoke("sftp_upload", { id: tab.id, local: lp, remoteDir: tab.cwd, transferId: job.tid }));
        });
        acts.appendChild(upBtn);
      }
      row.append(badge, info, acts);
      list.appendChild(row);
    }
  };
  render();
}

function updateSelBar(tab) {
  const { selBar, selAllChk, selInfo, selDl, selDel } = tab.fp;
  const valid = new Set(tab.entries.map((e) => e.name));
  for (const n of [...tab.selectedFiles]) if (!valid.has(n)) tab.selectedFiles.delete(n);
  const n = tab.selectedFiles.size;
  selBar.classList.toggle("on", n > 0);
  if (n > 0) {
    selAllChk.checked = n === tab.entries.length && tab.entries.length > 0;
    selAllChk.indeterminate = n > 0 && n < tab.entries.length;
    selInfo.textContent = pl(n, "selecionado", "selecionados");
    selDl.textContent = `Baixar (${n})`;
    selDel.textContent = `Excluir (${n})`;
  }
}

function visibleEntries(tab) {
  const { by, dir } = tab.fileSort || { by: "name", dir: "asc" };
  const q = (tab.fileFilter || "").trim().toLowerCase();
  const base = q ? tab.entries.filter((e) => e.name.toLowerCase().includes(q)) : tab.entries;
  const mul = dir === "asc" ? 1 : -1;
  return [...base].sort((a, b) => {
    if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
    let cmp = 0;
    if (by === "modified") {
      cmp = (a.modified ?? 0) - (b.modified ?? 0);
    } else if (by === "size") {
      cmp = (a.size ?? 0) - (b.size ?? 0);
    } else {
      cmp = a.name.localeCompare(b.name, "pt-BR", { sensitivity: "base" });
    }
    if (cmp !== 0) return cmp * mul;
    return a.name.localeCompare(b.name, "pt-BR", { sensitivity: "base" });
  });
}

// Caminhos favoritos: guardados por servidor nas preferencias (banco SQLite).
function favKey(tab) { return `pathfavs:${(tab.host && tab.host.name) || tab.title || ""}`; }
function getFavPaths(tab) {
  try {
    const v = JSON.parse(getPref(favKey(tab), "[]"));
    return Array.isArray(v) ? v.filter((x) => typeof x === "string") : [];
  } catch { return []; }
}
function setFavPaths(tab, list) { setPref(favKey(tab), list.length ? JSON.stringify(list) : null); }
function toggleFavPath(tab) {
  if (!tab.cwd) return;
  const list = getFavPaths(tab);
  setFavPaths(tab, list.includes(tab.cwd) ? list.filter((p) => p !== tab.cwd) : [...list, tab.cwd]);
  renderFavPaths(tab);
}
function renderFavPaths(tab) {
  const { favStar, favBar } = tab.fp;
  const list = getFavPaths(tab);
  const on = !!tab.cwd && list.includes(tab.cwd);
  favStar.textContent = on ? "★" : "☆";
  favStar.classList.toggle("on", on);
  favStar.title = on ? "Remover esta pasta dos favoritos" : "Adicionar esta pasta aos favoritos";
  favBar.replaceChildren();
  favBar.style.display = list.length ? "flex" : "none";
  for (const p of list) {
    const chip = document.createElement("span");
    chip.className = "ffav" + (p === tab.cwd ? " on" : "");
    chip.title = p;
    const go = document.createElement("button");
    go.type = "button";
    go.className = "ffav-go";
    const base = p === "/" ? "/" : p.replace(/\/+$/, "").split("/").pop();
    go.textContent = base || p;
    go.addEventListener("click", () => { tab.selectedFiles.clear(); tab.lastCheckedIdx = -1; loadFiles(tab, p); });
    const rm = document.createElement("button");
    rm.type = "button";
    rm.className = "ffav-rm";
    rm.textContent = "×";
    rm.title = "Remover dos favoritos";
    rm.addEventListener("click", () => { setFavPaths(tab, getFavPaths(tab).filter((x) => x !== p)); renderFavPaths(tab); });
    chip.append(go, rm);
    favBar.appendChild(chip);
  }
}

function renderFiles(tab) {
  const { path, colsBar, list } = tab.fp;
  path.textContent = tab.cwd;
  renderFavPaths(tab);
  for (const b of colsBar.querySelectorAll(".fcol")) {
    const active = b.dataset.key === tab.fileSort.by;
    b.classList.toggle("on", active);
    b.textContent = b.dataset.label + (active ? (tab.fileSort.dir === "asc" ? " ▲" : " ▼") : "");
  }
  updateSelBar(tab);
  list.replaceChildren();
  const shown = visibleEntries(tab);
  if (!shown.length && tab.entries.length && (tab.fileFilter || "").trim()) {
    const empty = document.createElement("div");
    empty.className = "fempty";
    empty.textContent = "Nenhum item corresponde ao filtro.";
    list.appendChild(empty);
    fstatus(tab, `0 de ${tab.entries.length} itens`);
    return;
  }
  if ((tab.fileFilter || "").trim()) {
    fstatus(tab, `${shown.length} de ${tab.entries.length} itens`);
  }
  shown.forEach((f, idx) => {
    const isSel = tab.selectedFiles.has(f.name);
    const row = document.createElement("div");
    row.className = "frow" + (isSel ? " sel" : "");
    const chk = document.createElement("input");
    chk.type = "checkbox";
    chk.className = "fchk";
    chk.checked = isSel;
    chk.title = "Selecionar (Shift+clique para selecionar intervalo)";
    chk.addEventListener("click", (e) => {
      e.stopPropagation();
      if (e.shiftKey && tab.lastCheckedIdx >= 0 && tab.lastCheckedIdx < shown.length) {
        const [a, b] = [Math.min(tab.lastCheckedIdx, idx), Math.max(tab.lastCheckedIdx, idx)];
        for (let k = a; k <= b; k++) {
          if (chk.checked) tab.selectedFiles.add(shown[k].name);
          else tab.selectedFiles.delete(shown[k].name);
        }
      } else {
        if (chk.checked) tab.selectedFiles.add(f.name);
        else tab.selectedFiles.delete(f.name);
      }
      tab.lastCheckedIdx = idx;
      renderFiles(tab);
    });
    const ico = document.createElement("span");
    ico.className = "fico" + (f.is_dir ? " dir" : " file");
    ico.textContent = f.is_dir ? "📁" : "📄";
    ico.setAttribute("aria-hidden", "true");
    const name = document.createElement("span"); // textContent: nomes vem do servidor
    name.className = "fname" + (f.is_dir ? " dir" : "");
    name.textContent = f.name;
    name.title = f.name;
    if (f.is_dir) name.addEventListener("click", () => { tab.selectedFiles.clear(); tab.lastCheckedIdx = -1; loadFiles(tab, joinPath(tab.cwd, f.name)); });
    else {
      name.classList.add("file");
      name.title = `${f.name} — clique para abrir e editar`;
      name.addEventListener("click", () => openEditor(tab, f));
    }
    const date = document.createElement("span");
    date.className = "fdate";
    date.textContent = humanDate(f.modified);
    if (f.modified) date.title = new Date(f.modified * 1000).toLocaleString("pt-BR");
    const size = document.createElement("span");
    size.className = "fsize";
    size.textContent = f.is_dir ? "" : humanSize(f.size);
    const acts = document.createElement("div");
    acts.className = "facts";
    row.append(chk, ico, name, date, size, acts);

    if (!f.is_dir) {
      const cmpBtn = mkBtn("⇄", "Comparar com arquivo local (Diff)");
      cmpBtn.addEventListener("click", () => compareWithLocal(tab, f));
      const dl = mkBtn("⬇", "Baixar");
      dl.addEventListener("click", async () => {
        try {
          const remote = joinPath(tab.cwd, f.name);
          if (!isTauri) { // o navegador baixa por um bilhete de uso unico
            const ticket = await invoke("download_ticket", { id: tab.id, remote });
            const a = document.createElement("a");
            a.href = `/api/download?ticket=${encodeURIComponent(ticket)}`;
            a.download = f.name;
            a.click();
            return fstatus(tab, `Download iniciado: ${f.name}`);
          }
          const local = await save({ defaultPath: f.name, title: "Salvar arquivo" });
          if (!local) return;
          enqueue(tab, f.name, `\u2B07 ${f.name}`, (job) =>
            invoke("sftp_download", { id: tab.id, remote, local, transferId: job.tid }));
        } catch (e) { fstatus(tab, String(e), true); }
      });
      acts.append(cmpBtn, dl);
    }

    if (f.is_dir && isTauri) {
      const dd = mkBtn("\u2B07", "Baixar pasta inteira");
      dd.addEventListener("click", async () => {
        try {
          const dest = await open({ multiple: false, directory: true, title: "Onde salvar a pasta?" });
          if (!dest) return;
          const remote = joinPath(tab.cwd, f.name);
          enqueue(tab, f.name, `\u2B07 ${f.name}/`, (job) =>
            invoke("sftp_download_dir", { id: tab.id, remote, localParent: dest, transferId: job.tid }));
        } catch (e) { fstatus(tab, String(e), true); }
      });
      acts.appendChild(dd);
    }
    const ren = mkBtn("✎", "Renomear");
    ren.addEventListener("click", () => {
      const input = document.createElement("input");
      input.value = f.name;
      input.style.flex = "1";
      name.replaceWith(input);
      input.focus();
      input.select();
      let done = false;
      const finish = async (apply) => {
        if (done) return;
        done = true;
        const to = input.value.trim();
        if (apply && to && to !== f.name) {
          try { await invoke("sftp_rename", { id: tab.id, dir: tab.cwd, from: f.name, to }); }
          catch (e) { fstatus(tab, String(e), true); }
        }
        loadFiles(tab, tab.cwd);
      };
      input.addEventListener("keydown", (e) => {
        if (e.key === "Enter") finish(true);
        if (e.key === "Escape") finish(false);
      });
      input.addEventListener("blur", () => finish(false));
    });
    acts.appendChild(ren);

    const perm = mkBtn("⚙", "Permissões (chmod)");
    perm.addEventListener("click", async () => {
      const mode = await permissionsDialog(f.name, f.mode);
      if (mode === null) return;
      try {
        await invoke("sftp_chmod", { id: tab.id, path: joinPath(tab.cwd, f.name), mode });
        await loadFiles(tab, tab.cwd);
        fstatus(tab, `Permissões de ${f.name}: ${mode.toString(8).padStart(3, "0")}`);
      } catch (e) { fstatus(tab, String(e), true); }
    });
    acts.appendChild(perm);

    const del = mkBtn("🗑", "Excluir");
    del.addEventListener("click", async () => {
      const ok = await confirmDialog(
        f.is_dir ? "Excluir pasta" : "Excluir arquivo",
        f.is_dir
          ? `Apagar "${f.name}" e TODO o conteúdo dentro dela? Isso não pode ser desfeito.`
          : `Apagar "${f.name}"? Isso não pode ser desfeito.`,
        "Excluir",
        true,
      );
      if (!ok) return;
      try {
        await invoke("sftp_remove", { id: tab.id, path: joinPath(tab.cwd, f.name), isDir: f.is_dir });
        await loadFiles(tab, tab.cwd);
        fstatus(tab, `Excluído: ${f.name}`);
      } catch (e) { fstatus(tab, String(e), true); }
    });
    acts.appendChild(del);
    list.appendChild(row);
  });
}

async function loadFiles(tab, path = null) {
  if (tab.id === null) return fstatus(tab, "Aguarde a conexão terminar.", true);
  fstatus(tab, "Carregando…");
  try {
    const r = await invoke("sftp_list", { id: tab.id, path });
    if (tab.cwd !== r.path) {
      tab.fileFilter = "";
      if (tab.fp.filterInput) tab.fp.filterInput.value = "";
      tab.lastCheckedIdx = -1;
    }
    tab.cwd = r.path;
    tab.entries = r.entries;
    renderFiles(tab);
    if (!(tab.fileFilter || "").trim()) fstatus(tab, `${r.entries.length} itens`);
  } catch (e) { fstatus(tab, String(e), true); }
}

function toggleFiles(tab) {
  if (tab.ftp) return; // aba FTP e so o painel de arquivos
  if (tab.filesOpen && tab.dual) { toggleDual(tab, dualApp); tab.fp.el.querySelector("button.on")?.classList.remove("on"); }
  tab.filesOpen = !tab.filesOpen;
  tab.fp.el.style.display = tab.filesOpen ? "flex" : "none";
  // Num quarto da tela os arquivos nao cabem: o painel e maximizado.
  if (tab.filesOpen && grouped() && !zoomed && tab === activeTab) { zoomed = true; layoutPanes(); fitShown(); }
  renderTabs();
  requestAnimationFrame(() => tab.fit.fit());
  if (tab.filesOpen && !tab.cwd) loadFiles(tab, null);
}

// Paineis lado a lado: ate quatro sessoes mostradas juntas. O grupo continua guardado
// quando se olha outra aba; clicar numa aba do grupo mostra os paineis de novo.
const MAX_PANES = 4;
let group = [];
let zoomed = false; // um painel do grupo ocupando tudo
const grouped = () => group.includes(activeTab);
const shownTabs = () => (grouped() && !zoomed ? group : activeTab ? [activeTab] : []);

function toggleZoom(tab) {
  zoomed = !(zoomed && tab === activeTab);
  activate(tab);
}

// Tira a sessao da grade; ela continua aberta na sua aba.
function removePane(tab) {
  group = group.filter((t) => t !== tab);
  if (group.length < 2) group = [];
  zoomed = false;
  persistLayout();
  activate(activeTab === tab ? group[0] || tab : activeTab);
}

function layoutPanes() {
  const shown = shownTabs();
  for (const t of tabs) {
    const slot = shown.indexOf(t);
    t.el.style.display = slot < 0 ? "none" : "flex";
    t.el.classList.remove("p2", "p3", "p4", "s0", "s1", "s2", "s3", "focus", "grouped");
    if (slot >= 0 && grouped()) {
      t.el.classList.add("grouped");
      t.head.title.textContent = t.title;
      t.head.zoom.textContent = zoomed ? "❐" : "□";
      t.head.zoom.title = zoomed ? "Voltar à grade" : "Maximizar este painel";
    }
    if (slot >= 0 && shown.length > 1) {
      t.el.classList.add(`p${shown.length}`, `s${slot}`);
      t.el.classList.toggle("focus", t === activeTab);
    }
  }
}

const fitShown = () => { for (const t of shownTabs()) t.fit.fit(); };

function activate(tab) {
  activeTab = tab;
  layoutPanes();
  $("home").style.display = tab ? "none" : ""; // o CSS escolhe grid ou coluna conforme a largura
  renderTabs();
  if (tab) {
    fitShown();
    tab.term.focus();
  }
}

// Guardado pelos nomes dos servidores, so quando o usuario muda o arranjo: assim uma
// reabertura parcial (sessao que pede senha) nao apaga o que estava salvo.
function persistLayout() {
  const names = group.filter((t) => t.host && !t.local).map((t) => t.host.name);
  setPref("layout", names.length > 1 ? JSON.stringify(names) : null);
}

function addPane() {
  if (!activeTab) return statusNote("Abra uma sessão para dividir a tela.");
  const base = group.includes(activeTab) ? group : [activeTab];
  if (base.length >= MAX_PANES) return statusNote(`No máximo ${MAX_PANES} painéis.`);
  const next = tabs.find((t) => !base.includes(t) && !t.closed);
  if (!next) return statusNote("Abra outra sessão para dividir a tela.");
  group = [...base, next];
  zoomed = false;
  persistLayout();
  activate(activeTab);
}

function unsplit() {
  group = [];
  zoomed = false;
  persistLayout();
  activate(activeTab);
}

function createTab(title) {
  const el = document.createElement("div");
  el.className = "term";
  const col = document.createElement("div");
  col.className = "term-col";
  const monEl = document.createElement("div");
  monEl.className = "term-mon";
  const box = document.createElement("div");
  box.className = "termbox";
  col.append(monEl, box);
  el.appendChild(col);
  // Cabecalho do painel: so aparece quando a tela esta dividida.
  const head = document.createElement("div");
  head.className = "pane-head";
  const headTitle = document.createElement("span");
  headTitle.className = "pane-title";
  const headBtn = (text, label) => Object.assign(document.createElement("button"), { type: "button", textContent: text, title: label, ariaLabel: label });
  const zoomBtn = headBtn("□", "Maximizar este painel");
  const dropBtn = headBtn("×", "Tirar da grade (a sessão continua aberta)");
  head.append(headTitle, zoomBtn, dropBtn);
  el.appendChild(head);
  termsEl.appendChild(el);
  // Uso do painel de arquivos tambem conta contra a inatividade.
  for (const ev of ["pointerdown", "keydown", "wheel"]) el.addEventListener(ev, () => { tab.lastActivity = Date.now(); }, { capture: true, passive: true });
  // Clicar num painel passa o foco (e a barra da sessao) para ele.
  el.addEventListener("focusin", () => {
    if (activeTab === tab || !shownTabs().includes(tab)) return;
    activeTab = tab;
    layoutPanes();
    renderTabs();
  });
  const term = new Terminal({
    cursorBlink: true,
    fontFamily: "Consolas, monospace",
    fontSize: termFont,
    theme: currentTheme(),
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  const search = new SearchAddon();
  term.loadAddon(search);
  const tab = { id: null, title, el, head: { title: headTitle, zoom: zoomBtn }, monEl, term, fit, search, queue: [], pumping: false, closed: false, idleClosed: false, lastActivity: Date.now(), filesOpen: false, monOpen: false, monPaused: false, metrics: null, history: { cpu: [], mem: [], rx: [], tx: [] }, cwd: null, entries: [], fp: null };
  zoomBtn.addEventListener("click", () => toggleZoom(tab));
  dropBtn.addEventListener("click", () => removePane(tab));
  buildFilesPanel(tab);
  el.appendChild(tab.fp.el);
  tabs.push(tab);
  activate(tab); // precisa estar visivel antes de abrir/medir o terminal
  term.open(box);
  fit.fit();
  if (typeof ResizeObserver !== "undefined") {
    let fitRaf = 0;
    const ro = new ResizeObserver(() => {
      if (!shownTabs().includes(tab)) return;
      cancelAnimationFrame(fitRaf);
      fitRaf = requestAnimationFrame(() => {
        if (box.clientWidth > 0 && box.clientHeight > 0) fit.fit();
      });
    });
    ro.observe(box);
    tab._ro = ro;
  }

  term.onData((d) => {
    if (tab.closed && tab.host && !tab.local && !tab.ftp && !tab.reconnecting && d === "\r") {
      manualReconnectTab(tab);
      return;
    }
    if (tab.id === null || tab.closed || tab.ftp) return;
    tab.lastActivity = Date.now();
    const bytes = Array.from(encoder.encode(d));
    // Em modo broadcast, a digitacao vai para todas as sessoes ativas.
    const targets = broadcast ? tabs.filter((t) => t.id !== null && !t.closed && !t.ftp) : [tab];
    for (const t of targets) sendTo(t, bytes);
  });

  // Copiar/colar: Ctrl+C copia se houver selecao (senao e o ^C normal), Ctrl+Shift+C/V sempre.
  term.attachCustomKeyEventHandler((e) => {
    if (e.type !== "keydown" || !e.ctrlKey || e.altKey) return true;
    const k = e.key.toLowerCase();
    if (k === "c" && (e.shiftKey || term.hasSelection())) {
      copySelection(term);
      return false;
    }
    if (k === "v") return false; // o navegador dispara o evento "paste", tratado abaixo
    return true;
  });
  // Colar com mais de uma linha pode executar comandos: pede confirmacao.
  box.addEventListener("paste", async (e) => {
    const text = e.clipboardData ? e.clipboardData.getData("text") : "";
    e.preventDefault();
    e.stopPropagation();
    await pasteText(term, text);
  }, true);
  // Botao direito: copia a selecao; sem selecao, cola.
  box.addEventListener("contextmenu", async (e) => {
    e.preventDefault();
    if (term.hasSelection()) { copySelection(term); term.clearSelection(); return; }
    try { await pasteText(term, await navigator.clipboard.readText()); } catch { /* permissao negada */ }
  });
  term.onResize(({ cols, rows }) => {
    if (tab.id !== null && !tab.closed && !tab.ftp) invoke(tab.local ? "local_resize" : "ssh_resize", { id: tab.id, cols, rows });
  });
  return tab;
}

function removeTab(tab) {
  const i = tabs.indexOf(tab);
  if (i >= 0) tabs.splice(i, 1);
  if (tab.id !== null) { tabsById.delete(tab.id); pending.delete(tab.id); }
  const grouped = group.includes(tab);
  if (grouped) {
    group = group.filter((t) => t !== tab);
    if (group.length < 2) group = [];
    zoomed = false;
    persistLayout();
  }
  if (tab._ro) tab._ro.disconnect();
  tab.term.dispose();
  tab.el.remove();
  persistTabs();
  if (activeTab === tab) {
    activate(group[0] || tabs[Math.min(i, tabs.length - 1)] || null);
  } else {
    layoutPanes();
    fitShown();
    renderTabs();
  }
}

async function closeTab(tab) {
  if (tab.id !== null) {
    if (!tab.closed && !(await confirmDialog("Fechar aba", `Encerrar a sessão com "${tab.title}"?`, "Encerrar", true))) return;
    try { await invoke(tab.local ? "local_close" : "ssh_close", { id: tab.id }); } catch (_) { /* ja encerrada */ }
  }
  removeTab(tab);
}

window.addEventListener("resize", fitShown);

async function setupEvents() {
  await listen("ssh-output", (e) => {
    const { id, data } = e.payload;
    const tab = tabsById.get(id);
    const bytes = decodeB64(data);
    if (tab) tab.term.write(bytes);
    else {
      let entry = pending.get(id);
      if (!entry) {
        entry = { chunks: [], ts: Date.now() };
        pending.set(id, entry);
      }
      if (entry.chunks.length < PENDING_MAX_CHUNKS) entry.chunks.push(bytes);
    }
  });
  // Servidor novo: mostra a impressao digital e pergunta se confia.
  await listen("host-key-prompt", async (e) => {
    const { prompt_id, host, fingerprint } = e.payload;
    const cert = host.startsWith("ftps://"); // certificado TLS de servidor FTPS
    const ok = await confirmDialog(
      cert ? "Certificado não reconhecido" : "Servidor desconhecido",
      (cert
        ? `O certificado TLS de ${host} não é de uma autoridade reconhecida (autoassinado ou CA interna).\n\nImpressão digital do certificado:\n${fingerprint}\n\n`
        : `Primeira conexão com ${host}.\n\nImpressão digital (SHA256):\n${fingerprint}\n\n`) +
        "Confirme com o administrador do servidor antes de confiar. Se for diferente, cancele.",
      "Confiar e conectar",
      false,
      true,
    );
    try { await invoke("host_key_answer", { promptId: prompt_id, accept: ok }); } catch { /* conexao ja encerrada */ }
  });
  // Chave privada protegida: pede a senha (nunca e guardada).
  await listen("passphrase-prompt", async (e) => {
    const { prompt_id, key_path } = e.payload;
    const pass = await inputDialog("Chave protegida por senha", `Digite a senha da chave:\n${key_path}`, { password: true, okText: "Desbloquear" });
    try { await invoke("passphrase_answer", { promptId: prompt_id, pass }); } catch { /* conexao ja encerrada */ }
  });
  // Autenticacao por codigo (2FA / keyboard-interactive): um campo por pergunta do servidor.
  await listen("kbd-prompt", async (e) => {
    const { prompt_id, name, instructions, prompts } = e.payload;
    const answers = await promptsDialog(name || "Verificação em duas etapas", instructions, prompts);
    try { await invoke("kbd_answer", { promptId: prompt_id, answers }); } catch { /* conexao ja encerrada */ }
  });
  await listen("sftp-progress", (e) => {
    const { id, name, done, total, transfer_id } = e.payload;
    const tab = tabsById.get(id);
    if (!tab || !tab.fp) return;
    // No web o envio e por HTTP (sem id de transferencia): casa pelo nome.
    const job = tab.queue.find((j) => j.state === "running" && (transfer_id ? j.tid === transfer_id : j.name === name));
    if (job) { job.done = done; job.total = total; renderQueue(tab); }
  });
  await listen("ssh-closed", (e) => {
    const tab = tabsById.get(e.payload.id);
    if (!tab) return;
    if (tab.idleClosed) return;
    tab.closed = true;
    renderTabs();
    if (e.payload.lost && autoReconnect && tab.host && !tab.reconnecting) {
      reconnectTab(tab, e.payload.id);
      return;
    }
    persistTabs();
    // Libera a conexao e os tuneis: sem aba ativa nao ha como fecha-los depois.
    if (!tab.local) invoke("ssh_close", { id: e.payload.id }).catch(() => {});
    tab.tunnels = 0;
    tab.term.write("\r\n\x1b[33m[sessão encerrada — clique em Reconectar ou pressione Enter]\x1b[0m\r\n");
  });
}
const eventsReady = setupEvents();

// Arrastar arquivos do Windows para o painel (só no desktop; o web usa o evento "drop" do DOM).
if (isTauri) {
  getCurrentWebview().onDragDropEvent((ev) => {
    if (ev.payload.type !== "drop") return;
    // Tela dividida: vale o painel onde os arquivos foram soltos (posicao em pixels fisicos).
    const p = ev.payload.position;
    const under = p && document.elementFromPoint(p.x / devicePixelRatio, p.y / devicePixelRatio)?.closest(".term");
    const tab = tabs.find((t) => t.el === under) || activeTab;
    if (!tab || tab.closed || tab.local || tab.id === null || !ev.payload.paths.length) return;
    if (tab !== activeTab) activate(tab);
    (async () => { // abre o painel se preciso e envia para a pasta atual
      if (!tab.filesOpen) toggleFiles(tab);
      if (!tab.cwd) await loadFiles(tab, null);
      uploadItems(tab, ev.payload.paths);
    })();
  });
}

// ---------- barra de status ----------
let appVersion = "";

function updateStatus() {
  const live = tabs.filter((t) => !t.closed).length;
  const left = $("st-left");
  left.replaceChildren();
  const dot = document.createElement("span");
  dot.className = "dot" + (live ? " on" : "");
  left.append(dot, live ? pl(live, "sessão ativa", "sessões ativas") : "Pronto");
  if (!activeTab) renderHome();
  $("st-right").textContent =
    (broadcast ? "\u26A0 BROADCAST ATIVO · " : "") +
    (activeTab ? `${activeTab.title} · ` : "") + `AceSSH${appVersion ? ` v${appVersion}` : ""}`;
  shell?.render();
}

// ---------- janelas: Sobre e atalhos ----------
function infoDialog(build) {
  const back = document.createElement("div");
  back.className = "modal-back";
  const box = document.createElement("div");
  box.className = "modal";
  box.setAttribute("role", "dialog");
  box.setAttribute("aria-modal", "true");
  const close = document.createElement("button");
  close.type = "button";
  close.className = "primary";
  close.textContent = "Fechar";
  const btns = document.createElement("div");
  btns.className = "modal-btns";
  btns.appendChild(close);
  build(box);
  box.appendChild(btns);
  back.appendChild(box);
  document.body.appendChild(back);
  const done = () => { document.removeEventListener("keydown", onKey, true); back.remove(); };
  // Enter fica com o elemento focado (botao ou campo); Esc fecha so a janela de cima.
  const onKey = (e) => {
    if (e.key !== "Escape") return;
    const all = document.querySelectorAll(".modal-back");
    if (all[all.length - 1] !== back) return;
    e.preventDefault();
    done();
  };
  document.addEventListener("keydown", onKey, true);
  close.addEventListener("click", done);
  back.addEventListener("mousedown", (e) => { if (e.target === back) done(); });
  close.focus();
  return box;
}

function showAbout() {
  infoDialog((box) => {
    box.classList.add("about");
    const img = document.createElement("img");
    img.src = "/logo.svg";
    img.alt = "";
    const h = document.createElement("h3");
    h.textContent = "AceSSH";
    const ver = document.createElement("div");
    ver.className = "ver";
    ver.textContent = appVersion ? `Versão ${appVersion}` : "";
    const p1 = document.createElement("p");
    p1.textContent = "Acesso a servidores por terminal (SSH) e arquivos (SFTP, FTP e FTPS), no desktop e no navegador.";
    const p2 = document.createElement("p");
    p2.style.color = "var(--muted)";
    p2.textContent = "Feito com Rust, Tauri, russh e xterm.js.";
    box.append(img, h, ver, p1, p2);
  });
}

function showShortcuts() {
  infoDialog((box) => {
    const h = document.createElement("h3");
    h.textContent = "Atalhos de teclado";
    const grid = document.createElement("div");
    grid.className = "keys";
    for (const [k, d] of SHORTCUTS) {
      const kbd = document.createElement("kbd");
      kbd.textContent = k;
      const span = document.createElement("span");
      span.textContent = d;
      grid.append(kbd, span);
    }
    box.append(h, grid);
  });
}


// ---------- ajudas: area de transferencia, dialogos de texto, cofre ----------
let broadcast = false;
const PW_PLACEHOLDER = "Senha (vazio: chave ou ssh-agent)";

function statusNote(text) {
  $("st-right").textContent = text;
  setTimeout(updateStatus, 3000);
}

async function copySelection(term) {
  const text = term.getSelection();
  if (!text) return;
  try { await navigator.clipboard.writeText(text); } catch { statusNote("Não foi possível copiar."); }
}

async function pasteText(term, text) {
  if (!text) return;
  if (/[\r\n]/.test(text.replace(/[\r\n]+$/, ""))) { // varias linhas: confirma antes
    const ok = await confirmDialog("Colar várias linhas", `O texto tem ${text.split(/\r?\n/).length} linhas e pode executar comandos ao colar. Continuar?`, "Colar", true);
    if (!ok) return;
  }
  term.paste(text);
}

// Dialogo com um campo de texto (senha opcional). Resolve o texto, ou null se cancelar.
function inputDialog(title, message, { password = false, okText = "OK" } = {}) {
  return new Promise((resolve) => {
    const back = document.createElement("div");
    back.className = "modal-back";
    const box = document.createElement("div");
    box.className = "modal";
    box.setAttribute("role", "dialog");
    box.setAttribute("aria-modal", "true");
    const h = document.createElement("h3");
    h.textContent = title;
    const p = document.createElement("p");
    p.textContent = message;
    const input = document.createElement("input");
    input.type = password ? "password" : "text";
    input.autocomplete = "off";
    input.style.cssText = "width:100%;margin-bottom:14px";
    const btns = document.createElement("div");
    btns.className = "modal-btns";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.textContent = "Cancelar";
    const ok = document.createElement("button");
    ok.type = "button";
    ok.className = "primary";
    ok.textContent = okText;
    btns.append(cancel, ok);
    box.append(h, p, input, btns);
    back.appendChild(box);
    document.body.appendChild(back);
    const done = (v) => { document.removeEventListener("keydown", onKey, true); back.remove(); resolve(v); };
    const onKey = (e) => {
      if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); done(null); }
      else if (e.key === "Enter") { e.preventDefault(); e.stopPropagation(); done(input.value); }
    };
    document.addEventListener("keydown", onKey, true);
    cancel.addEventListener("click", () => done(null));
    ok.addEventListener("click", () => done(input.value));
    input.focus();
  });
}

// Varios campos pedidos pelo servidor (codigo de 2FA etc.). Resolve a lista de respostas ou null.
function promptsDialog(title, instructions, prompts) {
  return new Promise((resolve) => {
    const back = document.createElement("div");
    back.className = "modal-back";
    const box = document.createElement("form");
    box.className = "modal";
    const h = document.createElement("h3");
    h.textContent = title;
    box.appendChild(h);
    if (instructions) {
      const p = document.createElement("p");
      p.textContent = instructions;
      box.appendChild(p);
    }
    const inputs = prompts.map((pr) => {
      const label = document.createElement("label");
      label.className = "field";
      const input = document.createElement("input");
      input.type = pr.echo ? "text" : "password";
      input.autocomplete = "off";
      label.append(pr.prompt, input);
      box.appendChild(label);
      return input;
    });
    const btns = document.createElement("div");
    btns.className = "modal-btns";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.textContent = "Cancelar";
    const ok = document.createElement("button");
    ok.type = "submit";
    ok.className = "primary";
    ok.textContent = "Enviar";
    btns.append(cancel, ok);
    box.appendChild(btns);
    back.appendChild(box);
    document.body.appendChild(back);
    const done = (v) => { document.removeEventListener("keydown", onKey, true); back.remove(); resolve(v); };
    const onKey = (e) => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); done(null); } };
    document.addEventListener("keydown", onKey, true);
    cancel.addEventListener("click", () => done(null));
    box.addEventListener("submit", (e) => { e.preventDefault(); done(inputs.map((i) => i.value)); });
    (inputs[0] || ok).focus();
  });
}

const vaultKey = (h) => `${h.user}@${h.host}:${h.port}`;
async function vaultGet(h) {
  if (!isTauri) return null;
  try { return await invoke("vault_get", { key: vaultKey(h) }); } catch { return null; }
}
async function vaultSave(h, pw) {
  try { await invoke("vault_save", { key: vaultKey(h), password: pw }); } catch (e) { msg(`Cofre: ${e}`, true); }
}
async function vaultDelete(h) {
  if (!isTauri) return;
  try { await invoke("vault_delete", { key: vaultKey(h) }); } catch { /* sem entrada */ }
}
if (!isTauri) $("rememberRow").style.display = "none"; // o cofre e so do desktop

// ---------- snippets ----------
let snippets = [];
function showSidebarTab(which) {
  const snip = which === "snips";
  $("paneHosts").hidden = snip;
  $("paneSnips").hidden = !snip;
  $("tabHosts").classList.toggle("on", !snip);
  $("tabSnips").classList.toggle("on", snip);
  shell?.render();
}
$("tabHosts").addEventListener("click", () => showSidebarTab("hosts"));
$("tabSnips").addEventListener("click", () => showSidebarTab("snips"));

function snippetDialog(init) {
  return new Promise((resolve) => {
    const back = document.createElement("div");
    back.className = "modal-back";
    const box = document.createElement("div");
    box.className = "modal modal-wide";
    const h = document.createElement("h3");
    h.textContent = init ? "Editar snippet" : "Novo snippet";
    const mk = (labelText, el) => {
      const l = document.createElement("label");
      l.className = "field";
      l.append(labelText, el);
      return l;
    };
    const name = document.createElement("input");
    name.value = init ? init.name : "";
    name.maxLength = 60;
    const cmd = document.createElement("textarea");
    cmd.value = init ? init.command : "";
    cmd.spellcheck = false;
    const enter = document.createElement("input");
    enter.type = "checkbox";
    enter.checked = init ? init.auto_enter : false;
    const chk = document.createElement("label");
    chk.className = "chk";
    chk.append(enter, " Executar ao clicar (envia Enter)");
    chk.style.marginBottom = "14px";
    const btns = document.createElement("div");
    btns.className = "modal-btns";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.textContent = "Cancelar";
    const ok = document.createElement("button");
    ok.type = "button";
    ok.className = "primary";
    ok.textContent = "Salvar";
    btns.append(cancel, ok);
    box.append(h, mk("Nome", name), mk("Comando", cmd), chk, btns);
    back.appendChild(box);
    document.body.appendChild(back);
    const done = (v) => { document.removeEventListener("keydown", onKey, true); back.remove(); resolve(v); };
    const onKey = (e) => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); done(null); } };
    document.addEventListener("keydown", onKey, true);
    cancel.addEventListener("click", () => done(null));
    ok.addEventListener("click", () => {
      if (!name.value.trim() || !cmd.value) return;
      done({ name: name.value.trim(), command: cmd.value, auto_enter: enter.checked });
    });
    name.focus();
  });
}

function renderSnippets() {
  const ul = $("snips");
  ul.replaceChildren();
  if (!snippets.length) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = "Nenhum snippet. Salve comandos que você repete.";
    ul.appendChild(li);
    return;
  }
  for (const sn of snippets) {
    const li = document.createElement("li");
    const info = document.createElement("div");
    info.className = "sn-info";
    const n = document.createElement("div");
    n.className = "sn-name";
    n.textContent = sn.name;
    const c = document.createElement("small");
    c.textContent = sn.command.split("\n")[0];
    info.append(n, c);
    const edit = document.createElement("button");
    edit.type = "button";
    edit.textContent = "\u270E";
    edit.title = "Editar";
    const del = document.createElement("button");
    del.type = "button";
    del.textContent = "\u2715";
    del.title = "Excluir";
    li.append(info, edit, del);
    li.title = sn.auto_enter ? "Clique para executar na sessão ativa" : "Clique para digitar na sessão ativa";
    li.addEventListener("click", () => runSnippet(sn));
    edit.addEventListener("click", async (e) => {
      e.stopPropagation();
      const r = await snippetDialog(sn);
      if (!r) return;
      try {
        snippets = await invoke("save_snippet", { snippet: r });
        if (r.name !== sn.name) snippets = await invoke("delete_snippet", { name: sn.name });
        renderSnippets();
      } catch (err) { statusNote(String(err)); }
    });
    del.addEventListener("click", async (e) => {
      e.stopPropagation();
      if (!(await confirmDialog("Excluir snippet", `Excluir "${sn.name}"?`, "Excluir", true))) return;
      try { snippets = await invoke("delete_snippet", { name: sn.name }); renderSnippets(); } catch (err) { statusNote(String(err)); }
    });
    ul.appendChild(li);
  }
}

function runSnippet(sn) {
  const t = activeTab;
  if (!t || t.closed || t.id === null) return statusNote("Abra uma sessão para usar o snippet.");
  if (t.ftp) return statusNote("Snippets precisam de uma sessão SSH.");
  const text = sn.command.replace(/\r?\n/g, "\r") + (sn.auto_enter ? "\r" : "");
  sendTo(t, Array.from(encoder.encode(text)));
  t.term.focus();
}

$("newSnip").addEventListener("click", async () => {
  const r = await snippetDialog(null);
  if (!r) return;
  try { snippets = await invoke("save_snippet", { snippet: r }); renderSnippets(); } catch (err) { statusNote(String(err)); }
});
// Chamada em boot(), depois de abrir o cofre: antes disso o banco esta bloqueado.
const loadSnippets = () => invoke("list_snippets").then((l) => { snippets = l; renderSnippets(); }).catch(() => renderSnippets());

// ---------- busca no terminal ----------
const searchbar = document.createElement("div");
searchbar.id = "searchbar";
const sInput = document.createElement("input");
sInput.placeholder = "Buscar no terminal…";
const sPrev = document.createElement("button");
sPrev.type = "button";
sPrev.textContent = "\u2191";
sPrev.title = "Anterior (Shift+Enter)";
const sNext = document.createElement("button");
sNext.type = "button";
sNext.textContent = "\u2193";
sNext.title = "Próximo (Enter)";
const sClose = document.createElement("button");
sClose.type = "button";
sClose.textContent = "\u2715";
searchbar.append(sInput, sPrev, sNext, sClose);
$("stage").appendChild(searchbar);
const doFind = (back) => {
  if (!activeTab || !sInput.value) return;
  if (back) activeTab.search.findPrevious(sInput.value); else activeTab.search.findNext(sInput.value);
};
function openSearch() {
  if (!activeTab || activeTab.ftp) return;
  searchbar.style.display = "flex";
  sInput.focus();
  sInput.select();
}
function closeSearch() {
  searchbar.style.display = "none";
  if (activeTab) activeTab.term.focus();
}
sInput.addEventListener("input", () => doFind(false));
sInput.addEventListener("keydown", (e) => {
  if (e.key === "Enter") { e.preventDefault(); doFind(e.shiftKey); }
  else if (e.key === "Escape") { e.preventDefault(); closeSearch(); }
});
sPrev.addEventListener("click", () => doFind(true));
sNext.addEventListener("click", () => doFind(false));
sClose.addEventListener("click", closeSearch);

// ---------- terminal local e registro de sessao ----------
async function openLocal(shell, label) {
  await eventsReady;
  const tab = createTab(label);
  tab.local = true;
  try {
    tab.id = await invoke("local_open", { shell, cols: tab.term.cols, rows: tab.term.rows });
    tabsById.set(tab.id, tab);
    flushPending(tab, tab.id);
    renderTabs();
  } catch (err) {
    removeTab(tab);
    activate(null);
    msg(`${label}: ${err}`, true);
  }
}

async function toggleLog() {
  const tab = activeTab;
  if (!tab || tab.closed || tab.id === null) return statusNote("Abra uma sessão para registrar.");
  if (tab.ftp) return statusNote("Sessões FTP não têm terminal para registrar.");
  try {
    if (tab.logging) {
      await invoke("log_stop", { id: tab.id });
      tab.logging = false;
      tab.logPath = null;
      statusNote("Registro encerrado.");
    } else {
      const stamp = new Date().toISOString().slice(0, 16).replace(/[:T]/g, "-");
      const safe = tab.title.replace(/[^\w.-]+/g, "_");
      const path = await save({ defaultPath: `acessh-${safe}-${stamp}.log`, title: "Registrar sessão em arquivo" });
      if (!path) return;
      await invoke("log_start", { id: tab.id, path, title: tab.title });
      tab.logging = true;
      tab.logPath = path;
      statusNote("Registrando a sessão (texto sem cores).");
    }
    renderTabs();
  } catch (e) { statusNote(String(e)); }
}

// ---------- broadcast, temas, tuneis, exportar ----------
async function toggleBroadcast() {
  if (!broadcast) {
    const live = tabs.filter((t) => !t.closed && !t.ftp).length;
    if (live < 2) return statusNote("Broadcast precisa de pelo menos 2 sessões ativas.");
    const ok = await confirmDialog("Enviar para todas as abas", `Tudo que você digitar será enviado para as ${live} sessões ativas ao mesmo tempo. Use com cuidado.`, "Ativar", true);
    if (!ok) return;
  }
  broadcast = !broadcast;
  updateStatus();
}

function setTheme(name) {
  themeName = name;
  setPref("theme", name);
  for (const t of tabs) t.term.options.theme = currentTheme();
}

async function exportHosts() {
  const text = JSON.stringify(hosts, null, 2);
  try {
    if (isTauri) {
      const path = await save({ defaultPath: "acessh-servidores.json", title: "Exportar servidores" });
      if (!path) return;
      await invoke("save_text_file", { path, content: text });
      msg(`Exportado (sem senhas): ${path}`);
    } else {
      const a = document.createElement("a");
      a.href = URL.createObjectURL(new Blob([text], { type: "application/json" }));
      a.download = "acessh-servidores.json";
      a.click();
      URL.revokeObjectURL(a.href);
    }
  } catch (e) { msg(String(e), true); }
}

// Impressoes digitais aceitas. "Esquecer" faz a proxima conexao perguntar de novo
// (necessario quando o servidor foi reinstalado e a chave mudou de verdade).
function showKnownHosts() {
  infoDialog((box) => {
    box.classList.add("modal-wide");
    const h = document.createElement("h3");
    h.textContent = "Servidores conhecidos";
    const hint = document.createElement("p");
    hint.textContent = "Impressões digitais (SHA256) que você confirmou. Só esqueça uma chave se tiver certeza de que o servidor mudou de chave legitimamente.";
    const list = document.createElement("div");
    const draw = (items) => {
      list.replaceChildren();
      if (!items.length) {
        const p = document.createElement("p");
        p.textContent = "Nenhum servidor conhecido ainda.";
        list.appendChild(p);
      }
      for (const k of items) {
        const row = document.createElement("div");
        row.className = "tun-row";
        const span = document.createElement("span");
        span.textContent = `${k.id}  ${k.fingerprint}`;
        span.title = k.added_at ? `Aceita em ${new Date(k.added_at).toLocaleString("pt-BR")}` : "Importada do arquivo antigo";
        span.style.wordBreak = "break-all";
        const forget = mkBtn("Esquecer", "A próxima conexão vai pedir confirmação de novo");
        forget.className = "danger";
        forget.addEventListener("click", async () => {
          if (!(await confirmDialog("Esquecer chave", `Esquecer a impressão digital de ${k.id}?\n\nNa próxima conexão o AceSSH vai mostrar a chave e pedir confirmação.`, "Esquecer", true))) return;
          try { draw(await invoke("known_host_forget", { hostId: k.id })); } catch (e) { statusNote(String(e)); }
        });
        row.append(span, forget);
        list.appendChild(row);
      }
    };
    box.append(h, hint, list);
    invoke("known_hosts_list").then(draw).catch((e) => { hint.textContent = String(e); });
  });
}

function showTunnels() {
  const tab = activeTab;
  if (!tab || tab.closed || tab.local || tab.ftp || tab.id === null) return statusNote("Túneis precisam de uma sessão SSH.");
  infoDialog((box) => {
    box.classList.add("modal-wide");
    const h = document.createElement("h3");
    h.textContent = `Túneis de porta — ${tab.title}`;
    const hint = el("p");
    const list = el("div");
    const add = el("div", "tun-add");
    const kind = el("select");
    for (const [value, text] of [["local", "Local"], ["remote", "Remoto"], ["dynamic", "SOCKS"]]) kind.appendChild(new Option(text, value));
    kind.setAttribute("aria-label", "Tipo de túnel");
    const bind = Object.assign(el("input"), { type: "number", min: 0, max: 65535 });
    const host = Object.assign(el("input"), { value: "localhost" });
    const port = Object.assign(el("input"), { type: "number", min: 1, max: 65535, placeholder: "Porta" });
    const go = el("button", "primary", "Abrir");
    go.type = "button";
    add.append(kind, bind, host, port, go);
    const err = el("p");
    err.style.color = "var(--danger)";
    const HINTS = {
      local: "Abre uma porta neste computador (127.0.0.1) que leva ao destino, passando pelo servidor.",
      remote: "Abre uma porta no servidor (só em localhost) que leva a um destino visto por este computador. Porta 0: o servidor escolhe.",
      dynamic: "Proxy SOCKS5 em 127.0.0.1: os programas configurados com ele saem para a rede pelo servidor.",
    };
    const applyKind = () => {
      const k = kind.value;
      hint.textContent = HINTS[k];
      bind.placeholder = k === "remote" ? "No servidor" : "Porta local";
      host.hidden = port.hidden = k === "dynamic";
      host.placeholder = "Destino (ex.: localhost)";
    };
    kind.addEventListener("change", applyKind);
    applyKind();
    const describe = (t) => t.kind === "dynamic" ? `SOCKS  127.0.0.1:${t.bind_port}`
      : t.kind === "remote" ? `Remoto  servidor:${t.bind_port} \u2192 ${t.target_host}:${t.target_port}`
      : `Local  127.0.0.1:${t.bind_port} \u2192 ${t.target_host}:${t.target_port}`;
    const refresh = async () => {
      const items = await invoke("tunnel_list", { id: tab.id });
      tab.tunnels = items.length;
      list.replaceChildren();
      if (!items.length) list.textContent = "Nenhum túnel aberto.";
      for (const t of items) {
        const row = el("div", "tun-row");
        const stop = el("button", "", "Encerrar");
        stop.type = "button";
        stop.addEventListener("click", async () => {
          stop.disabled = true;
          try { await invoke("tunnel_stop", { id: tab.id, tunnelId: t.id }); await refresh(); }
          catch (e) { err.textContent = String(e); }
        });
        row.append(el("span", "", describe(t)), stop);
        list.appendChild(row);
      }
    };
    go.addEventListener("click", async () => {
      err.textContent = "";
      go.disabled = true;
      try {
        await invoke("tunnel_start", { id: tab.id, kind: kind.value, bindPort: Number(bind.value), targetHost: host.value, targetPort: Number(port.value) });
        bind.value = ""; port.value = "";
        await refresh();
      } catch (e) { err.textContent = String(e); }
      go.disabled = false;
    });
    box.append(h, hint, list, add, err);
    refresh().catch((e) => { err.textContent = String(e); });
  });
}

// ---------- tela inicial (dashboard): servidores, sessoes, recentes, dicas ----------
// Favoritos e recentes ficam no banco; aqui so um cache para desenhar sem esperar.
let favorites = new Set();
let recents = []; // um registro por servidor (ultima conexao), mais recente primeiro
const RECENT_SHOWN = 8;
const hostFields = (h) => ({ name: h.name, host: h.host, port: h.port, user: h.user, key_path: h.key_path || null, group: h.group || null, jump: h.jump || null, protocol: h.protocol || null });

async function toggleFavorite(name) {
  try { favorites = new Set(await invoke("favorite_set", { name, on: !favorites.has(name) })); }
  catch (e) { statusNote(`Favorito não salvo: ${e}`); }
  renderHome();
}
async function addRecent(h) {
  // Guarda so dados do servidor (nunca senhas).
  recents = [{ ...hostFields(h), ts: Date.now() }, ...recents.filter((r) => r.name !== h.name)];
  renderHome();
  try { recents = await invoke("recent_add", { host: hostFields(h), ts: null }); } catch { /* fica so na memoria */ }
}
async function removeRecent(name) {
  try { recents = await invoke("recent_remove", { name }); } catch (e) { statusNote(String(e)); }
  renderHome();
}

function ago(ts) {
  const m = Math.floor((Date.now() - ts) / 60000);
  if (m < 1) return "agora";
  if (m < 60) return `há ${m} min`;
  const hr = Math.floor(m / 60);
  if (hr < 24) return `há ${hr} h`;
  return `há ${Math.floor(hr / 24)} d`;
}

// Conecta direto a um servidor (cartao, recentes). Espera o cofre responder para usar a senha salva.
let pendingFilesOpen = false;
async function connectHost(h, openFiles = false) {
  pendingFilesOpen = openFiles;
  await selectHost(h);
  form.requestSubmit();
}

// Painel do formulario: fechado por padrao quando ha servidores salvos.
let formOpen = false;
function setFormOpen(open, title) {
  formOpen = open;
  form.hidden = !open;
  if (title) $("formTitle").textContent = title;
  if (open) $("homeNote").hidden = true;
}
$("formClose").addEventListener("click", () => { selected = null; setFormOpen(false); renderList(); });
$("homeNew").addEventListener("click", newConnection);

let noteTimer = null;
function homeNote(text, isErr) {
  const n = $("homeNote");
  clearTimeout(noteTimer);
  n.textContent = text;
  n.className = "home-note" + (isErr ? " err" : "");
  n.hidden = !text;
  if (text && !isErr) noteTimer = setTimeout(() => { n.hidden = true; }, 8000);
}

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text; // sempre textContent: nomes vem de arquivo importado
  return e;
}
function avatarFor(name, live, group, icon) {
  const av = el("span", `avatar ${groupTone(group)}`.trim());
  fillAvatar(av, name, icon);
  if (live) { const d = el("span", "dot"); d.title = "Sessão aberta"; av.appendChild(d); }
  return av;
}
const liveNames = () => new Set(tabs.filter((t) => !t.local && !t.closed && t.host).map((t) => t.host.name));
const pl = (n, one, many) => `${n} ${n === 1 ? one : many}`;

// ---------- ping, filtros, atividade e telemetria ----------
const pingMap = new Map();
const pingKey = (h) => `${h.host}:${h.port}`;
let pingBusy = false;
let srvFilter = "all"; // all | fav | online | ssh | ftp
const activityLog = [];
let telemTabId = null;

function logActivity(kind, title, detail) {
  activityLog.unshift({ kind, title, detail, ts: Date.now() });
  if (activityLog.length > 15) activityLog.length = 15;
  if (!activeTab) renderRecent();
}

async function refreshPings() {
  if (pingBusy || !hosts.length) return;
  pingBusy = true;
  renderSrvFilters();
  try {
    const targets = hosts.map((h) => ({ host: h.host, port: Number(h.port) || 22 }));
    const res = await invoke("host_ping", { targets });
    for (const r of res || []) pingMap.set(`${r.host}:${r.port}`, r);
  } catch { /* ignora erro transitorio de ping */ }
  finally {
    pingBusy = false;
    renderList();
  }
}

function sparklineSvg(values, color, maxVal, secondValues = null, secondColor = "#60a5fa") {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 160 42");
  svg.setAttribute("preserveAspectRatio", "none");
  svg.classList.add("telem-chart");
  const drawSeries = (vals, stroke, fillAlpha) => {
    const arr = vals.length >= 2 ? vals : [0, vals[0] || 0];
    const peak = Math.max(maxVal || 0, ...arr, 1);
    const pts = arr.map((v, i) => {
      const x = (i / (arr.length - 1)) * 160;
      const y = 39 - (Math.min(v, peak) / peak) * 34;
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    });
    if (fillAlpha > 0) {
      const area = document.createElementNS(ns, "polygon");
      area.setAttribute("points", `0,42 ${pts.join(" ")} 160,42`);
      area.setAttribute("fill", stroke);
      area.setAttribute("fill-opacity", String(fillAlpha));
      svg.appendChild(area);
    }
    const line = document.createElementNS(ns, "polyline");
    line.setAttribute("points", pts.join(" "));
    line.setAttribute("fill", "none");
    line.setAttribute("stroke", stroke);
    line.setAttribute("stroke-width", "1.8");
    line.setAttribute("stroke-linecap", "round");
    line.setAttribute("stroke-linejoin", "round");
    svg.appendChild(line);
  };
  drawSeries(values, color, 0.16);
  if (secondValues) drawSeries(secondValues, secondColor, 0.08);
  return svg;
}

function renderTelemetryContent(container, tab, isHome) {
  container.replaceChildren();
  const m = tab.metrics;
  const head = el("div", "telem-head");
  const titleWrap = el("div", "telem-title");
  titleWrap.append(
    el("span", "state" + (tab.monPaused ? " wait" : "")),
    el("h3", "", `Sessão Ativa — ${tab.title}`),
    el("span", "telem-sub", m ? `(${m.os_name} · Ligado há ${m.uptime})` : "(coletando métricas…)")
  );
  const actions = el("div", "telem-actions");
  if (isHome) {
    const bt = el("button", "", "Terminal");
    bt.type = "button";
    bt.addEventListener("click", () => activate(tab));
    const bs = el("button", "", "SFTP");
    bs.type = "button";
    bs.addEventListener("click", () => { activate(tab); if (!tab.filesOpen) toggleFiles(tab); });
    actions.append(bt, bs);
  }
  const bp = el("button", "", tab.monPaused ? "Retomar" : "Pausar");
  bp.type = "button";
  bp.addEventListener("click", () => {
    tab.monPaused = !tab.monPaused;
    if (!tab.monPaused) pollTabMetrics(tab);
    renderTelemetryCard();
    if (tab.monOpen) renderTelemetryContent(tab.monEl, tab, false);
  });
  actions.appendChild(bp);
  head.append(titleWrap, actions);
  container.appendChild(head);

  if (!m) {
    container.appendChild(el("div", "telem-sub", tab.monErr || "Aguardando primeira amostra via SSH…"));
    return;
  }

  const grid = el("div", "telem-grid");
  const cpuCard = el("div", "telem-card");
  cpuCard.append(
    (() => { const h = el("div", "telem-card-head"); h.append(el("span", "telem-card-k", "CPU"), el("span", "telem-card-v", `${m.cpu_pct.toFixed(0)}%`)); return h; })(),
    sparklineSvg(tab.history.cpu, "#2dd4bf", 100),
    el("div", "telem-card-s", `Load: ${m.load_avg}`)
  );

  const memPct = m.mem_total_bytes ? Math.round((m.mem_used_bytes / m.mem_total_bytes) * 100) : 0;
  const memCard = el("div", "telem-card");
  const memBar = el("div", "telem-bar" + (memPct >= 90 ? " danger" : memPct >= 80 ? " warn" : ""));
  const memFill = el("div");
  memFill.style.width = `${Math.min(100, memPct)}%`;
  memBar.appendChild(memFill);
  memCard.append(
    (() => { const h = el("div", "telem-card-head"); h.append(el("span", "telem-card-k", "Memória RAM"), el("span", "telem-card-v", `${memPct}%`)); return h; })(),
    sparklineSvg(tab.history.mem, "#a78bfa", 100),
    memBar,
    el("div", "telem-card-s", `${humanSize(m.mem_used_bytes)} / ${humanSize(m.mem_total_bytes)}` + (m.swap_total_bytes ? ` · Swap ${humanSize(m.swap_used_bytes)}` : ""))
  );

  const diskCard = el("div", "telem-card");
  const topDisk = m.disks[0];
  diskCard.append((() => { const h = el("div", "telem-card-head"); h.append(el("span", "telem-card-k", "Disco"), el("span", "telem-card-v", topDisk ? `${Math.round(topDisk.pct)}%` : "-")); return h; })());
  for (const d of m.disks.slice(0, 3)) {
    const row = el("div", "telem-bar-row");
    const lbl = el("div", "telem-bar-lbl");
    lbl.append(el("span", "", d.mount), el("span", "", `${humanSize(d.used_bytes)} / ${humanSize(d.total_bytes)}`));
    const bar = el("div", "telem-bar" + (d.pct >= 90 ? " danger" : d.pct >= 80 ? " warn" : ""));
    const fill = el("div");
    fill.style.width = `${Math.min(100, d.pct).toFixed(0)}%`;
    bar.appendChild(fill);
    row.append(lbl, bar);
    diskCard.appendChild(row);
  }

  const netPeak = Math.max(1024, ...tab.history.rx, ...tab.history.tx);
  const netCard = el("div", "telem-card");
  netCard.append(
    (() => { const h = el("div", "telem-card-head"); h.append(el("span", "telem-card-k", "Rede RX / TX"), el("span", "telem-card-v", `${humanSize(m.rx_bps)}/s`)); return h; })(),
    sparklineSvg(tab.history.rx, "#34d399", netPeak, tab.history.tx, "#60a5fa"),
    el("div", "telem-card-s", `↓ ${humanSize(m.rx_bps)}/s · ↑ ${humanSize(m.tx_bps)}/s`)
  );

  grid.append(cpuCard, memCard, diskCard, netCard);
  container.appendChild(grid);

  if (m.top_processes && m.top_processes.length) {
    const procs = el("div", "telem-procs");
    procs.appendChild(el("div", "telem-procs-head", "Top Processos"));
    const pgrid = el("div", "telem-procs-grid");
    for (const p of m.top_processes.slice(0, 4)) {
      const r = el("div", "telem-proc-row");
      r.append(el("span", "", p.name), el("span", "", `${p.cpu_pct.toFixed(1)}% CPU`), el("span", "", `${p.mem_pct.toFixed(1)}% RAM`));
      pgrid.appendChild(r);
    }
    procs.appendChild(pgrid);
    container.appendChild(procs);
  }
}

function renderTelemetryCard() {
  const stack = $("telemetryCard");
  if (!stack) return;
  const sshTabs = tabs.filter((t) => t.id !== null && !t.closed && !t.local && !t.ftp);
  if (!sshTabs.length) {
    stack.hidden = true;
    stack.replaceChildren();
    return;
  }
  stack.hidden = false;
  stack.replaceChildren();
  for (const tab of sshTabs) {
    const panel = el("section", "telem-panel");
    renderTelemetryContent(panel, tab, true);
    stack.appendChild(panel);
  }
}

async function pollTabMetrics(tab) {
  if (!tab || tab.id === null || tab.closed || tab.local || tab.ftp || tab.monPaused || tab._polling) return;
  tab._polling = true;
  tab.polledAt = Date.now();
  try {
    const m = await invoke("ssh_metrics", { id: tab.id });
    tab.metrics = m;
    tab.monErr = "";
    const memPct = m.mem_total_bytes ? (m.mem_used_bytes / m.mem_total_bytes) * 100 : 0;
    for (const [arr, v] of [[tab.history.cpu, m.cpu_pct], [tab.history.mem, memPct], [tab.history.rx, m.rx_bps], [tab.history.tx, m.tx_bps]]) {
      arr.push(v);
      if (arr.length > 24) arr.shift();
    }
    if (!activeTab) renderTelemetryCard();
    if (tab.monOpen) renderTelemetryContent(tab.monEl, tab, false);
    if (tab === activeTab) shell?.tick();
  } catch (e) {
    tab.monErr = String(e);
  } finally {
    tab._polling = false;
  }
}

function toggleMonitor(tab) {
  if (!tab || tab.local || tab.ftp) return;
  tab.monOpen = !tab.monOpen;
  tab.monEl.classList.toggle("open", tab.monOpen);
  renderTabs();
  if (tab.monOpen) {
    renderTelemetryContent(tab.monEl, tab, false);
    pollTabMetrics(tab);
  }
  requestAnimationFrame(() => tab.fit.fit());
}

function serverCard(h, live, last) {
  const card = el("div", "srv compact" + (h.name === selected && formOpen ? " sel" : ""));
  const info = el("div", "li-info");
  const sub = el("div", "sub");
  sub.appendChild(el("small", "", `${h.user}@${h.host}${h.port === 22 ? "" : `:${h.port}`}`));
  const ping = pingMap.get(pingKey(h));
  if (ping) sub.appendChild(el("span", "badge " + (ping.online ? "ping" : "off"), ping.online ? `${ping.latency_ms}ms` : "offline"));
  if (h.protocol === "ftps") sub.appendChild(el("span", "badge", "FTPS"));
  else if (h.protocol === "ftp") { const b = el("span", "badge warn", "FTP"); b.title = "Sem criptografia"; sub.appendChild(b); }
  info.append(el("div", "li-name", h.name), sub);
  const fav = favorites.has(h.name);
  const star = el("button", "star" + (fav ? " on" : ""), fav ? "★" : "☆");
  star.type = "button";
  star.title = fav ? "Remover dos favoritos" : "Fixar nos favoritos";
  star.addEventListener("click", (e) => { e.stopPropagation(); toggleFavorite(h.name); });
  const action = (cls, glyph, label, run) => {
    const b = el("button", `ibtn ${cls}`, glyph);
    b.type = "button";
    b.title = label;
    b.setAttribute("aria-label", `${label}: ${h.name}`);
    b.addEventListener("click", (e) => { e.stopPropagation(); run(b); });
    b.addEventListener("dblclick", (e) => e.stopPropagation());
    return b;
  };
  const go = action("go", "▶", "Conectar", () => connectHost(h, false));
  const more = action("more", "⋯", "Mais ações", (anchor) => popMenu(anchor, [
    { label: "Editar", run: () => selectHost(h) },
    ...(isFtp(h) ? [] : [{ label: "Conectar e abrir arquivos (SFTP)", run: () => connectHost(h, true) }]),
    { label: "Excluir…", danger: true, run: async () => { await selectHost(h); $("delete").click(); } },
  ]));
  card.append(avatarFor(h.name, live, h.group, h.icon), info, star, go, more);
  const where = [h.jump ? `via ${h.jump}` : "", h.key_path ? "com chave" : "", last ? ago(last) : ""].filter(Boolean).join(" · ");
  card.title = `${h.name}${where ? ` (${where})` : ""}: clique para editar, duplo clique para conectar`;
  card.addEventListener("click", () => selectHost(h));
  card.addEventListener("dblclick", () => connectHost(h, false));
  return card;
}

// ---------- grupos da tela inicial ----------
let groupFilter = null; // nome do grupo mostrado sozinho

async function openGroup(name, items) {
  const many = items.length === 1 ? "1 sessão" : `${items.length} sessões`;
  if (!(await confirmDialog("Abrir o grupo", `Abrir ${many} do grupo "${name}"?`, "Abrir"))) return;
  const failed = [];
  for (const h of items) {
    if (!(await openConnection(h, (await vaultGet(h)) || null))) failed.push(h.name);
  }
  if (failed.length) {
    activate(null);
    homeNote(`Não abriram (confira a senha ou a chave): ${failed.join(", ")}`, true);
  }
}

async function renameGroup(name, items) {
  const next = await inputDialog("Renomear grupo", `Novo nome para "${name}". Deixe vazio para tirar os servidores do grupo.`, { okText: "Salvar" });
  if (next === null) return;
  const group = next.trim().slice(0, 60) || null;
  try {
    for (const h of items) hosts = await invoke("save_host", { host: { ...h, group } });
    if (groupFilter === name) groupFilter = group;
  } catch (e) { homeNote(String(e), true); }
  renderList();
  renderHome();
}

// ---------- conexao rapida ----------
// Preenche o formulario e deixa o cursor na senha: Enter conecta (vazio usa chave ou agente).
function quickConnect(q) {
  const saved = hosts.find((h) => !isFtp(h) && h.user === q.user && h.host === q.host && h.port === q.port);
  if (saved) return connectHost(saved);
  newConnection();
  $("host").value = q.host;
  $("port").value = q.port;
  $("user").value = q.user;
  $("homeSearch").value = "";
  $("quickGo").hidden = true;
  renderServers();
  $("password").focus();
}

function renderSrvFilters() {
  const box = $("srvFilters");
  if (!box) return;
  box.replaceChildren();
  const onlineCount = hosts.filter((h) => pingMap.get(pingKey(h))?.online).length;
  const defs = [
    ["all", "Todos"],
    ["fav", "Favoritos"],
    ["online", `Online (${onlineCount})`],
    ["ssh", "SSH"],
    ["ftp", "FTP/FTPS"],
  ];
  for (const [k, label] of defs) {
    const b = el("button", "pill" + (srvFilter === k ? " on" : ""), label);
    b.type = "button";
    b.addEventListener("click", () => { srvFilter = k; renderServers(); renderSrvFilters(); });
    box.appendChild(b);
  }
  const rp = el("button", "pill", pingBusy ? "Testando…" : "↻ Ping");
  rp.type = "button";
  rp.title = "Testar conectividade e latência dos servidores";
  rp.addEventListener("click", () => refreshPings());
  box.appendChild(rp);
  const sort = el("select", "srv-sort");
  sort.setAttribute("aria-label", "Ordenar servidores");
  for (const [value, label] of [["recent", "Recentes primeiro"], ["name", "Por nome"]]) sort.appendChild(Object.assign(el("option", "", label), { value }));
  sort.value = getPref("srvSort", "recent");
  sort.addEventListener("change", () => { setPref("srvSort", sort.value); renderServers(); });
  box.appendChild(sort);
}

function renderServers() {
  const grid = $("srvGrid");
  grid.replaceChildren();
  if (!hosts.length) {
    const box = el("div", "empty-state");
    const steps = el("ol", "steps");
    for (const s of ["Clique em Nova conexão e preencha servidor e usuário, ou importe sua lista (MobaXterm, ~/.ssh/config ou backup).",
      "Use uma chave privada, a senha ou o ssh-agent.",
      "Confirme a impressão digital na primeira conexão."]) steps.appendChild(el("li", "", s));
    const quick = el("div", "quick");
    const nb = el("button", "primary", "+ Nova conexão");
    nb.type = "button";
    nb.addEventListener("click", newConnection);
    const ib = el("button", "", "Importar servidores");
    ib.type = "button";
    ib.addEventListener("click", () => $("file").click());
    quick.append(nb, ib);
    box.append(el("h3", "", "Nenhum servidor salvo ainda"), steps, quick);
    grid.appendChild(box);
    return;
  }
  const q = $("homeSearch").value.trim().toLowerCase();
  const quick = parseQuick($("homeSearch").value);
  const shown = hosts.filter((h) => {
    if (groupFilter && (h.group || "").trim() !== groupFilter) return false;
    if (q && !`${h.name} ${h.host} ${h.user} ${h.group || ""}`.toLowerCase().includes(q)) return false;
    if (srvFilter === "fav") return favorites.has(h.name);
    if (srvFilter === "online") return !!pingMap.get(pingKey(h))?.online;
    if (srvFilter === "ssh") return !isFtp(h);
    if (srvFilter === "ftp") return isFtp(h);
    return true;
  });
  if (groupFilter) {
    const chip = el("button", "pill on", `Grupo: ${groupFilter} ×`);
    chip.type = "button";
    chip.title = "Voltar a mostrar todos";
    chip.addEventListener("click", () => { groupFilter = null; renderServers(); });
    const row = el("div", "srv-group");
    row.appendChild(chip);
    chip.style.justifySelf = "start";
    grid.appendChild(row);
  }
  if (!shown.length) {
    const typed = $("homeSearch").value.trim();
    grid.appendChild(el("div", "empty-state", quick ? `Pressione Enter para conectar a ${quick.user}@${quick.host}:${quick.port}.`
      : typed ? `Nenhum servidor encontrado para "${typed}".` : "Nenhum servidor neste filtro."));
    return;
  }
  if (!q && !groupFilter && srvFilter === "all") {
    const groups = new Map();
    for (const h of hosts) {
      const g = (h.group || "").trim();
      if (g) groups.set(g, [...(groups.get(g) || []), h]);
    }
    if (groups.size) {
      const sorted = [...groups].sort(([x], [y]) => x.localeCompare(y, "pt-BR", { sensitivity: "base" }));
      grid.appendChild(groupCards(sorted, { select: (name) => { groupFilter = name; renderServers(); }, openAll: openGroup, rename: renameGroup }));
    }
  }
  const live = liveNames();
  const last = Object.fromEntries(recents.map((r) => [r.name, r.ts]));
  const sections = [];
  const favs = shown.filter((h) => favorites.has(h.name));
  if (favs.length) sections.push(["★ Favoritos", favs]);
  const byGroup = new Map();
  for (const h of shown) {
    if (favorites.has(h.name)) continue;
    const g = (h.group || "").trim();
    if (!byGroup.has(g)) byGroup.set(g, []);
    byGroup.get(g).push(h);
  }
  const names = [...byGroup.keys()].sort((x, y) =>
    x === "" ? 1 : y === "" ? -1 : x.localeCompare(y, "pt-BR", { sensitivity: "base" }));
  // Os grupos tem cartoes proprios: abaixo vem uma lista so, sem repetir os titulos.
  const others = names.flatMap((g) => byGroup.get(g));
  if (others.length) sections.push([groupFilter || "Servidores salvos", others]);
  for (const [title, items] of sections) {
    const sec = el("div", "srv-group");
    const h4 = el("h4", "", title);
    h4.appendChild(el("span", "n", String(items.length)));
    const cards = el("div", "srv-cards");
    const byName = (a, b) => a.name.localeCompare(b.name, "pt-BR", { sensitivity: "base" });
    items.sort(getPref("srvSort", "recent") === "name" ? byName
      : (a, b) => (live.has(b.name) - live.has(a.name)) || (last[b.name] || 0) - (last[a.name] || 0) || byName(a, b));
    for (const h of items) cards.appendChild(serverCard(h, live.has(h.name), last[h.name]));
    sec.append(h4, cards);
    grid.appendChild(sec);
  }
}

function renderLive() {
  const open = tabs.filter((t) => t.id !== null || t.reconnecting);
  $("liveCard").hidden = !open.length;
  const ul = $("live");
  ul.replaceChildren();
  for (const t of open) {
    const li = el("li");
    const st = el("span", "state" + (t.reconnecting ? " wait" : t.closed ? " off" : ""));
    st.title = t.reconnecting ? "Reconectando" : t.closed ? "Encerrada" : "Conectada";
    const info = el("div", "li-info");
    const busy = t.queue.filter((j) => j.state === "running" || j.state === "queued").length;
    const sub = t.local ? "terminal local" : `${t.host.user}@${t.host.host}:${t.host.port}`;
    info.append(el("div", "li-name", t.title), el("small", "", sub + (busy ? ` · ${pl(busy, "transferência", "transferências")}` : "")));
    li.append(st, info);
    li.title = "Abrir a aba";
    li.addEventListener("click", () => activate(t));
    ul.appendChild(li);
  }
}

function renderRecent() {
  const ul = $("recent");
  ul.replaceChildren();
  const recent = recents.slice(0, RECENT_SHOWN);
  $("clearRecent").hidden = !recent.length && !activityLog.length;
  if (!recent.length && !activityLog.length) {
    ul.appendChild(el("li", "empty", "Nenhuma atividade ainda. Suas conexões e transferências aparecem aqui."));
    return;
  }
  for (const act of activityLog.slice(0, 4)) {
    const li = el("li");
    const st = el("span", "state" + (act.kind === "sftp" ? " wait" : ""));
    const info = el("div", "li-info");
    info.append(el("div", "li-name", act.title), el("small", "", act.detail));
    li.append(st, info, el("span", "when", ago(act.ts)));
    ul.appendChild(li);
  }
  const live = liveNames();
  const seenAct = new Set(activityLog.slice(0, 4).map((a) => a.title));
  for (const r of recent) {
    if (seenAct.has(r.name)) continue;
    const li = el("li");
    const info = el("div", "li-info");
    info.append(el("div", "li-name", r.name),
      el("small", "", (isFtp(r) ? `${r.protocol.toUpperCase()} · ` : "") + `${r.user}@${r.host}:${r.port}` + (r.jump ? ` · via ${r.jump}` : "")));
    const rm = el("button", "rm", "×");
    rm.type = "button";
    rm.title = "Remover dos recentes";
    rm.addEventListener("click", (e) => { e.stopPropagation(); removeRecent(r.name); });
    const saved = hosts.find((x) => x.name === r.name); // o icone vem do servidor salvo
    li.append(avatarFor(r.name, live.has(r.name), saved ? saved.group : r.group, saved && saved.icon), info, el("span", "when", ago(r.ts)), rm);
    li.title = "Clique para conectar";
    li.addEventListener("click", () => {
      const saved = hosts.find((h) => h.name === r.name);
      connectHost(saved || { ...r, key_path: r.key_path || null });
    });
    ul.appendChild(li);
  }
}

function renderHome() {
  if (!homeReady) return;
  $("heroSub").textContent = `${appVersion ? `v${appVersion} · ` : ""}Acesso a servidores por terminal, SFTP e FTP/FTPS`;
  renderSrvFilters();
  renderServers();
  renderTelemetryCard();
  renderLive();
  renderRecent();
}
$("homeSearch").addEventListener("input", () => {
  $("quickGo").hidden = !parseQuick($("homeSearch").value);
  renderServers();
});
$("homeSearch").addEventListener("keydown", (e) => { // Enter: ssh usuario@host, ou o unico servidor que sobrar
  if (e.key !== "Enter") return;
  e.preventDefault();
  const quick = parseQuick(e.target.value);
  if (quick) return quickConnect(quick);
  const q = e.target.value.trim().toLowerCase();
  const m = hosts.filter((h) => `${h.name} ${h.host} ${h.user} ${h.group || ""}`.toLowerCase().includes(q));
  if (q && m.length === 1) connectHost(m[0]);
});
$("quickGo").addEventListener("click", () => { const q = parseQuick($("homeSearch").value); if (q) quickConnect(q); });
$("clearRecent").addEventListener("click", async () => {
  if (!(await confirmDialog("Limpar recentes", "Remover todas as conexões recentes da tela inicial? Os servidores salvos não são afetados.", "Limpar"))) return;
  try { await invoke("recents_clear"); recents = []; } catch (e) { statusNote(String(e)); }
  renderHome();
});
$("homeImport").addEventListener("click", () => $("file").click());
if (isTauri) $("homeLocal").addEventListener("click", () => openLocal("powershell", "PowerShell"));
else $("homeLocal").style.display = "none"; // terminal local so no desktop
function pollVisibleMetrics() {
  const sshTabs = tabs.filter((t) => t.id !== null && !t.closed && !t.local && !t.ftp && !t.monPaused);
  shell?.tick();
  if (!sshTabs.length) return;
  if (!activeTab) {
    for (const t of sshTabs) pollTabMetrics(t);
  } else {
    // Paineis visiveis com monitor aberto; a aba ativa tambem, mais espacada, para o rodape.
    for (const t of sshTabs) {
      if (!shownTabs().includes(t) || (!t.monOpen && t !== activeTab)) continue;
      if (Date.now() - (t.polledAt || 0) >= (t.monOpen ? 0 : 10000)) pollTabMetrics(t);
    }
  }
}
setInterval(() => { // atualiza "ha X min" enquanto a tela inicial esta visivel
  if (document.hidden) return;
  if (!activeTab && !document.querySelector(".popmenu")) { renderHome(); refreshPings(); }
}, 30000);
setInterval(() => {
  if (document.hidden) return;
  pollVisibleMetrics();
}, 2500);
document.addEventListener("visibilitychange", () => {
  if (document.hidden) return;
  if (!activeTab && !document.querySelector(".popmenu")) { renderHome(); refreshPings(); }
  pollVisibleMetrics();
});

// ---------- menu e atalhos ----------
// Em janelas estreitas a barra lateral comeca recolhida (o menu Exibir a abre).
const narrowMq = window.matchMedia("(max-width: 820px)");
const applyNarrow = () => {
  document.body.classList.add("no-sidebar"); // o menu lateral ja navega; a lista abre por Ctrl+Shift+B
  requestAnimationFrame(() => { if (activeTab) activeTab.fit.fit(); });
};
narrowMq.addEventListener("change", applyNarrow);
applyNarrow();

function toggleSidebar() { document.body.classList.toggle("no-sidebar"); shell?.render(); requestAnimationFrame(() => activeTab && activeTab.fit.fit()); }
function toggleActiveFiles() { if (activeTab && !activeTab.closed && !activeTab.local && !activeTab.ftp) toggleFiles(activeTab); }
function zoomTerm(delta) {
  termFont = delta === 0 ? 14 : Math.min(28, Math.max(9, termFont + delta));
  setPref("font", termFont);
  for (const t of tabs) t.term.options.fontSize = termFont;
  if (activeTab) activeTab.fit.fit();
}

const SHORTCUTS = [
  ["Ctrl+Shift+N", "Nova conexão"],
  ["Ctrl+Shift+P", "Ir para ou executar (paleta)"],
  ["Ctrl+Shift+F", "Mostrar/ocultar painel de arquivos"],
  ["Ctrl+Shift+B", "Mostrar/ocultar barra lateral"],
  ["Ctrl+Shift+K", "Buscar no terminal"],
  ["Ctrl+C / Ctrl+Shift+C", "Copiar seleção (Ctrl+C só com texto selecionado)"],
  ["Ctrl+V / Ctrl+Shift+V", "Colar"],
  ["Botão direito", "Copiar seleção, ou colar se nada estiver selecionado"],
  ["Ctrl+S", "Salvar (no editor de arquivos)"],
  ["Esc", "Fechar janela ou editor"],
];

const MENUS = [
  { label: "Arquivo", items: [
    { label: "Nova conexão", hint: "Ctrl+Shift+N", run: newConnection },
    { label: "Importar servidores…", run: () => $("file").click() },
    { label: "Exportar servidores…", run: exportHosts },
    ...(isTauri ? [
      "-",
      { label: "Novo terminal local: PowerShell", run: () => openLocal("powershell", "PowerShell") },
      { label: "Novo terminal local: Prompt de Comando", run: () => openLocal("cmd", "CMD") },
      { label: "Novo terminal local: WSL", run: () => openLocal("wsl", "WSL") },
      "-",
      { label: "Sair", run: () => getCurrentWindow().close() },
    ] : []),
  ] },
  { label: "Exibir", items: [
    { label: "Ir para ou executar…", hint: "Ctrl+Shift+P", run: () => shell.openPalette() },
    { label: "Barra lateral", hint: "Ctrl+Shift+B", run: toggleSidebar },
    { label: "Painel de arquivos (SFTP)", hint: "Ctrl+Shift+F", run: toggleActiveFiles },
    { label: "Buscar no terminal", hint: "Ctrl+Shift+K", run: openSearch },
    { label: "Adicionar painel (até quatro sessões)", run: addPane },
    { label: "Voltar a um painel só", run: unsplit },
    { label: "Enviar para todas as abas (broadcast)", run: toggleBroadcast },
    { label: "Ligar/desligar reconexão automática", run: toggleAutoReconnect },
    { label: "Inatividade", items: [
      { label: "Desligado", checked: () => idleMinutes === 0, run: () => setIdleTimeout(0) },
      { label: "15 min", checked: () => idleMinutes === 15, run: () => setIdleTimeout(15) },
      { label: "30 min", checked: () => idleMinutes === 30, run: () => setIdleTimeout(30) },
      { label: "1 hora", checked: () => idleMinutes === 60, run: () => setIdleTimeout(60) },
    ] },
    { label: "Servidores conhecidos…", run: showKnownHosts },
    ...(isTauri ? [{ label: "Senha mestra…", run: configureMaster }] : []),
    ...(isTauri ? [{ label: "Túneis de porta…", run: showTunnels }, { label: "Registrar sessão em arquivo (liga/desliga)", run: toggleLog }] : []),
    "-",
    { label: "Tema", items: Object.entries(THEMES).map(([key, t]) => ({
      label: t.label, checked: () => themeName === key, run: () => setTheme(key),
    })) },
    { label: "Fonte do terminal", items: [
      { label: "Aumentar fonte", run: () => zoomTerm(1) },
      { label: "Diminuir fonte", run: () => zoomTerm(-1) },
      { label: "Tamanho padrão", run: () => zoomTerm(0) },
    ] },
  ] },
  { label: "Ajuda", items: [
    { label: "Atalhos de teclado", run: showShortcuts },
    ...(isTauri ? [{ label: "Verificar atualizações…", run: () => checkUpdate(false) }] : []),
    { label: "Sobre o AceSSH", run: showAbout },
  ] },
];

function buildMenubar() {
  const bar = $("menubar");
  const brand = document.createElement("div");
  brand.className = "brand";
  const logo = document.createElement("img");
  logo.src = "/logo.svg";
  logo.alt = "";
  const brandText = document.createElement("span");
  brandText.textContent = "AceSSH";
  brand.append(logo, brandText);
  bar.appendChild(brand);
  const menus = [];
  const closeAll = () => menus.forEach((m) => m.classList.remove("open"));
  const renderItems = (container, items) => {
    for (const it of items) {
      if (it === "-") {
        const sep = document.createElement("div");
        sep.className = "menu-sep";
        container.appendChild(sep);
        continue;
      }
      if (it.items) {
        const sub = document.createElement("div");
        sub.className = "menu-sub";
        const b = document.createElement("button");
        b.type = "button";
        b.className = "menu-item";
        const l = document.createElement("span");
        l.textContent = it.label;
        const arr = document.createElement("span");
        arr.className = "hint";
        arr.textContent = "▸";
        b.append(l, arr);
        const subPanel = document.createElement("div");
        subPanel.className = "menu-panel";
        renderItems(subPanel, it.items);
        b.addEventListener("click", (e) => { e.stopPropagation(); sub.classList.toggle("open"); });
        sub.append(b, subPanel);
        container.appendChild(sub);
        continue;
      }
      const b = document.createElement("button");
      b.type = "button";
      b.className = "menu-item";
      const l = document.createElement("span");
      let isChecked = false;
      if (it.checked) { try { isChecked = !!it.checked(); } catch { isChecked = false; } }
      l.textContent = (isChecked ? "✓ " : "") + it.label;
      b.appendChild(l);
      if (it.hint) {
        const hint = document.createElement("span");
        hint.className = "hint";
        hint.textContent = it.hint;
        b.appendChild(hint);
      }
      b.addEventListener("click", () => { closeAll(); it.run(); });
      container.appendChild(b);
    }
  };
  for (const m of MENUS) {
    const wrap = document.createElement("div");
    wrap.className = "menu";
    const btn = document.createElement("button");
    btn.type = "button";
    btn.textContent = m.label;
    const panel = document.createElement("div");
    panel.className = "menu-panel";
    renderItems(panel, m.items);
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      const was = wrap.classList.contains("open");
      closeAll();
      if (!was) {
        panel.replaceChildren();
        renderItems(panel, m.items);
        wrap.classList.add("open");
      }
    });
    btn.addEventListener("mouseenter", () => { // com um menu aberto, passar o mouse troca de menu
      if (menus.some((x) => x.classList.contains("open"))) { closeAll(); wrap.classList.add("open"); }
    });
    wrap.append(btn, panel);
    bar.appendChild(wrap);
    menus.push(wrap);
  }
  document.addEventListener("click", closeAll);
  window.addEventListener("blur", closeAll);
  document.addEventListener("keydown", (e) => { if (e.key === "Escape") closeAll(); });
  buildWindowControls(bar, brand);
}

// Barra de titulo propria (desktop): a janela nao tem a barra do Windows
// ("decorations": false), entao a barra de menu arrasta a janela e leva os botoes.
function buildWindowControls(bar, brand) {
  if (!isTauri) return;
  document.body.classList.add("frameless");
  const win = getCurrentWindow();
  // So o proprio elemento marcado arrasta (os menus continuam clicaveis);
  // duplo clique nele maximiza/restaura, como na barra do Windows.
  const drag = document.createElement("div");
  drag.className = "drag";
  drag.setAttribute("data-tauri-drag-region", "");
  brand.setAttribute("data-tauri-drag-region", "");
  for (const c of brand.children) c.setAttribute("data-tauri-drag-region", "");
  bar.setAttribute("data-tauri-drag-region", "");
  const ctl = document.createElement("div");
  ctl.className = "winctl";
  const mk = (glyph, title, cls, run) => {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = glyph;
    b.title = title;
    b.setAttribute("aria-label", title);
    if (cls) b.className = cls;
    b.addEventListener("click", (e) => { e.stopPropagation(); run(); });
    ctl.appendChild(b);
    return b;
  };
  // Glifos da fonte de icones do Windows (Segoe Fluent Icons / MDL2 Assets).
  mk("", "Minimizar", "", () => win.minimize());
  const max = mk("", "Maximizar", "", () => win.toggleMaximize());
  mk("", "Fechar", "close", () => win.close());
  const sync = async () => {
    try {
      const m = await win.isMaximized();
      max.textContent = m ? "" : "";
      max.title = m ? "Restaurar" : "Maximizar";
      max.setAttribute("aria-label", max.title);
      document.body.classList.toggle("maximized", m);
    } catch { /* sem permissao: mantem o icone */ }
  };
  win.onResized(sync).catch(() => {});
  sync();
  bar.append(drag, ctl);
}
buildMenubar();

// Tudo o que a paleta sabe abrir ou executar, montado na hora em que ela abre.
function paletteCommands() {
  const out = [];
  for (const t of tabs) out.push({ kind: "Sessão", label: t.title, detail: t.closed ? "encerrada" : "aberta", run: () => activate(t) });
  for (const h of hosts) out.push({ kind: "Servidor", label: h.name, detail: `${h.user}@${h.host}`, run: () => connectHost(h) });
  if (activeTab && !activeTab.closed && !activeTab.ftp) {
    for (const s of snippets) out.push({ kind: "Snippet", label: s.name, detail: s.command.split("\n")[0], run: () => runSnippet(s) });
  }
  const walk = (items, prefix) => {
    for (const it of items) {
      if (it === "-") continue;
      if (it.items) walk(it.items, `${prefix}${it.label}: `);
      else if (it.label !== "Ir para ou executar…") out.push({ kind: "Ação", label: prefix + it.label, detail: it.hint, run: it.run });
    }
  };
  for (const m of MENUS) walk(m.items, "");
  return out;
}

function buildPaletteButton() {
  const b = el("button");
  b.id = "palbtn";
  b.type = "button";
  b.append(el("span", "", "Ir para ou executar…"), el("span", "", "Ctrl+Shift+P"));
  b.addEventListener("click", (e) => { e.stopPropagation(); shell.openPalette(); });
  const bar = $("menubar");
  bar.insertBefore(b, bar.querySelector(".winctl"));
}
buildPaletteButton();

shell = initShell({
  isTauri,
  activeTab: () => activeTab,
  activate,
  sidebarPane: () => ($("paneSnips").hidden ? "hosts" : "snips"),
  showSidebarTab,
  toggleSidebar,
  toggleActiveFiles,
  toggleMonitor,
  addPane,
  unsplit,
  isSplit: () => grouped(),
  sessionCount: () => tabs.filter((t) => !t.closed).length,
  showSessions: () => { const t = activeTab || group[0] || tabs[tabs.length - 1]; if (t) activate(t); },
  toggleBroadcast,
  isBroadcast: () => broadcast,
  openSearch,
  toggleLog,
  showTunnels,
  showKnownHosts,
  showShortcuts,
  openTransfers: () => openTransfersModal(null),
  pendingTransfers: () => tabs.flatMap((t) => t.queue).filter((j) => j.state === "running" || j.state === "queued").length,
  reconnect: manualReconnectTab,
  humanSize,
  commands: paletteCommands,
});

window.addEventListener("keydown", (e) => {
  if (!(e.ctrlKey && e.shiftKey) || document.querySelector(".modal-back")) return;
  const k = e.key.toLowerCase();
  const action = { n: newConnection, f: toggleActiveFiles, b: toggleSidebar, k: openSearch, p: () => shell.openPalette() }[k];
  if (action) { e.preventDefault(); e.stopPropagation(); action(); }
}, true);

invoke("app_info").then((v) => { appVersion = v; updateStatus(); renderHome(); }).catch(() => {});

// ---------- abas persistentes (so a lista de servidores, nunca senhas) ----------
let restoring = false; // durante a restauracao a lista salva nao e regravada
function persistTabs() {
  if (restoring) return;
  const open = tabs.filter((t) => !t.local && (!t.closed || t.reconnecting)).map((t) => t.host);
  setPref("tabs", JSON.stringify(open));
}

async function jumpArgs(h) {
  if (!h.jump) return null;
  const j = hosts.find((x) => x.name === h.jump);
  if (!j) throw new Error(`o servidor intermediário "${h.jump}" não está salvo`);
  let pw = await vaultGet(j);
  if (!j.key_path && !pw) {
    pw = await inputDialog("Servidor intermediário", `Senha de ${j.user}@${j.host} (deixe vazio para tentar o ssh-agent):`, { password: true, okText: "Continuar" });
    if (pw === null) throw new Error("conexão cancelada");
  }
  return { host: j.host, port: j.port, user: j.user, key_path: j.key_path, password: pw || null };
}

async function connectArgs(tab) {
  const h = tab.host;
  return {
    host: h.host,
    port: h.port,
    user: h.user,
    key_path: h.key_path,
    password: tab.pw || null,
    cols: tab.term.cols,
    rows: tab.term.rows,
    jump: await jumpArgs(h),
    protocol: h.protocol || null,
  };
}

// ---------- reconexao automatica, manual e timer de inatividade ----------
let autoReconnect = true;
let idleMinutes = 0;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function toggleAutoReconnect() {
  autoReconnect = !autoReconnect;
  setPref("reconnect", autoReconnect ? "on" : "off");
  statusNote(`Reconexão automática ${autoReconnect ? "ligada" : "desligada"}.`);
}

function setIdleTimeout(mins) {
  idleMinutes = mins;
  setPref("idle_timeout", String(mins));
  for (const t of tabs) t.lastActivity = Date.now();
  statusNote(mins > 0 ? `Desconexão por inatividade: ${mins} min.` : "Desconexão por inatividade desligada.");
}

async function manualReconnectTab(tab) {
  if (!tab || !tab.host || tab.reconnecting) return;
  tab.reconnecting = true;
  tab.idleClosed = false;
  renderTabs();
  if (!tab.ftp) tab.term.write("\r\n\x1b[36m[reconectando…]\x1b[0m");
  try {
    if (tab.id !== null) { tabsById.delete(tab.id); pending.delete(tab.id); await invoke("ssh_close", { id: tab.id }).catch(() => {}); }
    const id = await invoke("ssh_connect", { args: await connectArgs(tab) });
    if (!tabs.includes(tab)) { invoke("ssh_close", { id }).catch(() => {}); return; }
    tab.id = id;
    tabsById.set(id, tab);
    tab.closed = false;
    tab.reconnecting = false;
    tab.lastActivity = Date.now();
    flushPending(tab, id);
    if (tab.logPath) invoke("log_start", { id, path: tab.logPath, title: tab.title }).catch(() => { tab.logging = false; });
    if (tab.ftp || tab.filesOpen) { tab.cwd = null; loadFiles(tab, null); }
    else tab.term.write("\r\n\x1b[32m[reconectado]\x1b[0m\r\n");
    renderTabs();
    persistTabs();
  } catch (err) {
    tab.reconnecting = false;
    if (!tab.ftp) tab.term.write(`\r\n\x1b[31m[falhou: ${err}]\x1b[0m\r\n`);
    else statusNote(`Reconectar ${tab.title}: ${err}`);
    renderTabs();
  }
}

setInterval(() => {
  prunePending();
  if (!idleMinutes) return;
  const limit = idleMinutes * 60_000;
  const now = Date.now();
  for (const tab of tabs) {
    if (tab.id === null || tab.closed || tab.local || tab.reconnecting) continue;
    if (tab.queue.some((j) => j.state === "running" || j.state === "queued")) continue;
    if (tab.tunnels) continue; // tunel aberto: a sessao esta em uso
    if (now - tab.lastActivity < limit) continue;
    const oldId = tab.id;
    tab.idleClosed = true;
    tab.closed = true;
    tabsById.delete(oldId);
    pending.delete(oldId);
    invoke("ssh_close", { id: oldId }).catch(() => {});
    if (!tab.ftp) tab.term.write(`\r\n\x1b[33m[desconectado por inatividade (${idleMinutes} min) — clique em Reconectar ou pressione Enter]\x1b[0m\r\n`);
    showToast("err", `${tab.title} desconectado`, `Inatividade de ${idleMinutes} min`, () => activate(tab));
    renderTabs();
    persistTabs();
  }
}, 15_000);

async function reconnectTab(tab, oldId) {
  tab.reconnecting = true;
  tabsById.delete(oldId);
  pending.delete(oldId);
  invoke("ssh_close", { id: oldId }).catch(() => {});
  const delays = [2, 5, 10, 20, 30];
  for (let i = 0; i < delays.length; i++) {
    if (!tabs.includes(tab)) return; // aba fechada pelo usuario
    tab.term.write(`\r\n\x1b[33m[conexão perdida — reconectando em ${delays[i]}s (${i + 1}/${delays.length})]\x1b[0m`);
    await sleep(delays[i] * 1000);
    if (!tabs.includes(tab)) return;
    try {
      const id = await invoke("ssh_connect", { args: await connectArgs(tab) });
      if (!tabs.includes(tab)) { invoke("ssh_close", { id }).catch(() => {}); return; }
      tab.id = id;
      tabsById.set(id, tab);
      tab.closed = false;
      tab.reconnecting = false;
      flushPending(tab, id);
      if (tab.logPath) invoke("log_start", { id, path: tab.logPath, title: tab.title }).catch(() => { tab.logging = false; });
      tab.term.write("\r\n\x1b[32m[reconectado]\x1b[0m\r\n");
      renderTabs();
      persistTabs();
      return;
    } catch (err) {
      const m = String(err);
      tab.term.write(`\r\n\x1b[31m[falhou: ${m}]\x1b[0m`);
      // Erros que repetir nao resolve: cancelamento, chave alterada, credenciais.
      if (/cancelad|MUDOU|não foi confirmada|incorret|recusadas|não encontrado/i.test(m)) break;
    }
  }
  tab.reconnecting = false;
  tab.term.write("\r\n\x1b[33m[não foi possível reconectar — feche a aba]\x1b[0m\r\n");
  renderTabs();
}

// Aba FTP/FTPS: sem terminal, so o painel de arquivos ocupando a aba.
function makeFtpTab(tab) {
  tab.ftp = true;
  tab.filesOpen = true;
  tab.el.classList.add("ftp");
  tab.fp.el.style.display = "flex";
  if (tab.host.protocol === "ftp") {
    const w = document.createElement("div");
    w.className = "fwarn";
    w.textContent = "FTP sem criptografia: senha e arquivos trafegam abertos na rede.";
    tab.fp.el.prepend(w);
  }
}

async function openConnection(h, password) {
  await eventsReady;
  const tab = createTab(h.name);
  tab.host = h;
  tab.pw = password || null; // so em memoria, para reconectar; some ao fechar a aba
  if (isFtp(h)) { makeFtpTab(tab); renderTabs(); }
  try {
    const id = await invoke("ssh_connect", { args: await connectArgs(tab) });
    if (!tabs.includes(tab)) { invoke("ssh_close", { id }).catch(() => {}); return false; } // aba fechada no meio
    tab.id = id;
    tabsById.set(id, tab);
    flushPending(tab, id);
    renderTabs(); // a barra da sessao depende do id
    if (tab.ftp) loadFiles(tab, null);
    else if (pendingFilesOpen) { pendingFilesOpen = false; toggleFiles(tab); }
    persistTabs();
    addRecent(h);
    logActivity("connect", h.name, `Conectado · ${h.user}@${h.host}:${h.port}`);
    if (!tab.ftp) {
      pollTabMetrics(tab).then(() => setTimeout(() => pollTabMetrics(tab), 900));
    }
    return true;
  } catch (err) {
    pendingFilesOpen = false;
    removeTab(tab);
    activate(null);
    msg(`${h.name}: ${err}`, true);
    return false;
  }
}

form.addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const h = currentHost();
  if (!h.host || !h.user) return msg("Informe servidor e usuário.", true);
  msg("Conectando...");
  let pw = $("password").value;
  const remember = $("remember").checked;
  if (!pw && remember) pw = (await vaultGet(h)) || ""; // usa a senha do cofre
  if (await openConnection(h, pw)) {
    if (isTauri) {
      if (remember && $("password").value) vaultSave(h, $("password").value);
      else if (!remember) vaultDelete(h);
    }
    $("password").value = "";
    msg("");
    if (hosts.some((x) => x.name === h.name)) { selected = null; setFormOpen(false); renderList(); }
  }
});

// Ao abrir o app, reconecta as abas que estavam abertas e usam chave (sem senha).
async function restoreTabs() {
  const saved = parseList(getPref("tabs", "[]"));
  const layout = parseList(getPref("layout", "[]")); // lido antes de abrir as sessoes
  const needPassword = [];
  restoring = true;
  for (const h of saved) {
    if (!h || !h.host || !h.user) continue;
    if (h.key_path) await openConnection(h, null);
    else needPassword.push(h.name);
  }
  restoring = false;
  const restored = [];
  for (const name of layout.slice(0, MAX_PANES)) {
    const tab = tabs.find((t) => t.host && !t.local && t.host.name === name && !restored.includes(t));
    if (tab) restored.push(tab);
  }
  if (restored.length > 1) {
    group = restored;
    activate(group[0]);
  }
  if (needPassword.length) {
    msg(`Reabra manualmente (pedem senha): ${needPassword.join(", ")}`);
  }
}

// Uma vez so: leva para o banco o que versoes antigas guardavam no localStorage
// e apaga as chaves de la. Cada chave so e apagada se a gravacao deu certo.
async function migrateLocalStorage() {
  let moved = 0; // itens levados para o banco (para o resumo da migracao)
  let ls = null;
  try { ls = window.localStorage; } catch { return 0; }
  if (!ls) return 0;
  const PREF_KEYS = { "acessh.theme": "theme", "acessh.font": "font", "acessh.groups.collapsed": "groups.collapsed", "acessh.reconnect": "reconnect", "acessh.tabs": "tabs" };
  for (const [old, key] of Object.entries(PREF_KEYS)) {
    const v = ls.getItem(old);
    if (v === null) continue;
    try {
      if (!(key in prefs)) { await invoke("pref_set", { key, value: v }); prefs[key] = v; }
      ls.removeItem(old);
      moved++;
    } catch { /* tenta de novo na proxima vez */ }
  }
  const favs = ls.getItem("acessh.favorites");
  if (favs !== null) {
    try {
      for (const name of parseList(favs)) if (typeof name === "string") { await invoke("favorite_set", { name, on: true }); moved++; }
      ls.removeItem("acessh.favorites");
    } catch { /* tenta de novo */ }
  }
  const rec = ls.getItem("acessh.recent");
  if (rec !== null) {
    try {
      for (const r of parseList(rec).reverse()) {
        if (r && r.name && r.host && r.user) { await invoke("recent_add", { host: hostFields(r), ts: Number(r.ts) || null }); moved++; }
      }
      ls.removeItem("acessh.recent");
    } catch { /* tenta de novo */ }
  }
  ls.removeItem("acessh.lastSeen"); // derivado dos recentes agora
  return moved;
}

// Resumo da migracao para o SQLite. So aparece quando havia dados antigos (arquivos .json /
// known_hosts ou localStorage); fica na tela ate o usuario fechar. Problemas (arquivo ilegivel,
// mantido no disco) voltam a aparecer a cada abertura enquanto o arquivo existir.
function showMigration(rep, browserItems) {
  const box = $("migNote");
  const fileItems = rep ? rep.hosts + rep.snippets + rep.known_hosts : 0;
  const problems = rep ? rep.problems : [];
  if (!fileItems && !browserItems && !problems.length) return;
  box.replaceChildren();
  const head = el("div", "mig-head", problems.length && !fileItems && !browserItems
    ? "Alguns dados antigos não puderam ser migrados para o banco"
    : "Seus dados agora ficam no banco SQLite (acessh.db)");
  const ok = el("button", "", "Entendi");
  ok.type = "button";
  ok.addEventListener("click", () => { box.hidden = true; });
  head.appendChild(ok);
  const ul = el("ul");
  if (rep && rep.hosts) ul.appendChild(el("li", "", pl(rep.hosts, "servidor importado", "servidores importados")));
  if (rep && rep.snippets) ul.appendChild(el("li", "", pl(rep.snippets, "snippet importado", "snippets importados")));
  if (rep && rep.known_hosts) ul.appendChild(el("li", "", pl(rep.known_hosts, "impressão digital importada", "impressões digitais importadas")));
  if (browserItems) ul.appendChild(el("li", "", `${pl(browserItems, "item", "itens")} do navegador (favoritos, recentes e preferências)`));
  for (const p of problems) ul.appendChild(el("li", "err", p));
  box.append(head, ul);
  if (rep && rep.removed.length) {
    const sm = el("small", "", `Arquivos antigos apagados: ${rep.removed.join(", ")}`);
    box.appendChild(sm);
  }
  box.hidden = false;
}

// ---------- senha mestra (so no desktop) ----------
// Janela de senhas. `check` roda a operacao; se falhar, o erro aparece e a janela fica.
function masterDialog(title, message, fields, okText, check, cancelable = true) {
  return new Promise((resolve) => {
    const back = el("div", "modal-back");
    const box = el("form", "modal");
    const inputs = fields.map((label) => {
      const wrap = el("label", "field", label);
      const input = Object.assign(el("input"), { type: "password", autocomplete: "off" });
      wrap.appendChild(input);
      return { wrap, input };
    });
    const err = el("p");
    err.style.color = "var(--danger)";
    const btns = el("div", "modal-btns");
    const close = (done) => { back.remove(); resolve(done); };
    if (cancelable) {
      const no = el("button", "", "Cancelar");
      no.type = "button";
      no.addEventListener("click", () => close(false));
      btns.appendChild(no);
      box.addEventListener("keydown", (e) => { if (e.key === "Escape") close(false); });
    }
    if (!cancelable && isTauri) {
      const quit = el("button", "", "Sair do AceSSH");
      quit.type = "button";
      quit.addEventListener("click", () => getCurrentWindow().close());
      btns.appendChild(quit);
    }
    const ok = el("button", "primary", okText);
    ok.type = "submit";
    btns.appendChild(ok);
    box.addEventListener("submit", async (e) => {
      e.preventDefault();
      err.textContent = "";
      ok.disabled = true;
      try { await check(inputs.map((i) => i.input.value)); close(true); }
      catch (e2) { err.textContent = String(e2.message || e2); ok.disabled = false; inputs[0].input.select(); }
    });
    box.append(el("h3", "", title), el("p", "", message), ...inputs.map((i) => i.wrap), err, btns);
    back.appendChild(box);
    document.body.appendChild(back);
    inputs[0].input.focus();
  });
}

const sameOrThrow = (a, b) => { if (a !== b) throw new Error("As duas senhas não são iguais."); };

async function unlockVault() {
  const status = await invoke("master_status").catch(() => null);
  if (!status || status.unlocked) return;
  await masterDialog("Cofre bloqueado", "Informe a senha mestra para abrir seus servidores.", ["Senha mestra"], "Abrir",
    ([password]) => invoke("master_unlock", { password }), false);
}

async function configureMaster() {
  let status;
  try { status = await invoke("master_status"); } catch (e) { return statusNote(String(e)); }
  if (!status.enabled) {
    const done = await masterDialog("Ativar senha mestra",
      "O banco com servidores, snippets e impressões digitais passa a ser gravado cifrado, e a senha será pedida a cada abertura.\n\nNão há recuperação: esquecendo a senha, esses dados são perdidos. Exporte seus servidores antes, se quiser uma cópia.",
      ["Nova senha mestra (mínimo de 8 caracteres)", "Repita a senha"], "Cifrar",
      async ([a, b]) => { sameOrThrow(a, b); await invoke("master_enable", { password: a }); });
    if (done) statusNote("Senha mestra ativada.");
    return;
  }
  const changed = await masterDialog("Trocar ou remover a senha mestra",
    "Para trocar, preencha os três campos. Para remover a proteção, preencha só a senha atual: o banco volta a ser gravado sem cifra.",
    ["Senha atual", "Nova senha", "Repita a nova senha"], "Aplicar",
    async ([old, a, b]) => {
      sameOrThrow(a, b);
      if (a) return invoke("master_change", { old, password: a });
      if (!(await confirmDialog("Remover senha mestra", "O banco voltará a ficar sem cifra no disco. Continuar?", "Remover", true, true))) throw new Error("Nada foi alterado.");
      return invoke("master_disable", { password: old });
    });
  if (changed) statusNote("Senha mestra atualizada.");
}

// ---------- atualizacao (so no desktop) ----------
// `silent` = verificacao na partida: so aparece se houver versao nova.
async function checkUpdate(silent = false) {
  let info;
  try {
    info = await invoke("update_check");
  } catch (e) {
    if (!silent) infoMessage("Atualização", String(e));
    return;
  }
  if (!info) {
    if (!silent) infoMessage("Atualização", "Você já está na versão mais recente.");
    return;
  }
  if (silent) return showToast("ok", `AceSSH ${info.version} disponível`, "Clique para atualizar", () => checkUpdate(false));
  const live = tabs.filter((t) => !t.closed).length;
  const warn = live ? `\n\n${pl(live, "sessão aberta será encerrada", "sessões abertas serão encerradas")}.` : "";
  const ok = await confirmDialog(`Atualizar para ${info.version}`,
    `${info.notes || "Há uma versão nova do AceSSH."}${warn}\n\nO app baixa o instalador, confere a assinatura, instala e reinicia.`, "Atualizar", !!live);
  if (!ok) return;
  statusNote("Baixando a atualização…");
  try { await invoke("update_install"); } catch (e) { infoMessage("Atualização", String(e)); }
}

function infoMessage(title, message) {
  infoDialog((box) => box.append(el("h3", "", title), el("p", "", message)));
}

// Partida: le o banco (preferencias, favoritos, recentes) antes de desenhar.
async function boot() {
  if (isTauri) await unlockVault();
  loadSnippets();
  try { prefs = await invoke("prefs_get"); } catch (e) { prefs = {}; statusNote(`Preferências: ${e}`); }
  const browserItems = await migrateLocalStorage();
  themeName = THEMES[getPref("theme", "padrao")] ? getPref("theme", "padrao") : "padrao";
  termFont = Math.min(28, Math.max(9, Number(getPref("font", 14)) || 14));
  collapsedGroups = new Set(parseList(getPref("groups.collapsed", "[]")));
  autoReconnect = getPref("reconnect", "on") !== "off";
  idleMinutes = Math.max(0, Number(getPref("idle_timeout", "0")) || 0);
  try { favorites = new Set(await invoke("favorites_list")); } catch { /* vazio */ }
  try { recents = await invoke("recents_list"); } catch { /* vazio */ }
  homeReady = true;
  setFormOpen(false);
  updateStatus();
  renderHome();
  try { showMigration(await invoke("migration_report"), browserItems); } catch { showMigration(null, browserItems); }
  await loadHosts();
  refreshPings();
  await restoreTabs();
  if (isTauri) checkUpdate(true);
}
boot();
