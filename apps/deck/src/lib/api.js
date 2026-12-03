import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export const state = () => invoke('deck_state');
export const setDeckPath = (path) => invoke('set_deck_path', { path });
export const ph = (server, args) => invoke('ph_json', { server, args });
export const ptyOpen = (kind, args, cols, rows) => invoke('pty_open', { kind, args, cols, rows });
export const ptyWrite = (id, data) => invoke('pty_write', { id, data });
export const ptyResize = (id, cols, rows) => invoke('pty_resize', { id, cols, rows });
export const ptyClose = (id) => invoke('pty_close', { id });
export const agentAnswer = (id, yes) => invoke('agent_answer', { id, yes });
export const agentStatus = () => invoke('agent_status');
export const agentAuto = (minutes) => invoke('agent_auto', { minutes });

// вывод терминалов: один слушатель на всё окно
const sinks = new Map();
const exits = new Map();
const decode = (b64) => Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
listen('pty', (e) => sinks.get(e.payload.id)?.(decode(e.payload.data)));
listen('pty-exit', (e) => exits.get(e.payload.id)?.(e.payload.code));

export function attach(id, onData, onExit) {
  sinks.set(id, onData);
  exits.set(id, onExit);
  return () => {
    sinks.delete(id);
    exits.delete(id);
  };
}

export const on = (event, fn) => listen(event, (e) => fn(e.payload));

const SETTINGS = 'deck.settings';
export const defaults = { autoMinutes: 60, agentTabSeconds: 15, fontSize: 13, asideWidth: 370, folded: {} };
export function loadSettings() {
  try {
    return { ...defaults, ...JSON.parse(localStorage.getItem(SETTINGS) ?? '{}') };
  } catch {
    return { ...defaults };
  }
}
export function saveSettings(s) {
  try {
    localStorage.setItem(SETTINGS, JSON.stringify(s));
  } catch {
    /* хранилище недоступно — настройки живут до закрытия */
  }
}
