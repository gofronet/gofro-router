<script lang="ts">
  import type { Snippet } from "svelte";
  import ChartNoAxesCombined from "lucide-svelte/icons/chart-no-axes-combined";
  import Server from "lucide-svelte/icons/server";
  import Route from "lucide-svelte/icons/route";
  import MonitorSmartphone from "lucide-svelte/icons/monitor-smartphone";
  import Settings from "lucide-svelte/icons/settings";
  import RefreshCw from "lucide-svelte/icons/refresh-cw";
  import PanelLeftClose from "lucide-svelte/icons/panel-left-close";
  import PanelLeftOpen from "lucide-svelte/icons/panel-left-open";
  import X from "lucide-svelte/icons/x";
  import { getAppContext } from "./app-context";
  import { isActive, p, route } from "./router";
  import OperationWarning from "./components/operation-warning.svelte";
  import Brand from "./components/brand.svelte";
  import ThemeToggle from "./components/theme-toggle.svelte";
  import LogoutButton from "./components/logout-button.svelte";

  let { children }: { children: Snippet } = $props();
  const navigation = [
    { path: "/", label: "Обзор", icon: ChartNoAxesCombined },
    { path: "/servers", label: "Серверы", icon: Server },
    { path: "/routing", label: "Правила", icon: Route },
    { path: "/devices", label: "Устройства", icon: MonitorSmartphone },
    { path: "/system", label: "Настройки", icon: Settings },
  ] as const;
  const app = getAppContext();
  const status = $derived(app.hasStatus ? app.status : null);
  const management = $derived(isActive("/server-management"));
  const current = $derived(management ? navigation[1] : navigation.find(item => isActive(item.path)) ?? navigation[0]);
  const stale = $derived(Boolean(app.pollError || app.statusUncertain || !status));
  const routerState = $derived(app.pollError ? "Нет связи" : app.statusUncertain ? "Нет данных" : "Роутер на связи");
  const rules = $derived(status?.routing.config);
  let refreshing = $state(false);
  let collapsed = $state(false);
  try { collapsed = localStorage.getItem("gofro-sidebar") === "collapsed"; } catch { /* Optional preference */ }

  function toggleSidebar() {
    collapsed = !collapsed;
    try { localStorage.setItem("gofro-sidebar", collapsed ? "collapsed" : "expanded"); } catch { /* Storage may be disabled */ }
  }

  async function refresh() {
    refreshing = true;
    try {
      await Promise.all([app.refresh(), isActive("/devices") && app.refreshLanDevices()]);
    } finally {
      refreshing = false;
    }
  }
</script>

<a class="skip" href="#content" onclick={event => { event.preventDefault(); document.getElementById("content")?.focus(); }}>К содержимому</a>
<!-- Svelte adaptation of https://21st.dev/@wensity/components/sidebar -->
<header class="sidebar" data-collapsed={collapsed}>
  <div class="sidebar-header">
    <a class="brand-link" href={p("/")} aria-label="Gofro VPN — обзор"><Brand /></a>
    <button class="icon-btn sidebar-toggle" type="button" aria-controls="sections" aria-expanded={!collapsed}
      title={collapsed ? "Развернуть меню" : "Свернуть меню"} onclick={toggleSidebar}>
      {#if collapsed}<PanelLeftOpen size={17} />{:else}<PanelLeftClose size={17} />{/if}
    </button>
  </div>
  <nav class="navigation" id="sections" aria-label="Основная навигация">
    {#each navigation as item (item.path)}
      {@const Icon = item.icon}
      {@const count = item.path === "/servers" ? status?.servers.length : item.path === "/routing" && rules ? rules.domain_rules.length + rules.ip_rules.length : null}
      <a class="nav-link" href={p(item.path)} aria-label={collapsed ? item.label : undefined} title={collapsed ? item.label : undefined}
        aria-current={current === item ? management ? "true" : "page" : undefined}>
        <Icon class="icon" /><span>{item.label}</span>
        {#if count != null}<span class="nav-count">{count}</span>{/if}
      </a>
    {/each}
  </nav>
  <div class="sidebar-actions">
    <ThemeToggle sidebar />
    <LogoutButton compact />
  </div>
  {#if status}
    <div class="router-state" class:stale title={routerState}>
      <span class="dot"></span>
      <div class="router-info"><span>{routerState}</span><small>Gofro VPN {status.version}</small></div>
      <button class="icon-btn" type="button" aria-label="Обновить состояние" title={isActive("/devices") ? "Обновить состояние и список устройств" : "Обновить состояние"}
        disabled={refreshing || app.busy} onclick={refresh}><RefreshCw size={15} class={refreshing ? "motion-safe:animate-spin" : ""} /></button>
    </div>
  {/if}
</header>

<main class="app-main" id="content" tabindex="-1">
  {#if !status || app.loading}<h1 class="sr-only">{current.label}</h1>{/if}
  {#if app.loading}
    <section class="grid min-h-[50dvh] place-items-center text-center" role="status">
      <div><span class="loader"></span><p class="muted mt-4">Получаем данные роутера…</p></div>
    </section>
  {:else if !status}
    <section class="panel empty mx-auto max-w-xl" role="alert">
      <h2>Роутер не отвечает</h2>
      <p>{app.pollError || "Проверьте подключение к сети роутера."}</p>
      <button class="btn primary mt-6" type="button" disabled={refreshing} onclick={refresh}>Повторить</button>
    </section>
  {:else}
    {#if app.pollError}
      <div class="notice warning" role="status">Данные устарели. {app.pollError} <button class="text-link" disabled={app.busy || refreshing} onclick={refresh}>Повторить</button></div>
    {/if}
    {#if app.actionError}
      <div class="notice error alert-row" role="alert">{app.actionError}
        <button class="icon-btn" aria-label="Закрыть сообщение" type="button" onclick={app.clearActionError}><X class="icon" /></button>
      </div>
    {/if}
    {#if !(management && app.warningServerKey === route.search.server)}<OperationWarning />{/if}
    {#if status.routing.degraded}
      <div class="notice error" role="alert">Не удалось восстановить маршрутизацию. Сохранённые правила могут не соответствовать действующим. Повторно сохраните правила.</div>
    {/if}
    {@render children()}
  {/if}
</main>
