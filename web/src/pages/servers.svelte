<script lang="ts">
  import Plus from "lucide-svelte/icons/plus";
  import Pencil from "lucide-svelte/icons/pencil";
  import ArrowUpRight from "lucide-svelte/icons/arrow-up-right";
  import ServerIcon from "lucide-svelte/icons/server";
  import { getAppContext } from "../app-context";
  import DataTable from "../components/data-table.svelte";
  import type { Column } from "../components/data-table";
  import type { Server } from "../domain/models";
  import { protocol, serverSearch, serverState, supported } from "../domain/servers";
  import ServerDialogs, { type ServerDialogFlow } from "../components/server-dialogs.svelte";
  import ServerMarker from "../components/server-marker.svelte";
  import { serverManagementPath } from "../router";
  import { connectionCount } from "../format";

  const app = getAppContext();
  const status = $derived(app.status);
  const stale = $derived(Boolean(app.statusUncertain || app.pollError));
  let flow = $state<ServerDialogFlow>(null);
  let query = $state("");

  // Service rows from https://21st.dev/@lglabgreg/components/dashblocks-data-table-04
  const stateOf = (server: Server) => serverState(status, server, stale, app.connected);
  const columns: Column<Server>[] = [
    { label: "Сервер", value: server => server.name },
    { label: "Состояние", value: server => stateOf(server).rank },
    { label: "Протокол", value: protocol },
    { label: "Действия", end: true },
  ];
</script>

<svelte:head><title>Серверы · Gofro VPN</title></svelte:head>

{#snippet add()}
  <button class="btn primary" type="button" disabled={app.busy || stale} onclick={() => flow = { kind: "add" }}>
    <Plus class="icon" />Добавить сервер
  </button>
{/snippet}

<div class="page-heading">
  <h1>Серверы</h1>
  {#if status.servers.length}{@render add()}{/if}
</div>
{#if !status.servers.length}
  <section class="empty">
    <span class="tile"><ServerIcon /></span>
    <h2>Добавьте первый сервер</h2>
    <p>Импортируйте профиль Gofro Core{#if !status.core_only} или WireGuard{/if} либо настройте свой VPS по SSH.</p>
    {@render add()}
  </section>
{:else}
  {#if status.core_only && status.servers.some(item => !item.core)}
    <p class="notice">Этот роутер поддерживает только Gofro Core. Профили WireGuard сохранены, но подключиться к ним нельзя.</p>
  {/if}
  <DataTable rows={status.servers} {columns} caption="Сохранённые серверы"
    initialSort={{ column: 1, direction: "descending" }} keyOf={server => server.public_key}
    searchLabel="Поиск серверов" placeholder="Имя, адрес, протокол" bind:query
    search={serverSearch}>
    {#snippet row(server)}
      {@const selected = status.active_server_key === server.public_key}
      {@const enabled = selected && status.vpn_enabled}
      {@const state = stateOf(server)}
      <tr class="server-row" class:connected={state.key === "connected"}>
        <td>
          <a class="server-name" href={serverManagementPath(server.public_key)}>
            <ServerMarker emoji={server.emoji} />
            <div class="row-main">
              <h2>{server.name}</h2>
              <p class="mono" title={server.endpoint}>{server.endpoint}</p>
            </div>
          </a>
        </td>
        <td class="status">
          <span class="tag {state.key}"><span class="dot"></span>{state.label}</span>
          {#if enabled && server.core && status.core && !stale}
            <small class:stalled={Boolean(status.core.stalled)}>
              {#if status.core.stalled}
                Без ответа: {status.core.stalled} из {status.core.connected}
              {:else}
                {connectionCount(status.core.connected)}<span class="losses"> · Потери: {status.core.dropped}</span>
              {/if}
            </small>
          {/if}
        </td>
        <td class="protocol">
          {protocol(server)}
          <small>{server.managed ? "Свой VPS" : "Импорт"}</small>
        </td>
        <td class="actions">
          <div class="server-actions">
            <a class="text-link" href={serverManagementPath(server.public_key)} aria-label={`${server.managed ? "Управление" : "Подробнее"}: ${server.name}`}>
              {server.managed ? "Управление" : "Подробнее"}<ArrowUpRight size={14} />
            </a>
            <button class="icon-btn" type="button" title="Изменить профиль" aria-label={`Настройки ${server.name}`} disabled={app.busy || stale}
              onclick={() => flow = { kind: "edit", publicKey: server.public_key }}><Pencil size={15} /></button>
            <button class="btn" type="button" disabled={app.busy || stale || (!enabled && !supported(status, server))}
              aria-label={enabled ? "Отключить VPN" : `Подключить ${server.name}`}
              onclick={() => flow = enabled ? { kind: "disconnect" } : { kind: "connect", publicKey: server.public_key }}>
              {enabled ? "Отключить" : "Подключить"}
            </button>
          </div>
        </td>
      </tr>
    {/snippet}
    {#snippet empty()}
      <div class="empty"><h2>Серверы не найдены</h2><button class="btn" onclick={() => query = ""}>Очистить поиск</button></div>
    {/snippet}
  </DataTable>
{/if}

<ServerDialogs bind:flow onadded={() => query = ""} />

<style>
  .server-name { display: flex; align-items: center; gap: 12px; }
  .server-name h2 { font-size: 14px; font-weight: 630; }
  .server-name:hover h2 { text-decoration: underline; text-underline-offset: 3px; }
  .server-name .mono, .server-row small { display: block; color: var(--muted); font-size: 12px; margin-top: 3px; }
  .server-name .mono { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .server-row td:first-child { width: 31%; max-width: 1px; }
  .status { width: 23%; }
  .status .stalled { color: var(--warning); }
  .protocol { white-space: nowrap; }
  .actions { width: 1%; }
  .server-actions { display: flex; align-items: center; justify-content: flex-end; gap: 10px; white-space: nowrap; }
  .server-actions .text-link { gap: 3px; }
  .server-actions .btn { min-width: 109px; min-height: 34px; padding-block: 6px; }
  @container workspace (max-width: 790px) {
    .server-actions { gap: 5px; }
    .server-name { gap: 8px; }
    .server-actions .btn { padding-inline: 8px; min-width: 102px; }
    .losses { display: none; }
  }
  @container workspace (width < 600px) {
    .server-row { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 4px 8px; padding-block: 15px; }
    .server-row td:first-child, .status, .actions { width: auto; max-width: none; }
    .server-name { align-items: flex-start; }
    .server-name :global(.country-code) { font-size: 17px; width: 22px; }
    .status { text-align: right; }
    .status small:not(.stalled) { display: none; }
    .status .stalled { max-width: 13em; }
    .protocol { grid-column: 1 / -1; color: var(--muted); font-size: 12px; padding-left: 30px; }
    .protocol small { display: inline; }
    .protocol small::before { content: " · "; }
    .actions { grid-column: 1 / -1; }
    .server-actions { margin-top: 6px; }
    .server-actions .text-link { margin-right: auto; }
    .server-actions .btn { min-height: 38px; }
  }
</style>
