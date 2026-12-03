<script>
  import { onMount } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { ptyOpen, ptyWrite, ptyResize, attach } from './api.js';

  // kind: ssh | ph; args — аргументы программы; onReady(id), onExit(code)
  let { kind, args, visible = true, onReady = () => {}, onExit = () => {} } = $props();

  let host;
  let term;
  let fit;
  let id = null;
  let detach = () => {};

  onMount(() => {
    term = new Terminal({
      cursorBlink: true,
      fontFamily: "'Cascadia Mono', Consolas, 'DejaVu Sans Mono', monospace",
      fontSize: 13,
      scrollback: 20000,
      theme: { background: '#0d1117', foreground: '#e6edf3', cursor: '#e6edf3', selectionBackground: '#264f78' },
    });
    fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host);
    fit.fit();
    term.onData((d) => id !== null && ptyWrite(id, d));
    term.onResize(({ cols, rows }) => id !== null && ptyResize(id, cols, rows));
    ptyOpen(kind, args, term.cols, term.rows)
      .then((pid) => {
        id = pid;
        detach = attach(
          pid,
          (bytes) => term.write(bytes),
          (code) => {
            term.write(`\r\n\x1b[90m— завершено (${code})\x1b[0m\r\n`);
            id = null;
            onExit(code);
          },
        );
        onReady(pid);
      })
      .catch((e) => term.write(`\x1b[31m${e}\x1b[0m\r\n`));

    const ro = new ResizeObserver(() => visible && fit.fit());
    ro.observe(host);
    return () => {
      ro.disconnect();
      detach();
      term.dispose();
    };
  });

  $effect(() => {
    if (visible && fit) {
      queueMicrotask(() => {
        fit.fit();
        term.focus();
      });
    }
  });

  export function send(text) {
    if (id !== null) ptyWrite(id, text);
    term?.focus();
  }
</script>

<div class="term" class:hidden={!visible} bind:this={host}></div>

<style>
  .term { position: absolute; inset: 0; padding: 6px 0 0 8px; background: #0d1117; }
  .hidden { visibility: hidden; pointer-events: none; }
</style>
