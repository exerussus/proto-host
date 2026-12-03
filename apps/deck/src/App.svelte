<script>
  import { onMount } from 'svelte';
  import Terminal from './lib/Terminal.svelte';
  import * as api from './lib/api.js';

  let deck = $state(null);
  let error = $state('');
  let current = $state(null);
  let tabs = $state([]); // { key, server, kind, args, title, closable, exit }
  let active = $state({}); // сервер → ключ видимой вкладки терминала
  let refs = {};
  let modules = $state({});
  let sites = $state({});
  let filter = $state('');
  let sort = $state({ key: 'id', dir: 1 });
  let confirm = $state(null);
  let asks = $state([]);
  let adding = $state(null);
  let recipeForm = $state(null);
  let editingPath = $state(null);
  let agent = $state(null);
  let jobSeq = 0;

  const server = $derived(deck?.servers.find((s) => s.name === current) ?? null);
  const hasHost = $derived(server?.sets.includes('proto-host') ?? false);
  const groups = $derived(groupActions(server?.actions ?? []));
  const rows = $derived(sortRows(modules[current]?.list ?? [], filter, sort));

  function groupActions(list) {
    const map = new Map();
    for (const a of list) {
      if (!map.has(a.set)) map.set(a.set, []);
      map.get(a.set).push(a);
    }
    return [...map.entries()];
  }

  function sortRows(list, f, s) {
    const q = f.trim().toLowerCase();
    const out = q ? list.filter((m) => m.id.includes(q) || (m.name ?? '').toLowerCase().includes(q) || m.state.includes(q)) : [...list];
    out.sort((a, b) => {
      const x = a[s.key], y = b[s.key];
      return (typeof x === 'number' ? x - y : String(x).localeCompare(String(y))) * s.dir;
    });
    return out;
  }

  async function load(select) {
    try {
      deck = await api.state();
      error = deck.ph ? '' : 'нет ph';
      const names = deck.servers.map((s) => s.name);
      if (select && names.includes(select)) current = select;
      else if (!names.includes(current)) current = names[0] ?? null;
      if (current) open(current);
    } catch (e) {
      error = String(e);
    }
  }

  function open(name) {
    current = name;
    const key = `ssh:${name}`;
    if (!tabs.some((t) => t.key === key)) {
      tabs.push({ key, server: name, kind: 'ssh', args: [name], title: 'ssh', closable: false });
    }
    if (!active[name]) active[name] = key;
    if (deck?.servers.find((s) => s.name === name)?.sets.includes('proto-host')) refresh(name);
  }

  function job(serverName, args, title, onDone) {
    const key = `job:${++jobSeq}`;
    tabs.push({ key, server: serverName, kind: 'ph', args, title, closable: true, onDone });
    active[serverName] = key;
  }

  function closeTab(t) {
    tabs = tabs.filter((x) => x.key !== t.key);
    if (active[t.server] === t.key) active[t.server] = `ssh:${t.server}`;
  }

  async function refresh(name = current) {
    if (!name) return;
    modules[name] = { ...(modules[name] ?? {}), loading: true };
    try {
      const st = await api.ph(name, ['status']);
      modules[name] = { list: st.modules ?? [], host: st, loading: false };
    } catch (e) {
      modules[name] = { list: [], error: String(e), loading: false };
    }
    try {
      sites[name] = await api.ph(name, ['site', 'list']);
    } catch {
      sites[name] = [];
    }
  }

  function send(cmd) {
    const key = `ssh:${current}`;
    active[current] = key;
    refs[key]?.send(cmd + '\r');
  }

  function press(a) {
    if (a.level === 'danger') confirm = { title: a.title, text: a.cmd, run: () => send(a.cmd) };
    else send(a.cmd);
  }

  async function moduleOp(id, op) {
    try {
      await api.ph(current, [op, id]);
    } catch (e) {
      error = String(e);
    }
    refresh();
  }

  async function siteRollback(id) {
    try {
      await api.ph(current, ['site', 'rollback', id]);
    } catch (e) {
      error = String(e);
    }
    refresh();
  }

  function runRecipe(r) {
    if (r.id === 'proto-host') {
      recipeForm = { recipe: r, domain: server.domain ?? '', port: '443' };
      return;
    }
    const name = current;
    job(name, ['server', 'setup', name, r.id], r.title, () => load(name));
  }

  function submitRecipe() {
    const { recipe, domain, port } = recipeForm;
    const name = current;
    job(name, ['server', 'setup', name, recipe.id, domain.trim(), '--port', port], recipe.title, () => load(name));
    recipeForm = null;
  }

  function submitAdd() {
    const { name, host, domain } = adding;
    const args = ['server', 'add', name.trim(), host.trim()];
    if (domain.trim()) args.push('--domain', domain.trim());
    adding = null;
    const key = `job:${++jobSeq}`;
    tabs.push({ key, server: '+', kind: 'ph', args, title: name.trim(), closable: true, onDone: () => load(name.trim()) });
    active['+'] = key;
    current = '+';
  }

  function setSort(key) {
    sort = sort.key === key ? { key, dir: -sort.dir } : { key, dir: 1 };
  }

  async function savePath() {
    try {
      deck = await api.setDeckPath(editingPath);
      editingPath = null;
      load();
    } catch (e) {
      error = String(e);
    }
  }

  onMount(() => {
    load();
    api.agentStatus().then((s) => (agent = s));
    const a = api.onAgentAsk((p) => asks.push(p));
    const b = api.onAgentAsked((p) => (asks = asks.filter((x) => x.id !== p.id)));
    return () => {
      a.then((f) => f());
      b.then((f) => f());
    };
  });

  const stateClass = (s) => ({ running: 'ok', starting: 'warn', restarting: 'warn', crashed: 'bad' })[s] ?? 'off';
  const stateName = (s) =>
    ({ running: 'работает', starting: 'запуск', restarting: 'перезапуск', crashed: 'упал', 'no-release': 'нет выпуска' })[s] ?? 'выкл';
</script>

<div class="app">
  <header>
    <nav>
      {#each deck?.servers ?? [] as s (s.name)}
        <button class="tab" class:on={current === s.name} onclick={() => open(s.name)}>{s.name}</button>
      {/each}
      {#if tabs.some((t) => t.server === '+')}
        <button class="tab" class:on={current === '+'} onclick={() => (current = '+')}>новый</button>
      {/if}
      <button class="tab add" onclick={() => (adding = { name: '', host: '', domain: '' })}>+</button>
    </nav>
    <div class="right">
      {#if agent}
        <span class="dot" class:ok={agent.ok} title={agent.ok ? agent.channel : agent.error}></span>
        <span class="muted">агенты</span>
      {/if}
    </div>
  </header>

  <main>
    <aside>
      {#if server}
        <section class="head">
          <div class="name">{server.name}</div>
          <div class="muted">{server.user}@{server.host}</div>
          {#if server.domain}<div class="muted">{server.domain}</div>{/if}
        </section>

        {#each groups as [set, list] (set)}
          <section>
            <h3>{set}</h3>
            <div class="buttons">
              {#each list as a (a.id)}
                <button class={a.level} onclick={() => press(a)}>{a.title}</button>
              {/each}
            </div>
          </section>
        {/each}

        {#if hasHost}
          <section>
            <h3>
              модули
              <button class="mini" onclick={() => refresh()} disabled={modules[current]?.loading}>↻</button>
            </h3>
            <input class="filter" placeholder="фильтр" bind:value={filter} />
            {#if modules[current]?.error}<div class="err">{modules[current].error}</div>{/if}
            <table>
              <thead>
                <tr>
                  <th onclick={() => setSort('id')}>id</th>
                  <th onclick={() => setSort('state')}>состояние</th>
                  <th onclick={() => setSort('memoryMb')}>МБ</th>
                  <th onclick={() => setSort('restarts')}>↺</th>
                  <th></th>
                </tr>
              </thead>
              <tbody>
                {#each rows as m (m.id)}
                  <tr>
                    <td title={m.name}>{m.id}</td>
                    <td><span class="pill {stateClass(m.state)}">{stateName(m.state)}</span></td>
                    <td>{m.memoryMb}</td>
                    <td>{m.restarts}</td>
                    <td class="ops">
                      <button class="mini" onclick={() => send(`ph logs ${m.id} 200`)}>лог</button>
                      <button class="mini" onclick={() => moduleOp(m.id, 'restart')} disabled={!m.enabled}>↻</button>
                      <button class="mini" onclick={() => moduleOp(m.id, m.enabled ? 'off' : 'on')}>{m.enabled ? 'выкл' : 'вкл'}</button>
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </section>

          {#if (sites[current] ?? []).length}
            <section>
              <h3>сайты</h3>
              {#each sites[current] as s (s.id)}
                <div class="site">
                  <span>{s.id}</span>
                  <span class="muted">релиз {s.release}</span>
                  <button class="mini" onclick={() => siteRollback(s.id)} disabled={s.releases.length < 2}>откат</button>
                </div>
              {/each}
            </section>
          {/if}
        {/if}

        <section>
          <h3>рецепты</h3>
          <div class="buttons">
            {#each deck.recipes as r (r.id)}
              <button class={r.level} onclick={() => runRecipe(r)}>{r.title}</button>
            {/each}
          </div>
        </section>
      {:else if !deck?.servers.length && deck}
        <section class="empty">
          <button class="primary" onclick={() => (adding = { name: '', host: '', domain: '' })}>Добавить сервер</button>
        </section>
      {/if}

      <footer>
        {#if error}<div class="err">{error}</div>{/if}
        {#if editingPath !== null}
          <input bind:value={editingPath} />
          <div class="row">
            <button onclick={savePath}>Сохранить</button>
            <button onclick={() => (editingPath = null)}>Отмена</button>
          </div>
        {:else if deck}
          <button class="link" onclick={() => (editingPath = deck.deckPath)}>{deck.deckPath}</button>
        {/if}
      </footer>
    </aside>

    <div class="console">
      {#if current}
        <div class="subtabs">
          {#each tabs.filter((t) => t.server === current) as t (t.key)}
            <span class="sub" class:on={active[current] === t.key}>
              <button class="link" onclick={() => (active[current] = t.key)}>
                {t.title}{#if t.exit !== undefined}&nbsp;{t.exit === 0 ? '✓' : '✗'}{/if}
              </button>
              {#if t.closable}<button class="x" onclick={() => closeTab(t)}>×</button>{/if}
            </span>
          {/each}
        </div>
      {/if}
      <div class="screen">
        {#each tabs as t (t.key)}
          <Terminal
            bind:this={refs[t.key]}
            kind={t.kind}
            args={t.args}
            visible={t.server === current && active[current] === t.key}
            onExit={(code) => {
              t.exit = code;
              if (code === 0) t.onDone?.();
            }}
          />
        {/each}
      </div>
    </div>
  </main>
</div>

{#if adding}
  <div class="modal">
    <form class="card" onsubmit={(e) => { e.preventDefault(); submitAdd(); }}>
      <h2>Новый сервер</h2>
      <input placeholder="имя" bind:value={adding.name} required pattern="[a-z0-9][a-z0-9-]{'{0,31}'}" />
      <input placeholder="IP" bind:value={adding.host} required />
      <input placeholder="домен" bind:value={adding.domain} />
      <div class="row">
        <button class="primary" type="submit">Добавить</button>
        <button type="button" onclick={() => (adding = null)}>Отмена</button>
      </div>
    </form>
  </div>
{/if}

{#if recipeForm}
  <div class="modal">
    <form class="card" onsubmit={(e) => { e.preventDefault(); submitRecipe(); }}>
      <h2>{recipeForm.recipe.title}</h2>
      <input placeholder="домен" bind:value={recipeForm.domain} required />
      <select bind:value={recipeForm.port}>
        <option value="443">443</option>
        <option value="8443">8443</option>
      </select>
      <div class="row">
        <button class="primary" type="submit">Запустить</button>
        <button type="button" onclick={() => (recipeForm = null)}>Отмена</button>
      </div>
    </form>
  </div>
{/if}

{#if confirm}
  <div class="modal">
    <div class="card">
      <h2>{confirm.title}</h2>
      <pre>{confirm.text}</pre>
      <div class="row">
        <button class="danger" onclick={() => { confirm.run(); confirm = null; }}>Выполнить</button>
        <button onclick={() => (confirm = null)}>Отмена</button>
      </div>
    </div>
  </div>
{/if}

{#if asks.length}
  <div class="modal">
    <div class="card">
      <h2>Агент</h2>
      <pre>{asks[0].text}</pre>
      <div class="row">
        <button class="danger" onclick={() => api.agentAnswer(asks[0].id, true)}>Разрешить</button>
        <button onclick={() => api.agentAnswer(asks[0].id, false)}>Отклонить</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .app { display: flex; flex-direction: column; height: 100%; }
  header { display: flex; align-items: center; justify-content: space-between; padding: 6px 10px; background: var(--panel); border-bottom: 1px solid var(--line); }
  nav { display: flex; gap: 4px; flex-wrap: wrap; }
  .tab { background: transparent; border-color: transparent; padding: 5px 12px; }
  .tab.on { background: var(--panel-2); border-color: var(--line); }
  .tab.add { color: var(--muted); }
  .right { display: flex; align-items: center; gap: 6px; }
  .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--danger); display: inline-block; }
  .dot.ok { background: var(--ok); }
  .muted { color: var(--muted); }
  main { flex: 1; display: grid; grid-template-columns: 360px 1fr; min-height: 0; }
  aside { display: flex; flex-direction: column; gap: 14px; padding: 12px; overflow-y: auto; background: var(--panel); border-right: 1px solid var(--line); }
  .head .name { font-size: 18px; font-weight: 600; }
  h3 { margin: 0 0 8px; font-size: 11px; letter-spacing: 0.06em; text-transform: uppercase; color: var(--muted); display: flex; align-items: center; gap: 6px; }
  .buttons { display: flex; flex-wrap: wrap; gap: 6px; }
  .mini { padding: 1px 7px; font-size: 12px; }
  .filter { width: 100%; margin-bottom: 6px; }
  table { width: 100%; border-collapse: collapse; }
  th { text-align: left; font-weight: 500; color: var(--muted); cursor: pointer; padding: 4px; border-bottom: 1px solid var(--line); user-select: none; }
  td { padding: 4px; border-bottom: 1px solid #1f2530; white-space: nowrap; }
  td.ops { display: flex; gap: 3px; justify-content: flex-end; }
  .pill { padding: 1px 7px; border-radius: 10px; font-size: 11px; background: #30363d; }
  .pill.ok { background: #1a3d24; color: #7ee787; }
  .pill.warn { background: #3d3214; color: #e3b341; }
  .pill.bad { background: #4a1e1e; color: #ffa198; }
  .site { display: flex; gap: 8px; align-items: center; padding: 3px 0; }
  .site span:first-child { flex: 1; }
  .err { color: var(--danger); white-space: pre-wrap; }
  footer { margin-top: auto; display: flex; flex-direction: column; gap: 6px; }
  footer input { width: 100%; }
  .link { background: none; border: none; padding: 0; color: var(--muted); text-align: left; word-break: break-all; }
  .link:hover { color: var(--text); }
  .row { display: flex; gap: 6px; }
  .empty { margin-top: 30%; text-align: center; }
  .console { display: flex; flex-direction: column; min-width: 0; }
  .subtabs { display: flex; gap: 2px; padding: 4px 8px 0; background: var(--bg); border-bottom: 1px solid var(--line); }
  .sub { display: flex; align-items: center; gap: 2px; padding: 4px 10px; border-radius: 6px 6px 0 0; }
  .sub.on { background: var(--panel-2); }
  .sub .link { color: var(--text); }
  .x { background: none; border: none; padding: 0 2px; color: var(--muted); }
  .screen { flex: 1; position: relative; min-height: 0; }
  .modal { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.55); display: grid; place-items: center; z-index: 10; }
  .card { background: var(--panel); border: 1px solid var(--line); border-radius: var(--radius); padding: 18px; width: 420px; display: flex; flex-direction: column; gap: 10px; }
  .card h2 { margin: 0 0 4px; font-size: 15px; }
  pre { margin: 0; padding: 10px; background: var(--bg); border-radius: 6px; white-space: pre-wrap; word-break: break-all; font-size: 12px; }
</style>
