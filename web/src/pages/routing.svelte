<script lang="ts">
  import GripVertical from "lucide-svelte/icons/grip-vertical";
  import Pencil from "lucide-svelte/icons/pencil";
  import ScanSearch from "lucide-svelte/icons/scan-search";
  import { onDestroy, onMount } from "svelte";
  import Plus from "lucide-svelte/icons/plus";
  import Search from "lucide-svelte/icons/search";
  import Dialog from "../components/dialog.svelte";
  import RouteTest from "../components/route-test.svelte";
  import { p, route } from "../router";
  import { routingNameInputSchema } from "../api/schemas";
  import type { RouteTarget, RoutingConfig } from "../domain/models";
  import { getAppContext } from "../app-context";
  import { cloneRules, packRules, reorderRules, routeHost, targets, type DraftRule } from "./routing-rules";

  type Editor = { rule: DraftRule; index: number } | null;

  const app = getAppContext();
  const status = $derived(app.status);
  const routing = $derived(status.routing.config);
  const matcherOptions = {
    domain: [
      { value: "suffix", label: "Сайт целиком", field: "Адрес сайта", example: "example.com", help: "Введите домен или вставьте ссылку. Правило для example.com охватит и mail.example.com." },
      { value: "exact", label: "Только этот адрес", field: "Адрес сайта", example: "mail.example.com", help: "Правило действует только для указанного домена. Путь из ссылки не учитывается." },
      { value: "geo_site", label: "Список сайтов", field: "Название списка", example: "category-ru", help: "Например, category-ru для российских сайтов." },
    ],
    ip: [
      { value: "cidr", label: "IP-адрес или сеть", field: "IP-адрес или сеть", example: "192.0.2.1", help: "Один адрес: 192.0.2.1. Диапазон адресов: 192.0.2.0/24." },
      { value: "geo_ip", label: "Страна или список адресов", field: "Код страны или название списка", example: "ru", help: "Например, ru для России, de для Германии." },
    ],
  };

  // Keep an editing draft independent from polling updates.
  let draft = $state<DraftRule[]>([]);
  let mode = $state<RoutingConfig["mode"]>("rules");
  let defaultTarget = $state<RouteTarget>("vpn");
  let baseline = $state("");
  let query = $state("");
  let filter = $state<RouteTarget | "all">("all");
  let editor = $state<Editor>(null);
  let nameError = $state("");
  let deleting = $state<DraftRule | null>(null);
  let saving = $state(false);
  let saved = $state("");
  let announcement = $state("");
  let testing = $state(false);
  let timer: number | undefined;
  onDestroy(() => window.clearTimeout(timer));
  onMount(() => {
    if (route.search.section === "rules") {
      const frame = requestAnimationFrame(() => {
        const title = document.getElementById("routing-rules-title");
        title?.focus({ preventScroll: true });
        title?.scrollIntoView({ block: "start" });
      });
      return () => cancelAnimationFrame(frame);
    }
  });
  let dragging = $state<{ key: string; target: number | null; after: boolean } | null>(null);
  const revision = $derived(JSON.stringify(routing));
  const changed = $derived(Boolean(baseline) && baseline !== revision);
  const disabled = $derived(saving || app.busy || app.statusUncertain || Boolean(app.pollError));
  const usesWarp = $derived(defaultTarget === "warp" || draft.some(rule => rule.enabled && rule.target === "warp"));

  $effect(() => {
    if (baseline === revision || saving || editor || dragging) return;
    draft = cloneRules(routing, key);
    mode = routing.mode;
    defaultTarget = routing.default_target;
    baseline = revision;
  });

  const filtered = $derived(draft.filter((rule) => (filter === "all" || rule.target === filter) && `${rule.name} ${rule.value}`.toLowerCase().includes(query.trim().toLowerCase())));
  const reorderDisabled = $derived(Boolean(query.trim() || filter !== "all"));

  let sequence = 0;
  function key() { return `rule-${++sequence}`; }
  function config(): RoutingConfig {
    return packRules(mode, defaultTarget, draft);
  }
  async function persist(previous: DraftRule[] = draft) {
    if (disabled || changed) { draft = previous; return false; }
    saving = true; saved = "";
    const ok = await app.saveRouting($state.snapshot(config()));
    saving = false;
    if (ok) {
      if (!app.statusUncertain) baseline = revision;
      saved = app.actionWarning ? "" : "Сохранено";
      window.clearTimeout(timer);
      timer = window.setTimeout(() => saved = "", 2400);
      return true;
    }
    draft = previous;
    return false;
  }
  async function setMode(next: RoutingConfig["mode"]) {
    if (next === mode || saving || app.busy) return;
    const previous = mode; mode = next;
    if (!(await persist())) mode = previous;
  }
  async function setDefaultTarget(next: string) {
    if (next !== "vpn" && next !== "warp" && next !== "direct" && next !== "block") return;
    if (next === defaultTarget || saving || app.busy) return;
    const previous = defaultTarget; defaultTarget = next;
    if (!(await persist())) defaultTarget = previous;
  }
  function openNew() {
    app.clearActionError();
    nameError = "";
    editor = { index: draft.length, rule: { key: key(), kind: "domain", name: "", value: "", matcher: "suffix", target: filter === "all" ? "vpn" : filter, enabled: true } };
  }
  function resetFilter() { query = ""; filter = "all"; }
  function setMatcher(value: string) {
    if (!editor) return;
    if (value === "cidr" || value === "geo_ip") editor.rule = { ...editor.rule, kind: "ip", matcher: value, value: "" };
    else if (value === "exact" || value === "suffix" || value === "geo_site") {
      const keepHost = value !== "geo_site" && (editor.rule.matcher === "suffix" || editor.rule.matcher === "exact");
      editor.rule = { ...editor.rule, kind: "domain", matcher: value, value: keepHost ? editor.rule.value : "" };
    }
  }
  async function saveEditor(event: SubmitEvent) {
    event.preventDefault();
    if (!editor || disabled || changed) return;
    const parsedName = routingNameInputSchema.safeParse(editor.rule.name);
    if (!parsedName.success) { nameError = parsedName.error.issues[0].message; return; }
    nameError = "";
    const previous = $state.snapshot(draft);
    const rule = $state.snapshot(editor.rule);
    rule.value = rule.matcher === "exact" || rule.matcher === "suffix" ? routeHost(rule.value) : rule.value.trim();
    rule.name = parsedName.data;
    const next = [...draft];
    const oldIndex = next.findIndex((item) => item.key === rule.key);
    if (oldIndex >= 0) next.splice(oldIndex, 1);
    next.splice(Math.max(0, Math.min(editor.index, next.length)), 0, rule);
    draft = next;
    if (await persist(previous)) {
      if (!filtered.some(item => item.key === rule.key)) resetFilter();
      closeEditor();
    }
  }
  async function toggle(rule: DraftRule) {
    const previous = $state.snapshot(draft); rule.enabled = !rule.enabled; draft = [...draft]; await persist(previous);
  }
  async function remove() {
    if (!deleting || disabled || changed) return;
    const previous = $state.snapshot(draft); draft = draft.filter((rule) => rule.key !== deleting?.key);
    if (await persist(previous)) { deleting = null; closeEditor(); }
  }
  async function move(from: number, to: number, focusKey = draft[from]?.key) {
    if (disabled || changed || reorderDisabled || from === to || to < 0 || to >= draft.length) return;
    const previous = $state.snapshot(draft); const rule = draft[from]; draft = reorderRules(draft, from, to);
    if (await persist(previous)) { announcement = `«${rule.name || "Правило"}» перемещено на позицию ${to + 1}.`; requestAnimationFrame(() => document.querySelector<HTMLButtonElement>(`[data-rule-key="${focusKey}"]`)?.focus()); }
  }
  function pointerDown(event: PointerEvent & { currentTarget: HTMLButtonElement }, rule: DraftRule) {
    if (reorderDisabled || saving || event.button !== 0) return;
    dragging = { key: rule.key, target: null, after: false }; event.currentTarget.setPointerCapture(event.pointerId);
  }
  function pointerMove(event: PointerEvent) {
    if (!dragging) return;
    const row = document.elementFromPoint(event.clientX, event.clientY)?.closest<HTMLElement>("[data-rule-row]");
    if (!row || row.dataset.ruleRow === dragging.key) { dragging.target = null; return; }
    dragging.target = draft.findIndex((rule) => rule.key === row.dataset.ruleRow);
    dragging.after = event.clientY > row.getBoundingClientRect().top + row.getBoundingClientRect().height / 2;
  }
  function pointerUp() {
    if (!dragging) return;
    const { key, target, after } = dragging; dragging = null;
    const from = draft.findIndex((rule) => rule.key === key); if (target !== null) move(from, target + (after ? 1 : 0) - (from < target ? 1 : 0), key);
  }
  function cancelDrag() {
    if (!dragging) return;
    dragging = null; announcement = "Перемещение отменено.";
  }
  function handleReorderKey(event: KeyboardEvent, rule: DraftRule) {
    if (event.key === "Escape") { dragging = null; announcement = "Перемещение отменено."; return; }
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    event.preventDefault(); move(draft.indexOf(rule), draft.indexOf(rule) + (event.key === "ArrowUp" ? -1 : 1), rule.key);
  }
  function closeEditor() { if (!saving) { editor = null; nameError = ""; } }
</script>

<svelte:head><title>Правила · Gofro VPN</title></svelte:head>

<div class="page-heading">
  <h1>Правила</h1>
  <button class="btn" type="button" disabled={saving} onclick={() => testing = true}><ScanSearch class="icon" />Проверить маршрут</button>
</div>
<section class="panel mode-panel" aria-label="Настройка маршрутизации">
  <div class="mode-grid">
    <div>
      <h2>Режим VPN</h2>
      <div class="segmented" role="group" aria-label="Режим VPN">
        <button type="button" aria-pressed={mode === "rules"} {disabled} onclick={() => setMode("rules")}>По правилам</button>
        <button type="button" aria-pressed={mode === "all"} {disabled} onclick={() => setMode("all")}>Весь интернет</button>
      </div>
    </div>
    {#if mode === "rules"}
      <label class="field">Маршрут по умолчанию
        <select value={defaultTarget} {disabled} onchange={(event) => setDefaultTarget(event.currentTarget.value)}>
          {#each targets as target (target.value)}<option value={target.value}>{target.label}</option>{/each}
        </select>
      </label>
    {:else}
      <p class="small muted">Весь трафик идёт через VPN, кроме устройств с прямым доступом. Правила сохранены и временно не применяются.</p>
    {/if}
  </div>
  {#if !status.vpn_enabled}<p class="hint">VPN отключён. Правила блокировки могут оставаться активными.</p>{/if}
  {#if usesWarp && mode === "rules"}
    <p class="hint">Если WARP недоступен, трафик по правилам «VPN → WARP» идёт напрямую через провайдера.</p>
  {/if}
</section>

<section class="panel rule-list" aria-labelledby="routing-rules-title">
  <div class="panel-head">
    <h2 id="routing-rules-title" tabindex="-1">Порядок правил <span class="count">{draft.length}</span></h2>
    <p class="muted small">Сработает первое совпадение. Порядок можно менять перетаскиванием.</p>
    <button class="btn primary" type="button" aria-label="Добавить правило" {disabled} onclick={openNew}>
      <Plus class="icon" /><span>Добавить<span class="suffix">{" правило"}</span></span>
    </button>
  </div>
  {#if draft.length}
    <div class="form-line filter-bar">
      <label class="search-input"><Search class="icon" /><input type="search" bind:value={query} placeholder="Имя, сайт или IP" aria-label="Поиск правил" /></label>
      <select bind:value={filter} aria-label="Фильтр правил"><option value="all">Все маршруты</option>{#each targets as target (target.value)}<option value={target.value}>{target.label}</option>{/each}</select>
    </div>
  {/if}
  {#if reorderDisabled}<p class="filter-hint small muted">Для перемещения нужен весь список. <button class="text-link" onclick={resetFilter}>Сбросить фильтры</button></p>{/if}
  <div class:paused={mode === "all"}>
    {#if filtered.length}
      <div class="rule-header" aria-hidden="true">
        <span>№</span><span></span><span>Название</span><span>Условие</span><span>Маршрут</span><span>Вкл.</span>
      </div>
    {/if}
    {#each filtered as rule (rule.key)}
      {@const ruleIndex = draft.indexOf(rule)}
      {@const matcher = matcherOptions[rule.kind].find(option => option.value === rule.matcher)}
      <article class="rule-row" class:disabled={!rule.enabled} class:dragging={dragging?.key === rule.key} class:drop-before={dragging?.target === ruleIndex && !dragging.after} class:drop-after={dragging?.target === ruleIndex && dragging.after} data-rule-row={rule.key}>
        <span class="rule-index">{ruleIndex + 1}</span>
        <button class="drag-handle" data-rule-key={rule.key} type="button" aria-keyshortcuts="ArrowUp ArrowDown" aria-label={`Изменить порядок: ${rule.name}. Стрелки вверх и вниз перемещают правило.`} aria-pressed={dragging?.key === rule.key} disabled={reorderDisabled || disabled} onpointerdown={(event) => pointerDown(event, rule)} onpointermove={pointerMove} onpointerup={pointerUp} onpointercancel={cancelDrag} onkeydown={(event) => handleReorderKey(event, rule)}><GripVertical class="icon" /></button>
        <div class="row-main"><h3>{rule.name || "Без названия"}</h3></div>
        <div class="match"><span class="mono">{rule.value || "Значение не указано"}</span><small>{matcher?.label}</small></div>
        <span class="target" class:blocked={rule.target === "block"}>{targets.find((target) => target.value === rule.target)?.label}</span>
        <button class="switch" type="button" role="switch" aria-checked={rule.enabled} aria-label={`Включить правило ${rule.name}`} {disabled} onclick={() => toggle(rule)}><span class="switch-track"></span></button>
        <button class="icon-btn" type="button" aria-label={`Изменить ${rule.name}`} {disabled} onclick={() => { app.clearActionError(); nameError = ""; editor = { rule: $state.snapshot(rule), index: ruleIndex }; }}><Pencil size={17} /></button>
      </article>
    {:else}<div class="empty"><h3>{draft.length ? "Правила не найдены" : "Правил пока нет"}</h3><p>{draft.length ? "Измените запрос или фильтр." : "Добавьте первое правило."}</p></div>{/each}
  </div>
  {#if saved}<p class="saved tag connected" role="status">{saved}</p>{/if}
  <p class="sr-only" aria-live="polite">{announcement}</p>
</section>
<a class="text-link mt-4" href={p("/devices")}>Прямой доступ для устройств →</a>

{#if testing}
  <Dialog title="Проверить маршрут" onclose={() => testing = false}><RouteTest /></Dialog>
{/if}

{#if editor}
  {@const activeEditor = editor}
  {@const existing = draft.some(rule => rule.key === activeEditor.rule.key)}
  {@const match = matcherOptions[activeEditor.rule.kind].find(option => option.value === activeEditor.rule.matcher)}
  <Dialog title={existing ? "Изменить правило" : "Новое правило"} onclose={closeEditor} busy={saving}>
    <form onsubmit={saveEditor}>
      <label class="field">Название<input bind:value={activeEditor.rule.name} required aria-invalid={Boolean(nameError)} aria-describedby={nameError ? "routing-name-help routing-name-error" : "routing-name-help"} placeholder="Например, рабочий сайт" /></label>
      <span class="field-help" id="routing-name-help">До 64 символов.</span>
      {#if nameError}<p class="error" id="routing-name-error" role="alert">{nameError}</p>{/if}
      <label class="field">Тип правила
        <select value={activeEditor.rule.matcher} onchange={event => setMatcher(event.currentTarget.value)}>
          {#each [...matcherOptions.domain, ...matcherOptions.ip] as option (option.value)}
            <option value={option.value}>{option.label}</option>
          {/each}
        </select>
      </label>
      <label class="field">{match?.field}
        <input bind:value={activeEditor.rule.value} required autocapitalize="off" spellcheck="false" placeholder={match?.example} />
        <span class="field-help">{match?.help}</span>
      </label>
      <div class="form-line">
        <label class="field">Как открывать
          <select bind:value={activeEditor.rule.target}>
            {#each targets as target (target.value)}<option value={target.value}>{target.label}</option>{/each}
          </select>
        </label>
        <label class="field">Позиция в списке
          <input type="number" min="1" required max={draft.length + (existing ? 0 : 1)} value={activeEditor.index + 1} onchange={event => activeEditor.index = Number(event.currentTarget.value) - 1} />
        </label>
      </div>
      {#if activeEditor.rule.target === "warp"}<p class="notice warning">Если VPN или WARP недоступен, трафик по этому правилу идёт напрямую через провайдера.</p>{/if}
      {#if changed}<p class="error" role="alert">Список правил изменился. Закройте окно и откройте правило заново.</p>
      {:else if app.actionError || app.pollError}<p class="error" role="alert">{app.actionError || app.pollError}</p>{/if}
      <div class="form-actions">
        {#if existing}<button class="btn ghost danger" type="button" disabled={disabled || changed} onclick={() => deleting = activeEditor.rule}>Удалить</button>{/if}
        <button class="btn primary" type="submit" disabled={disabled || changed}>{saving ? "Сохраняем…" : "Сохранить"}</button>
      </div>
    </form>
  </Dialog>
{/if}

{#if deleting}
  <Dialog title="Удалить правило?" onclose={() => deleting = null} busy={saving}>
    <p class="dialog-intro">«{deleting.name || "Без названия"}» будет удалено.</p>
    {#if changed}<p class="error" role="alert">Список правил изменился. Откройте правило заново.</p>
    {:else if app.actionError || app.pollError}<p class="error" role="alert">{app.actionError || app.pollError}</p>{/if}
    <div class="form-actions">
      <button class="btn ghost" type="button" disabled={saving} onclick={() => deleting = null}>Отмена</button>
      <button class="btn primary danger" type="button" disabled={disabled || changed} onclick={remove}>Удалить</button>
    </div>
  </Dialog>
{/if}

<style>
  .mode-panel { padding-bottom: var(--gap); margin-bottom: var(--gap); border-bottom: 1px solid var(--border); }
  .mode-grid { display: flex; align-items: end; gap: 28px; }
  .mode-grid h2 { margin-bottom: 7px; font-size: 13px; font-weight: 600; line-height: 1.5; letter-spacing: 0; }
  .segmented { white-space: nowrap; }
  .mode-grid .field { margin: 0; }
  .mode-grid .field select { min-width: 180px; }
  .mode-grid p { max-width: 58ch; }
  .hint { margin-top: 14px; font-size: 13px; color: var(--muted); }
  .rule-list .panel-head { display: grid; grid-template-columns: 1fr auto; gap: 5px 16px; }
  .rule-list .panel-head .btn { grid-column: 2; grid-row: 1 / 3; }
  #routing-rules-title { scroll-margin-block: 20px; }
  .filter-bar { padding-block: 4px 12px; }
  .filter-bar .search-input { max-width: 360px; }
  .filter-bar select { width: 160px; }
  .filter-hint { padding-bottom: 10px; }
  .rule-header, .rule-row {
    display: grid; grid-template-columns: 20px 34px minmax(0, 1fr) minmax(0, 1.2fr) minmax(110px, .7fr) 40px 36px;
    align-items: center; gap: 10px;
  }
  .rule-header { min-height: 40px; font-size: 12px; color: var(--muted); }
  .rule-header span:last-child { text-align: center; }
  .rule-row { border-top: 1px solid var(--line); padding-block: 11px; }
  .match { min-width: 0; font-size: 13px; }
  .match small { display: block; font-size: 12px; color: var(--muted); }
  .target { font-size: 13px; }
  .blocked { color: var(--danger); }
  .rule-index { color: var(--muted); font-size: 12px; font-variant-numeric: tabular-nums; }
  .drag-handle { width: 34px; cursor: grab; touch-action: none; color: var(--muted); }
  .drag-handle:disabled { cursor: not-allowed; }
  .rule-row.dragging { opacity: .5; }
  .drop-before { box-shadow: inset 0 2px var(--accent); }
  .drop-after { box-shadow: inset 0 -2px var(--accent); }
  .disabled, .paused, .disabled .blocked, .paused .blocked { color: var(--muted); }
  .saved { position: fixed; bottom: calc(20px + var(--bottom-nav, 0px)); left: 50%; transform: translateX(-50%); z-index: 3; background: var(--primary); color: var(--primary-fg); border-radius: var(--control-radius); padding: 10px 18px; pointer-events: none; }
  @media (max-width: 720px) {
    .mode-grid { display: grid; grid-template-columns: minmax(0, 1fr); gap: 14px; }
    .segmented { display: flex; }
    .segmented button { flex: 1; }
    .mode-grid .field { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
    .mode-grid .field select { width: 44%; min-width: 0; flex-shrink: 0; margin-top: 0; padding-inline: 8px; font-size: 13px; }
    .hint { margin-top: 12px; font-size: 12px; }
    .rule-list .panel-head { gap: 9px; }
    .rule-list .panel-head p { grid-column: 1 / -1; font-size: 12px; }
    .rule-list .panel-head .btn { grid-row: 1; padding-inline: 10px; }
    .rule-list .panel-head .btn .suffix { display: none; }
    .filter-bar { gap: 8px; padding-bottom: 16px; }
    .filter-bar .search-input { max-width: none; }
    .filter-bar select { width: min(42%, 170px); font-size: 13px; padding-inline: 8px; }
    .rule-row { padding-block: 13px; grid-template-columns: 34px minmax(0, 1fr) auto auto; gap: 2px 6px; }
    .rule-index, .rule-header { display: none; }
    .rule-row .row-main { grid-area: 1 / 2; }
    .rule-row .match { grid-area: 2 / 2; }
    .rule-row .target { grid-area: 3 / 2; }
    .match, .target, .match .mono { font-size: 12px; }
    .match { color: var(--muted); }
    .match small { display: inline; }
    .match small::before { content: "·"; margin-inline: 4px; }
    .drag-handle, .rule-row .switch, .rule-row .icon-btn { grid-row: 1 / 4; }
    .drag-handle { grid-column: 1; justify-content: flex-start; }
    .rule-row .switch { grid-column: 3; }
    .rule-row .icon-btn { grid-column: 4; }
  }
  @media (max-width: 365px) {
    .page-heading :global(.icon), .rule-list .panel-head .btn :global(.icon) { display: none; }
    .mode-grid .field, .form-line:not(.filter-bar) { display: block; }
    .mode-grid .field select { margin-top: 6px; width: 100%; }
    .filter-bar { display: grid; grid-template-columns: minmax(0, 1fr); }
    .filter-bar select { width: 100%; font-size: 15px; }
  }
</style>
