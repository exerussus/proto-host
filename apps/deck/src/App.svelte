<script>
  import { onMount } from 'svelte';
  import Terminal from './lib/Terminal.svelte';
  import * as api from './lib/api.js';

  let deck = $state(null);
  let error = $state('');
  let current = $state(null);
  let tabs = $state([]); // { key, server, kind, args, title, closable, exit, agent }
  let active = $state({}); // сервер → ключ видимой вкладки
  let refs = {};
  let feeds = {}; // вывод агента, пришедший до появления терминала
  let modules = $state({});
  let sites = $state({});
  let filter = $state('');
  let sort = $state({ key: 'id', dir: 1 });
  let confirm = $state(null);
  let asks = $state([]);
  let adding = $state(null);
  let recipeForm = $state(null);
  let agent = $state(null);
  let autoLeft = $state(0);
  let agentPanel = $state(false);
  let autoConfirm = $state(false);
  let settingsOpen = $state(false);
  let settings = $state(api.loadSettings());
  let pathDraft = $state('');
  let toast = $state(null);
  let busy = $state({}); // сервер → идёт команда агента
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
    delete refs[t.key];
    delete feeds[t.key];
    if (active[t.server] === t.key) active[t.server] = `ssh:${t.server}`;
  }

  async function refresh(name = current) {
    if (!name || name === '+') return;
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

  // ---- агент ----

  async function pollAgent() {
    try {
      agent = await api.agentStatus();
      autoLeft = agent?.autoSeconds ?? 0;
    } catch {
      /* окно ещё поднимается */
    }
  }

  async function setAuto(minutes) {
    try {
      agent = await api.agentAuto(minutes);
      autoLeft = agent?.autoSeconds ?? 0;
    } catch (e) {
      error = String(e);
    }
    autoConfirm = false;
  }

  const clock = (s) => `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;

  function agentRun(p) {
    const key = `agent:${p.id}`;
    feeds[key] = '';
    tabs.push({ key, server: p.server, kind: 'feed', title: p.title, closable: true, agent: true });
    active[p.server] = key;
    busy[p.server] = (busy[p.server] ?? 0) + 1;
  }

  function agentOut(p) {
    const key = `agent:${p.id}`;
    if (refs[key]) refs[key].write(p.text);
    else feeds[key] = (feeds[key] ?? '') + p.text;
  }

  function agentEnd(p) {
    const key = `agent:${p.id}`;
    const t = tabs.find((x) => x.key === key);
    if (!t) return;
    t.exit = p.code;
    busy[t.server] = Math.max(0, (busy[t.server] ?? 1) - 1);
    const line = p.code === 0 ? '\x1b[32m— готово\x1b[0m' : `\x1b[31m— ошибка (${p.code})\x1b[0m`;
    refs[key]?.write(`\r\n${line}\r\n`);
    if (p.code === 0 && settings.agentTabSeconds > 0) {
      setTimeout(() => {
        const still = tabs.find((x) => x.key === key);
        if (still) closeTab(still);
      }, settings.agentTabSeconds * 1000);
    }
    if (t.server === current) refresh(t.server);
  }

  // раздел панели свёрнут: ключ — имя раздела, общий для всех серверов
  const folded = (key) => !!settings.folded?.[key];
  function fold(key) {
    updateSettings({ folded: { ...settings.folded, [key]: !folded(key) } });
  }

  // разделитель панели и терминала: ширина панели — в настройках
  function drag(e) {
    e.preventDefault();
    const start = e.clientX;
    const from = settings.asideWidth;
    const move = (ev) => {
      const w = Math.round(Math.min(Math.max(from + ev.clientX - start, 240), window.innerWidth - 320));
      settings = { ...settings, asideWidth: w };
    };
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      document.body.classList.remove('dragging');
      api.saveSettings(settings);
    };
    document.body.classList.add('dragging');
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  }

  function updateSettings(patch) {
    settings = { ...settings, ...patch };
    api.saveSettings(settings);
  }

  async function savePath() {
    try {
      deck = await api.setDeckPath(pathDraft);
      load();
    } catch (e) {
      error = String(e);
    }
  }

  onMount(() => {
    load();
    pollAgent();
    const poll = setInterval(pollAgent, 5000);
    const tick = setInterval(() => {
      if (autoLeft > 0) autoLeft -= 1;
    }, 1000);
    const offs = [
      api.on('agent-ask', (p) => asks.push(p)),
      api.on('agent-asked', (p) => (asks = asks.filter((x) => x.id !== p.id))),
      api.on('agent-run', agentRun),
      api.on('agent-out', agentOut),
      api.on('agent-end', agentEnd),
      api.on('agent-auto-pass', (p) => {
        toast = p.text;
        setTimeout(() => (toast = null), 4000);
      }),
    ];
    return () => {
      clearInterval(poll);
      clearInterval(tick);
      offs.forEach((o) => o.then((f) => f()));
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
        <button class="tab" class:on={current === s.name} onclick={() => open(s.name)}>
          {s.name}{#if busy[s.name]}<span class="pulse"></span>{/if}
        </button>
      {/each}
      {#if tabs.some((t) => t.server === '+')}
        <button class="tab" class:on={current === '+'} onclick={() => (current = '+')}>новый</button>
      {/if}
      <button class="tab add" onclick={() => (adding = { name: '', host: '', domain: '' })}>+</button>
    </nav>
    <div class="right">
      <button class="agent" class:auto={autoLeft > 0} onclick={() => (agentPanel = true)}>
        <span class="led" class:ok={agent?.ok} class:auto={autoLeft > 0}></span>
        {autoLeft > 0 ? `авто ${clock(autoLeft)}` : 'агенты'}
      </button>
      <button class="gear" onclick={() => { pathDraft = deck?.deckPath ?? ''; settingsOpen = true; }}>⚙</button>
    </div>
  </header>

  <main style:grid-template-columns="{settings.asideWidth}px 6px 1fr">
    <aside>
      {#if server}
        <section class="head">
          <div class="tag">сервер</div>
          <div class="name">{server.name}</div>
          <div class="muted">{server.user}@{server.host}</div>
          {#if server.domain}<div class="muted">{server.domain}</div>{/if}
        </section>

        {#each groups as [set, list] (set)}
          <section>
            <h3><button class="fold" onclick={() => fold(set)}><span class="caret" class:shut={folded(set)}>▾</span>{set}</button></h3>
            {#if !folded(set)}
              <div class="buttons">
                {#each list as a (a.id)}
                  <button class={a.level} onclick={() => press(a)}>{a.title}</button>
                {/each}
              </div>
            {/if}
          </section>
        {/each}

        {#if hasHost}
          <section>
            <h3>
              <button class="fold" onclick={() => fold('модули')}><span class="caret" class:shut={folded('модули')}>▾</span>модули</button>
              <button class="mini" onclick={() => refresh()} disabled={modules[current]?.loading}>↻</button>
            </h3>
            {#if !folded('модули')}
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
            {/if}
          </section>

          {#if (sites[current] ?? []).length}
            <section>
              <h3><button class="fold" onclick={() => fold('сайты')}><span class="caret" class:shut={folded('сайты')}>▾</span>сайты</button></h3>
              {#each folded('сайты') ? [] : sites[current] as s (s.id)}
                <div class="site">
                  <span>{s.id}{#if s.domains?.length}<span class="muted dom">{s.domains[0]}</span>{/if}</span>
                  <span class="muted">релиз {s.release}</span>
                  <button class="mini" onclick={() => siteRollback(s.id)} disabled={s.releases.length < 2}>откат</button>
                </div>
              {/each}
            </section>
          {/if}
        {/if}

        <section>
          <h3><button class="fold" onclick={() => fold('рецепты')}><span class="caret" class:shut={folded('рецепты')}>▾</span>рецепты</button></h3>
          {#if !folded('рецепты')}
            <div class="buttons">
              {#each deck.recipes as r (r.id)}
                <button class={r.level} onclick={() => runRecipe(r)}>{r.title}</button>
              {/each}
            </div>
          {/if}
        </section>
      {:else if !deck?.servers.length && deck}
        <section class="empty">
          <button class="primary" onclick={() => (adding = { name: '', host: '', domain: '' })}>Добавить сервер</button>
        </section>
      {/if}
      {#if error}<div class="err foot">{error}</div>{/if}
    </aside>
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="split" onpointerdown={drag} ondblclick={() => updateSettings({ asideWidth: api.defaults.asideWidth })}></div>

    <div class="console">
      {#if current}
        <div class="subtabs">
          {#each tabs.filter((t) => t.server === current) as t (t.key)}
            <span class="sub" class:on={active[current] === t.key} class:agent={t.agent}>
              <button class="link" onclick={() => (active[current] = t.key)}>
                {#if t.agent}<span class="mark">агент</span>{/if}{t.title}{#if t.exit !== undefined}&nbsp;{t.exit === 0 ? '✓' : '✗'}{/if}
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
            fontSize={settings.fontSize}
            visible={t.server === current && active[current] === t.key}
            takeFeed={() => {
              const early = feeds[t.key] ?? '';
              delete feeds[t.key];
              return early;
            }}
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

{#if toast}
  <div class="toast"><span class="mark">авто</span>{toast}</div>
{/if}

{#if agentPanel}
  <div class="modal">
    <div class="card">
      <div class="tag">агенты</div>
      <h2>Канал для агентов</h2>
      <div class="kv">
        <span>канал</span>
        <span class:okText={agent?.ok} class:badText={!agent?.ok}>{agent?.ok ? agent.channel : agent?.error ?? '—'}</span>
      </div>
      <div class="warnbox">
        В автоматическом режиме агент выполняет команды без вопросов: удаление модулей и сайтов, восстановление
        данных поверх текущих, перезагрузку сервера и любые команды от root на всех серверах из deck.json.
        Ошибка или неверно понятое указание агента применяется сразу и может уничтожить данные или остановить
        сервисы. Режим выключается сам через заданное время или кнопкой здесь; при закрытии Deck он сбрасывается.
      </div>
      <div class="kv">
        <span>автоматический режим</span>
        {#if autoLeft > 0}
          <span class="warnText">включён, осталось {clock(autoLeft)}</span>
        {:else}
          <span>выключен</span>
        {/if}
      </div>
      <div class="row">
        {#if autoLeft > 0}
          <button class="primary" onclick={() => setAuto(0)}>Выключить</button>
        {:else}
          <button class="warn" onclick={() => (autoConfirm = true)} disabled={!agent?.ok}>Включить на {settings.autoMinutes} мин</button>
        {/if}
        <button onclick={() => (agentPanel = false)}>Закрыть</button>
      </div>
    </div>
  </div>
{/if}

{#if autoConfirm}
  <div class="modal top">
    <div class="card danger-card">
      <div class="tag crit">подтверждение</div>
      <h2>Включить автоматический режим на {settings.autoMinutes} мин?</h2>
      <div class="row">
        <button class="danger" onclick={() => setAuto(settings.autoMinutes)}>Включить</button>
        <button onclick={() => (autoConfirm = false)}>Отмена</button>
      </div>
    </div>
  </div>
{/if}

{#if settingsOpen}
  <div class="modal">
    <div class="card wide">
      <div class="tag">настройки</div>
      <h2>Deck</h2>
      <label class="field">
        <span>автоматический режим, мин</span>
        <select value={settings.autoMinutes} onchange={(e) => updateSettings({ autoMinutes: Number(e.currentTarget.value) })}>
          {#each [15, 30, 60, 120, 240] as m (m)}<option value={m}>{m}</option>{/each}
        </select>
      </label>
      <label class="field">
        <span>вкладки агента закрываются через, с</span>
        <select value={settings.agentTabSeconds} onchange={(e) => updateSettings({ agentTabSeconds: Number(e.currentTarget.value) })}>
          {#each [[0, 'не закрывать'], [5, '5'], [15, '15'], [60, '60']] as [v, l] (v)}<option value={v}>{l}</option>{/each}
        </select>
      </label>
      <label class="field">
        <span>размер шрифта терминала</span>
        <select value={settings.fontSize} onchange={(e) => updateSettings({ fontSize: Number(e.currentTarget.value) })}>
          {#each [11, 12, 13, 14, 15, 16] as f (f)}<option value={f}>{f}</option>{/each}
        </select>
      </label>
      <label class="field">
        <span>deck.json</span>
        <input bind:value={pathDraft} />
      </label>
      <div class="row">
        <button onclick={savePath} disabled={!pathDraft || pathDraft === deck?.deckPath}>Сохранить путь</button>
        <button onclick={() => load(current)}>Перечитать серверы</button>
      </div>
      <div class="row end">
        <button class="primary" onclick={() => (settingsOpen = false)}>Готово</button>
      </div>
    </div>
  </div>
{/if}

{#if adding}
  <div class="modal">
    <form class="card" onsubmit={(e) => { e.preventDefault(); submitAdd(); }}>
      <div class="tag">сервер</div>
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
      <div class="tag">рецепт</div>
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
    <div class="card danger-card">
      <div class="tag crit">опасно</div>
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
  <div class="modal top">
    <div class="card danger-card">
      <div class="tag crit">агент</div>
      <h2>Разрешить?</h2>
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
  header {
    display: flex; align-items: center; justify-content: space-between; gap: 12px;
    padding: 8px 12px; background: rgba(5, 13, 21, 0.92); border-bottom: 1px solid var(--line);
  }
  nav { display: flex; gap: 4px; flex-wrap: wrap; }
  .tab { --tone-fill: transparent; --tone-line: transparent; padding: 6px 14px; letter-spacing: 2px; display: inline-flex; align-items: center; gap: 6px; }
  .tab.on { --tone-fill: var(--accent-fill); --tone-line: var(--accent-dim); color: var(--accent); }
  .tab.add { color: var(--text-low); }
  .pulse { width: 6px; height: 6px; background: var(--accent); border-radius: 50%; animation: pulse 1s ease-in-out infinite; }
  @keyframes pulse { 50% { opacity: 0.2; } }
  .right { display: flex; align-items: center; gap: 6px; }
  .agent { display: inline-flex; align-items: center; gap: 8px; --tone-fill: transparent; }
  .agent.auto { --tone: var(--warn); --tone-line: var(--warn-line); --tone-fill: var(--warn-fill); color: var(--warn); }
  .led { width: 7px; height: 7px; border-radius: 50%; background: var(--crit); }
  .led.ok { background: var(--ok); box-shadow: 0 0 8px var(--ok); }
  .led.auto { background: var(--warn); box-shadow: 0 0 8px var(--warn); animation: pulse 1.4s ease-in-out infinite; }
  .gear { font-size: 15px; padding: 3px 10px; letter-spacing: 0; --tone-fill: transparent; }
  .muted { color: var(--text-low); }
  main { flex: 1; display: grid; min-height: 0; }
  .split { cursor: col-resize; background: var(--ground); border-left: 1px solid var(--line); border-right: 1px solid var(--line); }
  .split:hover, :global(body.dragging) .split { background: var(--accent-dim); }
  :global(body.dragging) { cursor: col-resize; user-select: none; }
  :global(body.dragging) .screen { pointer-events: none; }
  .fold {
    background: none; border: none; clip-path: none; padding: 0; color: inherit; font-size: inherit;
    letter-spacing: inherit; display: inline-flex; align-items: center; gap: 6px;
  }
  .fold:hover:not(:disabled) { background: none; color: var(--text-hi); }
  .caret { display: inline-block; transition: transform 120ms linear; color: var(--accent-dim); }
  .caret.shut { transform: rotate(-90deg); }
  aside {
    display: flex; flex-direction: column; gap: 16px; padding: 14px;
    overflow-y: auto; background: rgba(7, 17, 26, 0.9);
  }
  .tag { font-size: 11px; letter-spacing: 3px; text-transform: uppercase; color: var(--accent); }
  .tag.crit { color: var(--crit); }
  .head .name { font-size: 22px; color: var(--text-hi); text-shadow: 0 0 14px var(--glow); margin: 2px 0; }
  h3 {
    margin: 0 0 8px; font-size: 11px; font-weight: 400; letter-spacing: 3px; text-transform: uppercase;
    color: var(--text-low); display: flex; align-items: center; gap: 8px;
  }
  h3::after { content: ''; flex: 1; height: 1px; background: var(--line); }
  .buttons { display: flex; flex-wrap: wrap; gap: 6px; }
  .mini { padding: 2px 8px; font-size: 11px; letter-spacing: 0.5px; --cut: 5px; }
  .filter { width: 100%; margin-bottom: 6px; }
  table { width: 100%; border-collapse: collapse; }
  th {
    text-align: left; font-weight: 400; font-size: 11px; letter-spacing: 1.5px; text-transform: uppercase;
    color: var(--text-low); cursor: pointer; padding: 4px; border-bottom: 1px solid var(--line); user-select: none;
  }
  td { padding: 5px 4px; border-bottom: 1px solid rgba(29, 52, 70, 0.5); white-space: nowrap; color: var(--text-hi); }
  td.ops { display: flex; gap: 3px; justify-content: flex-end; }
  .pill { padding: 1px 8px; font-size: 10px; letter-spacing: 1px; text-transform: uppercase; border: 1px solid var(--line-strong); color: var(--text-low); }
  .pill.ok { border-color: rgba(87, 212, 154, 0.4); background: var(--ok-fill); color: var(--ok); }
  .pill.warn { border-color: var(--warn-line); background: var(--warn-fill); color: var(--warn); }
  .pill.bad { border-color: var(--crit-line); background: var(--crit-fill); color: var(--crit); }
  .site { display: flex; gap: 8px; align-items: center; padding: 3px 0; color: var(--text-hi); }
  .site > span:first-child { flex: 1; display: flex; flex-direction: column; }
  .dom { font-size: 11px; }
  .err { color: var(--crit); white-space: pre-wrap; }
  .foot { margin-top: auto; }
  .link { background: none; border: none; padding: 0; clip-path: none; color: var(--text-low); text-align: left; text-transform: none; letter-spacing: 0.3px; font-size: 12px; }
  .link:hover:not(:disabled) { color: var(--text-hi); background: none; }
  .row { display: flex; gap: 8px; }
  .row.end { justify-content: flex-end; }
  .empty { margin-top: 30%; text-align: center; }
  .console { display: flex; flex-direction: column; min-width: 0; }
  .subtabs { display: flex; gap: 2px; padding: 6px 10px 0; background: var(--ground); border-bottom: 1px solid var(--line); overflow-x: auto; }
  .sub { display: flex; align-items: center; gap: 4px; padding: 5px 12px; border: 1px solid transparent; border-bottom: none; }
  .sub.on { background: var(--surface-1); border-color: var(--line); }
  .sub.on .link { color: var(--text-hi); }
  .sub.agent.on { border-color: var(--accent-dim); }
  .mark { font-size: 10px; letter-spacing: 2px; text-transform: uppercase; color: var(--accent); margin-right: 6px; }
  .x { background: none; border: none; padding: 0 2px; clip-path: none; color: var(--text-low); letter-spacing: 0; }
  .x:hover:not(:disabled) { color: var(--crit); background: none; }
  .screen { flex: 1; position: relative; min-height: 0; }
  .toast {
    position: fixed; right: 16px; bottom: 16px; max-width: 460px; z-index: 30; padding: 10px 14px;
    background: var(--surface-1); border: 1px solid var(--warn-line); color: var(--text-hi); font-family: var(--mono); font-size: 12px;
  }
  .modal { position: fixed; inset: 0; background: rgba(1, 4, 7, 0.72); display: grid; place-items: center; z-index: 10; }
  .modal.top { z-index: 20; }
  .card {
    --cut: 16px;
    position: relative; width: 440px; display: flex; flex-direction: column; gap: 12px; padding: 20px;
    background: var(--surface-1); border: 1px solid var(--line-strong);
    clip-path: polygon(var(--cut) 0, 100% 0, 100% calc(100% - var(--cut)), calc(100% - var(--cut)) 100%, 0 100%, 0 var(--cut));
  }
  .card::after {
    content: ''; position: absolute; inset: 5px; pointer-events: none;
    --b: 14px; --c: var(--accent);
    background:
      linear-gradient(var(--c), var(--c)) top right / var(--b) 1px no-repeat,
      linear-gradient(var(--c), var(--c)) top right / 1px var(--b) no-repeat,
      linear-gradient(var(--c), var(--c)) bottom left / var(--b) 1px no-repeat,
      linear-gradient(var(--c), var(--c)) bottom left / 1px var(--b) no-repeat;
    opacity: 0.8;
  }
  .card.wide { width: 520px; }
  .danger-card { border-color: var(--crit-line); }
  .danger-card::after { --c: var(--crit); }
  .card h2 { margin: 0; font-size: 18px; font-weight: 400; color: var(--text-hi); }
  .kv { display: flex; justify-content: space-between; gap: 12px; font-size: 12px; }
  .kv span:first-child { color: var(--text-low); letter-spacing: 1px; text-transform: uppercase; font-size: 11px; }
  .kv span:last-child { text-align: right; word-break: break-all; }
  .okText { color: var(--ok); }
  .badText { color: var(--crit); }
  .warnText { color: var(--warn); }
  .warnbox { padding: 10px 12px; border: 1px solid var(--warn-line); background: var(--warn-fill); color: #f3dcae; line-height: 1.45; }
  .field { display: flex; flex-direction: column; gap: 4px; }
  .field span { font-size: 11px; letter-spacing: 1.5px; text-transform: uppercase; color: var(--text-low); }
  pre { margin: 0; padding: 10px; background: var(--ground); border: 1px solid var(--line); white-space: pre-wrap; word-break: break-all; font-size: 12px; font-family: var(--mono); color: var(--text-hi); }
</style>
