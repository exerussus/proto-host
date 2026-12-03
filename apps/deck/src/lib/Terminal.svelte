<script>
  import { onMount } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { ptyOpen, ptyWrite, ptyResize, attach } from './api.js';

  // kind: ssh | ph — настоящий процесс в псевдоконсоли; feed — только показ (команды агента)
  let { kind, args = [], visible = true, fontSize = 13, takeFeed = () => '', onReady = () => {}, onExit = () => {} } = $props();

  let host;
  let term;
  let fit;
  let id = null;
  let detach = () => {};

  const theme = {
    background: '#03080d',
    foreground: '#a7bcc8',
    cursor: '#3cc3e0',
    cursorAccent: '#03080d',
    selectionBackground: 'rgba(60, 195, 224, 0.28)',
    black: '#0c1a26', brightBlack: '#2c4d66',
    red: '#ff6a58', brightRed: '#ff8f80',
    green: '#57d49a', brightGreen: '#8ae8bb',
    yellow: '#f2b33d', brightYellow: '#f7cc75',
    blue: '#2b7f98', brightBlue: '#3cc3e0',
    magenta: '#b48cf0', brightMagenta: '#cdb2f7',
    cyan: '#3cc3e0', brightCyan: '#8fe3f2',
    white: '#a7bcc8', brightWhite: '#dbe8ef',
  };

  onMount(() => {
    term = new Terminal({
      cursorBlink: kind !== 'feed',
      disableStdin: kind === 'feed',
      convertEol: kind === 'feed',
      fontFamily: "'Cascadia Mono', 'JetBrains Mono', Consolas, 'DejaVu Sans Mono', monospace",
      fontSize,
      lineHeight: 1.15,
      scrollback: 20000,
      theme,
    });
    fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host);
    fit.fit();

    if (kind === 'feed') {
      const early = takeFeed();
      if (early) term.write(early);
      onReady(null);
    } else {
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
    }

    const ro = new ResizeObserver(() => visible && fit.fit());
    ro.observe(host);
    return () => {
      ro.disconnect();
      detach();
      term.dispose();
    };
  });

  $effect(() => {
    if (term && term.options.fontSize !== fontSize) {
      term.options.fontSize = fontSize;
      fit?.fit();
    }
  });

  $effect(() => {
    if (visible && fit) {
      queueMicrotask(() => {
        fit.fit();
        if (kind !== 'feed') term.focus();
      });
    }
  });

  export function send(text) {
    if (id !== null) ptyWrite(id, text);
    term?.focus();
  }

  export function write(text) {
    term?.write(text);
  }
</script>

<div class="term" class:hidden={!visible} bind:this={host}></div>

<style>
  .term { position: absolute; inset: 0; padding: 8px 0 0 10px; background: #03080d; }
  .hidden { visibility: hidden; pointer-events: none; }
</style>
