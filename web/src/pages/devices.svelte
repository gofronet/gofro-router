<script lang="ts">
  import { onMount } from "svelte";
  import Plus from "lucide-svelte/icons/plus";
  import MonitorSmartphone from "lucide-svelte/icons/monitor-smartphone";
  import Dialog from "../components/dialog.svelte";
  import DataTable from "../components/data-table.svelte";
  import type { Column } from "../components/data-table";
  import type { LanDevices } from "../domain/models";
  import { getAppContext } from "../app-context";
  import { macSchema } from "../api/schemas";

  const app = getAppContext();
  const saved = $derived(app.status.device_exclusions);
  const disabled = $derived(app.busy || app.statusUncertain || Boolean(app.pollError));
  const devices = $derived.by(() => {
    const inventory = new Map(app.lanDevices.devices.map(device => [device.mac, device]));
    for (const mac of saved) {
      if (!inventory.has(mac)) inventory.set(mac, { mac, addresses: [], name: null });
    }
    return [...inventory.values()];
  });
  let directOnly = $state(false);
  let query = $state("");
  type Client = LanDevices["devices"][number];
  const rows = $derived(directOnly ? devices.filter(device => saved.includes(device.mac)) : devices);
  const columns: Column<Client>[] = [
    { label: "Устройство", value: device => device.name || "" },
    { label: "IP-адрес", value: device => device.addresses[0] || "" },
    { label: "MAC-адрес", value: device => device.mac },
    { label: "Напрямую", value: device => Number(saved.includes(device.mac)), end: true },
  ];
  let manual = $state(false);
  let mac = $state("");
  let error = $state("");
  let message = $state("");

  onMount(() => { void app.refreshLanDevices(); });

  async function change(mac: string, excluded: boolean, name?: string | null) {
    message = "";
    if (await app.setDeviceExcluded({ mac, excluded })) {
      message = `${name || mac}: ${excluded ? "прямой доступ включён" : "прямой доступ отключён"}.`;
      return true;
    }
    return false;
  }

  async function add(event: SubmitEvent) {
    event.preventDefault();
    const parsed = macSchema.safeParse(mac);
    if (!parsed.success) { error = parsed.error.issues[0].message; return; }
    if (saved.includes(parsed.data)) { error = "Это устройство уже добавлено."; return; }
    error = "";
    if (await change(parsed.data, true)) {
      manual = false;
      query = "";
      directOnly = true;
    }
  }
</script>

<svelte:head><title>Устройства · Gofro VPN</title></svelte:head>

<section aria-labelledby="devices-title">
  <div class="page-heading">
    <h1 id="devices-title">Устройства</h1>
    <button class="btn primary" type="button" disabled={disabled || saved.length >= 256}
      onclick={() => { app.clearActionError(); mac = ""; error = ""; manual = true; }}>
      <Plus class="icon" />Добавить по MAC
    </button>
    <p class="small muted">Устройства с прямым доступом обходят VPN. Исключения: {saved.length} из 256.</p>
  </div>
  {#if app.inventoryLoading}
    <p class="notice" role="status">Обновляем список устройств…</p>
  {:else if app.lanDevices.discovery !== "complete"}
    <p class="notice warning" role="status">
      {app.lanDevices.discovery === "partial" ? "Список устройств неполный." : "Обнаружение устройств недоступно."}
      {app.inventoryError} Можно добавить MAC вручную.
      <button class="text-link" type="button" onclick={app.refreshLanDevices}>Повторить поиск</button>
    </p>
  {/if}
  {#if saved.length >= 256}<p class="notice">Достигнут лимит. Отключите прямой доступ для одного из устройств, чтобы добавить новое.</p>{/if}
  <p class="sr-only" role="status">{message}</p>
  <DataTable {rows} {columns} caption="Устройства локальной сети и исключения" keyOf={device => device.mac}
    searchLabel="Поиск устройств" placeholder="Имя, IP или MAC-адрес" bind:query filterKey={directOnly ? "direct" : "all"}
    search={device => [device.name, device.mac, ...device.addresses].join(" ")}>
    {#snippet filters()}
      <div class="segmented" role="group" aria-label="Фильтр устройств">
        <button aria-pressed={!directOnly} onclick={() => directOnly = false}>Все ({devices.length})</button>
        <button aria-pressed={directOnly} onclick={() => directOnly = true}>Напрямую ({saved.length})</button>
      </div>
    {/snippet}
    {#snippet row(device)}
      {@const excluded = saved.includes(device.mac)}
      <tr class="device">
        <td><h2>{device.name || "Устройство без имени"}</h2></td>
        <td>
          {#each device.addresses as address}
            <div class="mono">{address}</div>
          {:else}
            <span class="muted">Нет текущего IP</span>
          {/each}
        </td>
        <td><span class="mono muted">{device.mac}</span></td>
        <td>
          <div class="mode">
            <span>{app.mutation === `device-exclusion:${device.mac}` ? "Сохраняем…" : excluded ? "Напрямую" : "Общий режим"}</span>
            <button class="switch" type="button" role="switch" aria-checked={excluded} aria-label={`Напрямую: ${device.name || device.mac}`}
              disabled={disabled || (!excluded && saved.length >= 256)} onclick={() => change(device.mac, !excluded, device.name)}>
              <span class="switch-track"></span>
            </button>
          </div>
        </td>
      </tr>
    {/snippet}
    {#snippet empty()}
      {#if !app.inventoryLoading}
        <div class="empty">
          <span class="tile"><MonitorSmartphone /></span>
          <h2>{query.trim() ? "Устройство не найдено" : directOnly ? "Нет устройств с прямым доступом" : "Устройства не обнаружены"}</h2>
          {#if query || directOnly}<button class="btn" onclick={() => { query = ""; directOnly = false; }}>Сбросить фильтры</button>
          {:else}<p>Обновите список или добавьте устройство по MAC-адресу.</p>{/if}
        </div>
      {/if}
    {/snippet}
  </DataTable>
</section>

{#if manual}
  <Dialog title="Добавить по MAC" onclose={() => manual = false} busy={app.busy}>
    <p class="dialog-intro">Для этого устройства включится прямой доступ в интернет без VPN. Оно может быть сейчас отключено от сети.</p>
    <form onsubmit={add}>
      <label class="field">MAC устройства
        <input bind:value={mac} required placeholder="02:ab:cd:ef:01:23" autocapitalize="off" spellcheck="false"
          aria-invalid={Boolean(error)} aria-describedby={error ? "mac-error" : undefined} />
      </label>
      {#if error || app.actionError || app.pollError}<p class="error" role="alert" id="mac-error">{error || app.actionError || app.pollError}</p>{/if}
      <div class="form-actions">
        <button class="btn ghost" type="button" disabled={app.busy} onclick={() => manual = false}>Отмена</button>
        <button class="btn primary" disabled={disabled || saved.length >= 256}>Добавить напрямую</button>
      </div>
    </form>
  </Dialog>
{/if}

<style>
  .page-heading { row-gap: 8px; }
  .page-heading p { width: 100%; }
  .device td:first-child { width: 30%; }
  .device td:nth-child(2) { width: 25%; }
  .device h2 { font-size: 14px; font-weight: 600; }
  .mode { display: flex; justify-content: flex-end; color: var(--muted); font-size: 12px; gap: 8px; align-items: center; white-space: nowrap; }
  .mode > span { display: none; }
  @container workspace (width < 600px) {
    .device { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 2px 8px; padding-block: 14px; }
    .device td:first-child, .device td:nth-child(2) { width: auto; }
    .device td:last-child { grid-column: 2; grid-row: 1 / 4; align-self: center; }
    .mode { flex-direction: column-reverse; gap: 0; }
    .mode > span { display: inline; }
    .mono { font-size: 12px; }
  }
  @media (max-width: 355px) {
    .page-heading .btn { padding-inline: 8px; }
    .page-heading .btn :global(.icon) { display: none; }
  }
</style>
