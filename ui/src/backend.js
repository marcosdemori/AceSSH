// Camada de transporte: no app desktop usa o Tauri; no navegador usa o
// servidor web (WebSocket com token). O resto da interface nao sabe a diferenca.
import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen as tauriListen } from "@tauri-apps/api/event";

export const isTauri = typeof window !== "undefined" && !!window.__TAURI_INTERNALS__;

let ws = null;
let rid = 0;
const waiting = new Map(); // rid -> {resolve, reject}
const listeners = new Map(); // evento -> [callbacks]
let ready = null;

export function webToken() {
  try { return sessionStorage.getItem("acessh.token") || ""; } catch { return ""; }
}

// Janela de login (usuario+senha, ou so o token no modo de token unico).
function loginDialog(needsUser, reason) {
  return new Promise((resolve) => {
    const back = document.createElement("div");
    back.className = "modal-back";
    const box = document.createElement("form");
    box.className = "modal";
    const h = document.createElement("h3");
    h.textContent = "Entrar no AceSSH";
    const p = document.createElement("p");
    p.textContent = reason || (needsUser ? "Informe seu usuário e senha." : "Informe o token de acesso (impresso no console do servidor).");
    if (reason) p.style.color = "var(--danger)";
    const user = document.createElement("input");
    user.placeholder = "Usuário";
    user.autocomplete = "username";
    const pass = document.createElement("input");
    pass.type = "password";
    pass.placeholder = needsUser ? "Senha" : "Token";
    pass.autocomplete = needsUser ? "current-password" : "off";
    const ok = document.createElement("button");
    ok.type = "submit";
    ok.className = "primary";
    ok.textContent = "Entrar";
    const fields = document.createElement("div");
    fields.style.cssText = "display:grid;gap:10px;margin-bottom:14px";
    if (needsUser) fields.appendChild(user);
    fields.appendChild(pass);
    const btns = document.createElement("div");
    btns.className = "modal-btns";
    btns.appendChild(ok);
    box.append(h, p, fields, btns);
    back.appendChild(box);
    document.body.appendChild(back);
    (needsUser ? user : pass).focus();
    box.addEventListener("submit", (e) => {
      e.preventDefault();
      back.remove();
      resolve(needsUser ? { user: user.value.trim(), password: pass.value } : { auth: pass.value });
    });
  });
}

function connectWeb() {
  if (ready) return ready;
  ready = new Promise((resolve, reject) => {
    const proto = location.protocol === "https:" ? "wss" : "ws";
    ws = new WebSocket(`${proto}://${location.host}/ws`);
    let triedSession = false;
    let needsUser = false;
    const hello = () => ws.send(JSON.stringify({ hello: true }));
    ws.onopen = () => {
      const saved = webToken();
      if (saved) { triedSession = true; ws.send(JSON.stringify({ session: saved })); } else hello();
    };
    ws.onmessage = async (m) => {
      const d = JSON.parse(m.data);
      if (d.authRequired) {
        needsUser = !!d.needsUser;
        ws.send(JSON.stringify(await loginDialog(needsUser, "")));
      } else if (d.authOk) {
        try { sessionStorage.setItem("acessh.token", d.token); } catch { /* sem storage */ }
        resolve();
      } else if (d.authError) {
        if (triedSession) { // sessao antiga expirou: pede login de novo
          triedSession = false;
          try { sessionStorage.removeItem("acessh.token"); } catch { /* sem storage */ }
          hello();
        } else {
          ws.send(JSON.stringify(await loginDialog(needsUser, d.reason || "Falha no login.")));
        }
      } else if (d.event) {
        for (const cb of listeners.get(d.event) || []) cb({ payload: d.payload });
      } else if (d.rid !== undefined) {
        const w = waiting.get(d.rid);
        if (!w) return;
        waiting.delete(d.rid);
        if ("err" in d) w.reject(d.err); else w.resolve(d.ok);
      }
    };
    ws.onclose = () => {
      ready = null;
      reject(new Error("conexão com o servidor encerrada — recarregue a página"));
      for (const w of waiting.values()) w.reject("conexão com o servidor perdida — recarregue a página");
      waiting.clear();
    };
  });
  return ready;
}

export async function invoke(cmd, args = {}) {
  if (isTauri) return tauriInvoke(cmd, args);
  await connectWeb();
  return new Promise((resolve, reject) => {
    const id = ++rid;
    waiting.set(id, { resolve, reject });
    ws.send(JSON.stringify({ rid: id, cmd, args }));
  });
}

export async function listen(event, cb) {
  if (isTauri) return tauriListen(event, cb);
  if (!listeners.has(event)) listeners.set(event, []);
  listeners.get(event).push(cb);
  await connectWeb();
}
