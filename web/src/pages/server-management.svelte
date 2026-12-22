<script lang="ts">
  import { onDestroy, tick } from "svelte";
  import ChevronRight from "lucide-svelte/icons/chevron-right";
  import ArrowLeft from "lucide-svelte/icons/arrow-left";
  import Pencil from "lucide-svelte/icons/pencil";
  import Share from "lucide-svelte/icons/share-2";
  import Plus from "lucide-svelte/icons/plus";

  import { getAppContext } from "../app-context";
  import Dialog from "../components/dialog.svelte";
  import OperationWarning from "../components/operation-warning.svelte";
  import ServerDialogs, { type ServerDialogFlow } from "../components/server-dialogs.svelte";
  import ServerMarker from "../components/server-marker.svelte";
  import { p, route, serverManagementPath } from "../router";
  import { formatAgo } from "../format";
  import { protocol, serverState, supported } from "../domain/servers";
  import { friendNameSchema } from "../api/schemas";
  import type { FriendPeer, ManagedServerStatus, Profile } from "../domain/models";

  type PeerFlow = { kind: "create" } | { kind: "edit"; peer: FriendPeer } | { kind: "revoke"; peer: FriendPeer } | { kind: "share"; peer: FriendPeer } | null;
  type Maintenance = "update" | "restart" | null;

  const app = getAppContext();
  const status = $derived(app.status);
  const busy = $derived(app.busy);
  const serverKey = $derived(typeof route.search.server === "string" ? route.search.server : "");
  const server = $derived(status.servers.find((item) => item.public_key === serverKey));
  const selected = $derived(serverKey === status.active_server_key);
  const stale = $derived(Boolean(app.pollError || app.statusUncertain));
  const core = $derived(!stale && server?.core && selected ? status.core : undefined);
  const cannotChange = $derived(busy || stale);
  let details = $state<ManagedServerStatus | null>(null);
  let inspection = $state("");
  let updateResult = $state("");
  let checkedAt = $state<Date | null>(null);
  let inspectedAt = $state<Date | null>(null);
  let loadingDetails = $state(false);
  let peerFlow = $state<PeerFlow>(null);
  let peerName = $state("");
  let profile = $state<Profile | null>(null);
  let shareMessage = $state("");
  let showProfile = $state(false);
  let dialogError = $state("");
  let maintenance = $state<Maintenance>(null);
  let editFlow = $state<ServerDialogFlow>(null);
  let loadedKey = $state("");
  let selectionRevision = 0;
  let warpDialog = $state(false);
  let warpEnable = $state(true);
  let warpTerms = $state(false);

  const peers = $derived(details?.peers.filter(peer => !peer.revoked) ?? []);
  const activePeers = $derived(details ? peers.length : null);

  function characterCount(value: string): number { return Array.from(value.trim()).length; }
  function request(key: string): { key: string; revision: number } { return { key, revision: selectionRevision }; }
  function current(value: { key: string; revision: number }): boolean { return value.revision === selectionRevision && value.key === serverKey; }
  function error(): void { dialogError = app.actionError || "Операция не выполнена."; }
  function committed(): boolean {
    if (!app.actionWarning || app.actionError) return false;
    details = null;
    peerFlow = null;
    maintenance = null;
    warpDialog = false;
    return true;
  }
  function openPeer(flow: PeerFlow): void { app.clearActionError(); dialogError = ""; profile = null; shareMessage = ""; showProfile = false; peerFlow = flow; }
  function closePeer(): void { if (!busy) { peerFlow = null; profile = null; shareMessage = ""; } }

  async function inspect(key: string, label = "Проверка"): Promise<void> {
    const pending = request(key);
    loadingDetails = true;
    const result = await app.inspectServer(key);
    if (!current(pending)) return;
    loadingDetails = false;
    inspectedAt = new Date();
    details = result;
    inspection = result ? `${label}: сервер ответил, версия ${result.version}.` : `Нет ответа от сервера${app.actionError ? `: ${app.actionError}` : "."}`;
  }

  async function checkUpdates(key: string): Promise<void> {
    app.clearActionError();
    updateResult = "";
    const pending = request(key);
    const result = await app.checkServer(key);
    if (!current(pending)) return;
    checkedAt = new Date();
    updateResult = result ? `Версия ${result.version}. ${result.update_available ? "Доступно обновление." : "Обновлений нет."}` : `Проверка обновлений не выполнена${app.actionError ? `: ${app.actionError}` : "."}`;
  }

  $effect(() => {
    const key = serverKey;
    if (key === loadedKey) return;
    loadedKey = key;
    selectionRevision++;
    details = null;
    inspection = "";
    updateResult = "";
    checkedAt = null;
    inspectedAt = null;
    loadingDetails = false;
    peerFlow = null;
    profile = null;
    shareMessage = "";
    dialogError = "";
    maintenance = null;
    editFlow = null;
    warpDialog = false;
    warpTerms = false;
    if (key && server?.managed) void inspect(key, "Первичная проверка");
  });
  onDestroy(() => { selectionRevision++; });

  async function savePeer(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (!server || !peerFlow || cannotChange || (peerFlow.kind !== "create" && peerFlow.kind !== "edit")) return;
    const parsed = friendNameSchema.safeParse(peerName);
    if (!parsed.success) { dialogError = "Введите имя от 1 до 60 символов без управляющих знаков."; return; }
    const name = parsed.data;
    const editedKey = peerFlow.kind === "edit" ? peerFlow.peer.public_key : null;
    if (peers.some(peer => peer.public_key !== editedKey && peer.name.toLowerCase() === name.toLowerCase())) {
      dialogError = "Активный доступ с таким именем уже существует.";
      return;
    }
    dialogError = "";
    const pending = request(server.public_key);
    const result = peerFlow.kind === "edit" ? await app.renameFriend(pending.key, peerFlow.peer.public_key, name) : await app.createFriend(pending.key, name);
    if (!current(pending)) return;
    if (!result && committed()) return;
    if (!result) return error();
    details = result;
    closePeer();
  }

  async function revokePeer(): Promise<void> {
    if (!server || peerFlow?.kind !== "revoke" || cannotChange) return;
    const pending = request(server.public_key);
    const result = await app.revokeFriend(pending.key, peerFlow.peer.public_key);
    if (!current(pending)) return;
    if (!result && committed()) return;
    if (!result) return error();
    details = result;
    closePeer();
  }

  async function openShare(peer: FriendPeer): Promise<void> {
    if (!server || busy) return;
    openPeer({ kind: "share", peer });
    const pending = request(server.public_key);
    const result = await app.friendProfile(pending.key, peer.public_key);
    if (!current(pending) || peerFlow?.kind !== "share" || peerFlow.peer.public_key !== peer.public_key) return;
    if (!result) return error();
    profile = result;
  }

  async function selectProfile(message: string) {
    showProfile = true;
    await tick();
    document.querySelector<HTMLTextAreaElement>("#peer-profile")?.select();
    shareMessage = message;
  }

  async function copyProfile(): Promise<void> {
    if (!profile) return;
    const pending = request(serverKey);
    try { await navigator.clipboard.writeText(profile.profile); if (current(pending)) shareMessage = "Конфигурация скопирована."; }
    catch { if (current(pending)) await selectProfile("Скопируйте выделенный текст вручную."); }
  }

  function downloadProfile(): void {
    if (!profile) return;
    try {
      const url = URL.createObjectURL(new Blob([profile.profile], { type: server?.core ? "application/json" : "text/plain;charset=utf-8" }));
      const link = document.createElement("a");
      link.href = url;
      link.download = server?.core ? "gofro-core.json" : "wg.conf";
      document.body.append(link);
      link.click();
      link.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 1_000);
    } catch { void selectProfile("Сохраните выделенный текст вручную."); }
  }

  async function maintain(): Promise<void> {
    if (!server || !maintenance || cannotChange) return;
    const action = maintenance;
    const pending = request(server.public_key);
    const result = action === "update" ? await app.updateManagedServer(pending.key) : await app.restartServer(pending.key);
    if (!current(pending)) return;
    if (!result && committed()) return;
    if (!result) return error();
    maintenance = null;
    await inspect(pending.key, action === "update" ? "Обновление завершено" : "VPN перезапущен");
  }

  async function saveWarp(): Promise<void> {
    if (!server || cannotChange || (warpEnable && !warpTerms)) return;
    const pending = request(server.public_key);
    const result = await app.setWarp(pending.key, warpEnable, warpEnable && warpTerms);
    if (!current(pending)) return;
    if (!result && committed()) return;
    if (!result) { details = null; return error(); }
    details = result;
    warpDialog = false;
    inspectedAt = new Date();
  }

  function openWarp(enable: boolean) {
    app.clearActionError();
    dialogError = "";
    warpEnable = enable;
    warpTerms = false;
    warpDialog = true;
  }
</script>

<svelte:head><title>Управление сервером · Gofro VPN</title></svelte:head>

<a class="text-link back" href={p("/servers")}><ArrowLeft class="icon" />Все серверы</a>
{#if app.warningServerKey === serverKey}<OperationWarning onrefresh={() => inspect(serverKey)} />{/if}

{#if !serverKey}
  <section class="panel">
    <div class="panel-head"><h1>Выберите сервер</h1></div>
    <div class="panel-body">
      {#each status.servers as item (item.public_key)}
        <a class="choice-button" href={serverManagementPath(item.public_key)}>
          <ServerMarker emoji={item.emoji} />
          <span><strong>{item.name}</strong><small>{item.managed ? "Свой VPS" : "VPN-профиль"}</small></span>
          <ChevronRight class="icon" />
        </a>
      {:else}
        <p class="small">Сначала добавьте свой VPS, чтобы управлять доступами друзей.</p>
      {/each}
      <div class="form-actions">
        <button class="btn primary" type="button" disabled={cannotChange} onclick={() => editFlow = { kind: "vps" }}>
          <Plus size={17} />Добавить свой VPS
        </button>
      </div>
    </div>
  </section>
{:else if !server}
  <section class="panel empty"><h1>Сервер не найден</h1><p>Он удалён или ссылка устарела.</p></section>
{:else}
  {@const state = serverState(status, server, stale, app.connected)}
  {@const enabled = selected && status.vpn_enabled}
  <div class="section-caption management-heading">
    <ServerMarker emoji={server.emoji} />
    <div class="row-main"><h1>{server.name}</h1><p>{server.managed ? "Свой VPS" : "Импортированный профиль"} · <span class="mono">{server.endpoint}</span></p></div>
    <button class="btn" type="button" disabled={cannotChange} onclick={() => editFlow = { kind: "edit", publicKey: server.public_key }}><Pencil size={16} />Изменить профиль</button>
  </div>
  <div class="management" class:managed={server.managed}>
    <div class="stack">
      <section class="panel">
        <div class="panel-head">
          <h2>{protocol(server)}</h2>
          <span class="tag {state.key}"><span class="dot"></span>{state.label}</span>
        </div>
        <div class="panel-body">
          {#if !supported(status, server)}
            <p class="notice">На этом роутере доступен только Gofro Core.</p>
          {/if}
          {#if core?.stalled}
            <p class="notice warning" role="status">{core.stalled < core.connected
              ? "Часть соединений не отвечает дольше 3 секунд. Новые пакеты идут по оставшимся каналам."
              : "Все соединения ждут ответа дольше 3 секунд. Если связь не восстановится, роутер подключится заново."}</p>
          {/if}
          <dl class="key-values">
            {#if !stale && selected && status.peer}
              <div><dt>{server.core ? "Последняя проверка связи" : "Последний обмен ключами"}</dt><dd>{formatAgo(status.peer.handshake_age_seconds)}</dd></div>
            {/if}
            {#if core}
              <div><dt>Соединений</dt><dd>{core.connected}</dd></div>
              {#if core.stalled}<div><dt>Без ответа</dt><dd>{core.stalled}</dd></div>{/if}
              <div><dt>Соединений с запуска</dt><dd>{core.sessions}</dd></div>
              <div><dt>Отброшено пакетов</dt><dd>{core.dropped}</dd></div>
            {/if}
          </dl>
          {#if core?.dropped_queue !== undefined}
            <details class="disclosure diagnostics">
              <summary>Диагностика трафика</summary>
              <dl class="key-values">
                <div><dt>Переполнение очереди</dt><dd>{core.dropped_queue}</dd></div>
                <div><dt>Снижение нагрузки TCP</dt><dd>{core.dropped_early ?? "—"}</dd></div>
                <div><dt>Отсутствие связи</dt><dd>{core.dropped_offline ?? "—"}</dd></div>
                <div><dt>Неверный адрес или пакет</dt><dd>{core.dropped_invalid ?? "—"}</dd></div>
                <div><dt>Передано с отметкой ECN</dt><dd>{core.ecn_marked ?? "—"}</dd></div>
              </dl>
            </details>
          {/if}
          <button class="btn w-full" type="button" disabled={cannotChange || (!enabled && !supported(status, server))}
            onclick={() => editFlow = enabled ? { kind: "disconnect" } : { kind: "connect", publicKey: server.public_key }}>
            {enabled ? "Отключить VPN" : "Подключить VPN"}
          </button>
          {#if !server.managed}<p class="support-text">Доступами и обновлениями управляет владелец сервера.</p>{/if}
        </div>
      </section>
      {#if server.managed}
        <section class="panel">
          <div class="panel-head"><h2>Состояние VPS</h2>
            <button class="btn" type="button" disabled={busy} onclick={() => inspect(server.public_key)}>Проверить</button>
          </div>
          <div class="panel-body">
            <p role="status">{loadingDetails ? "Проверяем сервер…" : inspection || "Ещё не проверено"}</p>
            {#if inspectedAt}<p class="small muted mt-2">Последняя проверка: {inspectedAt.toLocaleString("ru-RU")}</p>{/if}
          </div>
          <details class="disclosure maintenance">
            <summary>Обслуживание</summary>
            <div class="details-content">
              <div class="management-actions">
                <button class="btn" type="button" disabled={busy} onclick={() => checkUpdates(server.public_key)}>Проверить обновления</button>
                <button class="btn" type="button" disabled={cannotChange} onclick={() => { app.clearActionError(); dialogError = ""; maintenance = "update"; }}>Обновить</button>
                <button class="btn" type="button" disabled={cannotChange} onclick={() => { app.clearActionError(); dialogError = ""; maintenance = "restart"; }}>Перезапустить VPN</button>
              </div>
              {#if checkedAt}<p class="small mt-3" role="status">{checkedAt.toLocaleString("ru-RU")}. {updateResult}</p>{/if}
            </div>
          </details>
        </section>
      {/if}
    </div>
    {#if server.managed}
      <div class="stack">
        <section class="panel">
          <div class="panel-head">
            <h2>Cloudflare WARP</h2>
            {#if details?.warp}
              <span class="tag" class:connected={details.warp.connected} class:warning={details.warp.enabled && !details.warp.connected}>
                <span class="dot"></span>
                {details.warp.connected ? "Подключён" : details.warp.enabled ? "Нет связи" : details.warp.installed ? "Отключён" : "Не установлен"}
              </span>
            {/if}
          </div>
          <div class="panel-body">
            {#if details?.warp}
              <p class="muted small">WARP действует только для правил «VPN → WARP». Остальной трафик VPN и SSH идёт через IP вашего VPS. Выбрать страну нельзя.</p>
              {#if details.warp.enabled && !details.warp.connected}<p class="notice warning mt-3">WARP включён, но связь не подтверждена. Трафик WARP не выходит напрямую.</p>{/if}
              <div class="management-actions mt-5">
                <button class="btn" type="button" disabled={cannotChange} onclick={() => openWarp(true)}>{details.warp.enabled ? "Переподключить" : "Включить"}</button>
                {#if details.warp.enabled}<button class="btn" type="button" disabled={cannotChange} onclick={() => openWarp(false)}>Отключить</button>{/if}
              </div>
            {:else}
              <p class="muted small" role="status">{loadingDetails ? "Получаем состояние WARP…" : details ? "Для WARP требуется обновление серверного пакета Gofro." : "Проверьте сервер, чтобы получить состояние WARP."}</p>
            {/if}
          </div>
        </section>
        <section class="panel">
          <div class="panel-head"><h2>Доступы друзей {#if activePeers !== null}<span class="count">{activePeers}</span>{/if}</h2>
            <button class="btn primary" type="button" disabled={cannotChange || !details} onclick={() => { peerName = ""; openPeer({ kind: "create" }); }}><Plus class="icon" />Создать доступ</button>
          </div>
          {#if details}
            {#each peers as peer (peer.public_key)}
              <article class="full-row peer-row">
                <div class="row-main"><h3>{peer.name}</h3><p>{peer.can_share ? "Доступ активен" : "Активен. Для этого доступа профиль не сохранён."}</p></div>
                {#if peer.can_share}
                  <button class="btn share" type="button" disabled={busy} aria-label={`Поделиться: ${peer.name}`} onclick={() => openShare(peer)}><Share size={17} /><span>Поделиться</span></button>
                {/if}
                <button class="icon-btn" type="button" disabled={cannotChange} aria-label={`Изменить доступ ${peer.name}`} onclick={() => { peerName = peer.name; openPeer({ kind: "edit", peer }); }}><Pencil size={17} /></button>
              </article>
            {:else}
              <div class="empty"><h3>Пока нет доступов</h3><p>Для каждого друга создайте отдельный доступ.</p></div>
            {/each}
          {:else}
            <div class="panel-body"><p class="muted">{loadingDetails ? "Запрашиваем данные сервера…" : "Проверьте сервер, чтобы загрузить доступы."}</p>
              {#if !loadingDetails}<button class="btn mt-3" type="button" disabled={busy} onclick={() => inspect(server.public_key)}>Повторить</button>{/if}
            </div>
          {/if}
        </section>
      </div>
    {/if}
  </div>
{/if}

{#snippet feedback()}
  {#if dialogError || app.actionError}
    <p class="error" role="alert">{dialogError || app.actionError}</p>
  {/if}
  {#if stale}
    <p class="notice warning mt-3" role="status">
      Состояние роутера не подтверждено.
      <button class="text-link" type="button" disabled={busy} onclick={app.refresh}>Обновить состояние</button>
    </p>
  {/if}
{/snippet}

{#if peerFlow?.kind === "create" || peerFlow?.kind === "edit"}
  {@const peer = peerFlow.kind === "edit" ? peerFlow.peer : null}
  {@const tooLong = characterCount(peerName) > 60}
  <Dialog title={peer ? "Изменить доступ" : "Доступ другу"} onclose={closePeer} {busy}>
    <form onsubmit={savePeer}>
      <label class="field">Имя друга
        <input bind:value={peerName} required maxlength="120" autocomplete="off" disabled={busy} aria-invalid={tooLong} />
      </label>
      {#if tooLong}<p class="error" role="alert">Имя не должно быть длиннее 60 символов.</p>{/if}
      {@render feedback()}
      <div class="form-actions">
        {#if peer}
          <button class="btn ghost danger" type="button" disabled={cannotChange} onclick={() => openPeer({ kind: "revoke", peer })}>Отозвать</button>
        {/if}
        <button class="btn primary" type="submit" disabled={cannotChange || tooLong}>
          {busy ? "Сохраняем…" : peer ? "Сохранить" : "Создать доступ"}
        </button>
      </div>
    </form>
  </Dialog>
{:else if peerFlow?.kind === "revoke"}
  {@const peer = peerFlow.peer}
  <Dialog title="Отозвать доступ?" onclose={closePeer} {busy}>
    <p class="dialog-intro">Профиль «{peer.name}» перестанет работать. Ваше подключение и доступы других друзей сохранятся.</p>
    {@render feedback()}
    <div class="form-actions">
      <button class="btn ghost" type="button" disabled={busy} onclick={() => openPeer({ kind: "edit", peer })}>Отмена</button>
      <button class="btn primary danger" type="button" disabled={cannotChange} onclick={revokePeer}>{busy ? "Отзываем…" : "Отозвать"}</button>
    </div>
  </Dialog>
{:else if peerFlow?.kind === "share"}
  {@const peer = peerFlow.peer}
  <Dialog title="Поделиться доступом" onclose={closePeer} {busy}>
    <p class="dialog-intro">Профиль для «{peer.name}» содержит закрытый ключ. Отправьте его только получателю.</p>
    {#if profile}
      <p class="small">Импорт у друга: Серверы → Добавить сервер → Файл настроек VPN.</p>
      <button class="text-link mt-2" aria-expanded={showProfile} type="button" onclick={() => showProfile = !showProfile}>
        {showProfile ? "Скрыть конфигурацию" : "Показать конфигурацию"}
      </button>
      {#if showProfile}
        <label class="field">Конфигурация<textarea id="peer-profile" readonly value={profile.profile} spellcheck="false"></textarea></label>
      {/if}
      <div class="form-actions peer-share-actions">
        <button class="btn" type="button" onclick={copyProfile}>Копировать текст</button>
        <button class="btn primary" type="button" onclick={downloadProfile}>Скачать {server?.core ? "gofro-core.json" : "wg.conf"}</button>
      </div>
      {#if shareMessage}<p class="small mt-3" role="status">{shareMessage}</p>{/if}
    {:else if busy}<p class="dialog-intro">Получаем конфигурацию доступа…</p>
    {:else}
      <p class="error" role="alert">{dialogError || app.actionError || "Конфигурация недоступна."}</p>
      <button class="btn" type="button" onclick={() => openShare(peer)}>Повторить</button>
    {/if}
  </Dialog>
{/if}

{#if maintenance}
  {@const update = maintenance === "update"}
  <Dialog title={update ? "Обновить VPN на сервере?" : "Перезапустить VPN на сервере?"} onclose={() => maintenance = null} {busy}>
    <p class="dialog-intro">Подключение прервётся у вас и у всех друзей.</p>
    {@render feedback()}
    <div class="form-actions">
      <button class="btn ghost" type="button" disabled={busy} onclick={() => maintenance = null}>Отмена</button>
      <button class="btn primary" type="button" disabled={cannotChange} onclick={maintain}>
        {update ? busy ? "Обновляем…" : "Обновить" : busy ? "Перезапускаем…" : "Перезапустить"}
      </button>
    </div>
  </Dialog>
{/if}
<ServerDialogs bind:flow={editFlow} />
{#if warpDialog}
  <Dialog title={warpEnable ? "Включить WARP на VPS?" : "Отключить WARP на VPS?"} onclose={() => warpDialog = false} {busy}>
    {#if warpEnable}
      <p class="dialog-intro">Сайты с маршрутом «VPN → WARP» будут открываться через Cloudflare. Адрес VPS для остального трафика сохранится.</p>
      <p class="notice">Для регистрации Gofro использует неофициальную утилиту wgcf из подписанного пакета. Трафик пойдёт через WireGuard в ядре Linux. Сторонняя установка WARP останется без изменений.</p>
      <label class="checkbox-field">
        <input type="checkbox" bind:checked={warpTerms} disabled={busy} />
        <span>Я принимаю <a href="https://www.cloudflare.com/application/terms/" target="_blank" rel="noreferrer">условия Cloudflare WARP</a> и разрешаю регистрацию и настройку WireGuard на VPS.</span>
      </label>
    {:else}
      <p class="dialog-intro">WARP отключится для всех роутеров этого VPS. Сайты с правилом «VPN → WARP» станут недоступны, без перехода на обычный IP. Обычный VPN продолжит работать.</p>
    {/if}
    {@render feedback()}
    <div class="form-actions">
      <button class="btn ghost" type="button" disabled={busy} onclick={() => warpDialog = false}>Отмена</button>
      <button class="btn primary" type="button" disabled={cannotChange || (warpEnable && !warpTerms)} onclick={saveWarp}>
        {busy ? "Настраиваем…" : warpEnable ? "Установить и включить" : "Отключить"}
      </button>
    </div>
  </Dialog>
{/if}

<style>
  .back { margin: -10px 0 16px; }
  .management-heading { padding-bottom: var(--gap); margin-bottom: var(--gap); border-bottom: 1px solid var(--border); }
  .management-heading :global(.country-code) { font-size: 28px; }
  .management { max-width: 680px; }
  .management.managed { max-width: none; display: grid; grid-template-columns: minmax(0, .9fr) minmax(0, 1.1fr); gap: clamp(32px, 5vw, 72px); }
  .panel-head { min-height: 54px; }
  .stack + .stack .panel:first-child .panel-body { border-top: 1px solid var(--line); padding-top: 14px; }
  .key-values + .btn, .diagnostics + .btn { margin-top: 10px; }
  .management-actions { display: flex; flex-wrap: wrap; gap: 10px; }
  .maintenance, .diagnostics { border-top: 1px solid var(--line); }
  .diagnostics { padding-inline: 0; }
  .peer-row { gap: 12px; }
  .peer-share-actions .btn { flex: 1 1 150px; }
  @media (max-width: 800px), (min-width: 901px) and (max-width: 1070px) {
    .management.managed { grid-template-columns: minmax(0, 1fr); }
  }
  @media (max-width: 600px) {
    .management-heading .btn { width: 100%; }
    .management-actions .btn { flex: 1 1 140px; }
    .share span { display: none; }
    .peer-row { gap: 8px; }
  }
</style>
