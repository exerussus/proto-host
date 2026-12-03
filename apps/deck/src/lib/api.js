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

export const onAgentAsk = (fn) => listen('agent-ask', (e) => fn(e.payload));
export const onAgentAsked = (fn) => listen('agent-asked', (e) => fn(e.payload));
