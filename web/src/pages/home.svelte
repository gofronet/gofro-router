<script lang="ts">
  import Power from "lucide-svelte/icons/power";
  import ArrowLeftRight from "lucide-svelte/icons/arrow-left-right";
  import ArrowUpRight from "lucide-svelte/icons/arrow-up-right";
  import ChevronRight from "lucide-svelte/icons/chevron-right";
  import Plus from "lucide-svelte/icons/plus";
  import { getAppContext } from "../app-context";
  import { p, rulesPath, serverManagementPath } from "../router";
  import ServerDialogs, { type ServerDialogFlow } from "../components/server-dialogs.svelte";
  import TrafficPanel from "../components/traffic-panel.svelte";
  import RouteTest from "../components/route-test.svelte";
  import Dialog from "../components/dialog.svelte";
  import { connectionCount, formatAgo } from "../format";
  import { protocol, supported } from "../domain/servers";
  import { targets } from "./routing-rules";

  const app = getAppContext();
  const status = $derived(app.status);
  const server = $derived(status.servers.find(item => item.public_key === status.active_server_key));
  const routing = $derived(status.routing.config);
  const rules = $derived([...routing.domain_rules, ...routing.ip_rules]);
  const stale = $derived(Boolean(app.pollError || app.statusUncertain));
  const empty = $derived(!status.servers.length);
  const usable = $derived(server && supported(status, server));
  const needsProfile = $derived(!status.servers.some(item => supported(status, item)));
  const stateLabel = $derived(
    stale ? "Нет данных о VPN" :
    app.mutation === "mode" ? status.vpn_enabled ? "Отключаем VPN…" : "Подключаем VPN…" :
    app.connected ? "VPN подключён" : status.vpn_enabled ? "Нет связи с VPN" : "VPN отключён"
  );
  let flow = $state<ServerDialogFlow>(null);
  let testing = $state(false);

  function toggleVpn() {
    if (!app.requireFreshStatus()) return;
    if (status.vpn_enabled) flow = { kind: "disconnect" };
    else if (usable) void app.setMode(true);
    else flow = { kind: needsProfile ? "add" : "choose" };
  }
</script>

<svelte:head><title>Обзор · Gofro VPN</title></svelte:head>

<div class="page-heading connection">
  <div class="connection-content">
    <h1 aria-live="polite">
      <span class="dot" class:connected={app.connected} class:warning={stale || status.vpn_enabled && !app.connected}></span>
      {stateLabel}
    </h1>
    {#if server}
      <a class="active-server" href={serverManagementPath(server.public_key)} title={`Подробнее о сервере ${server.name}`}>
        {#if server.emoji}<span aria-hidden="true" class="flag">{server.emoji}</span>{/if}
        <strong>{server.name}</strong>
        <span>{protocol(server)}</span>
        {#if server.core && status.core && !stale && status.vpn_enabled}
          {#if status.core.stalled}
            <span class="connections stalled">Без ответа: {status.core.stalled} из {status.core.connected}</span>
          {:else if app.connected}
            <span class="connections">{connectionCount(status.core.connected)}</span>
          {/if}
        {/if}
        <ChevronRight size={14} />
      </a>
    {:else}
      <p class="connection-note">{empty ? "Добавьте свой VPS или импортируйте профиль VPN." : "Выберите сервер для подключения."}</p>
    {/if}
  </div>
  <div class="connection-actions">
    {#if usable || status.vpn_enabled}
      <button class="btn" type="button" disabled={app.busy || stale} onclick={() => flow = { kind: "choose" }}>
        <ArrowLeftRight class="icon" />Сменить сервер
      </button>
    {/if}
    <button class="btn primary" type="button" disabled={app.busy || stale} onclick={toggleVpn}>
      {#if needsProfile && !status.vpn_enabled}<Plus class="icon" />Добавить сервер
      {:else if !usable && !status.vpn_enabled}<ArrowLeftRight class="icon" />Выбрать сервер
      {:else}<Power class="icon" />{status.vpn_enabled ? "Отключить VPN" : "Подключить VPN"}{/if}
    </button>
  </div>
</div>

{#if server && !usable}
  <p class="notice">Этот роутер поддерживает только Gofro Core. {needsProfile ? "Добавьте профиль Core для подключения." : "Выберите сервер с этим протоколом."}</p>
{/if}
{#if !empty || status.history.length}<TrafficPanel />{/if}
<div class="overview-grid">
  <section class="panel" aria-labelledby="network-title">
    <div class="panel-head">
      <h2 id="network-title">Маршрутизация</h2>
      <button class="text-link" type="button" onclick={() => testing = true}>Проверить маршрут</button>
    </div>
    <a class="route-row" href={p("/routing")}>
      <span>Режим VPN</span><strong>{routing.mode === "rules" ? "По правилам" : "Весь интернет"}</strong>
      <ChevronRight size={14} />
    </a>
    <a class="route-row" href={rulesPath()}>
      <span>Правила</span>
      <strong>{routing.mode === "all" ? "Не применяются" : rules.length ? `Включено ${rules.filter(rule => rule.enabled).length} из ${rules.length}` : "Добавить"}</strong>
      <ChevronRight size={14} />
    </a>
    {#if routing.mode === "rules"}
      <a class="route-row" href={p("/routing")}>
        <span>По умолчанию</span>
        <strong>{targets.find(target => target.value === routing.default_target)?.label}</strong>
        <ChevronRight size={14} />
      </a>
    {/if}
    <a class="route-row" href={p("/devices")}>
      <span>Устройства</span><strong>{status.device_exclusions.length} напрямую</strong>
      <ChevronRight size={14} />
    </a>
  </section>
  {#if server}
    <section class="panel" aria-labelledby="tunnel-title">
      <div class="panel-head">
        <h2 id="tunnel-title">Подключение</h2>
        <a class="text-link" href={serverManagementPath(server.public_key)}>К серверу <ArrowUpRight size={14} /></a>
      </div>
      <dl class="key-values">
        <div><dt>Адрес сервера</dt><dd class="mono">{server.endpoint}</dd></div>
        <div><dt>Интерфейс</dt><dd class="mono">{status.interface || "—"}</dd></div>
        <div><dt>{server.core ? "Проверка связи" : "Обмен ключами"}</dt><dd>{stale || !status.vpn_enabled ? "—" : formatAgo(status.peer?.handshake_age_seconds)}</dd></div>
        {#if server.core && status.core}
          {#if !stale && status.core.stalled}
            <div><dt>Соединений без ответа</dt><dd>{status.core.stalled} из {status.core.connected}</dd></div>
          {/if}
          <div><dt>Отброшено пакетов</dt><dd>{stale ? "—" : status.core.dropped}</dd></div>
        {:else}
          <div><dt>Профиль</dt><dd>{server.managed ? "Свой VPS" : "Импорт"}</dd></div>
        {/if}
      </dl>
    </section>
  {/if}
</div>
<ServerDialogs bind:flow />
{#if testing}
  <Dialog title="Проверить маршрут" onclose={() => testing = false}><RouteTest /></Dialog>
{/if}
