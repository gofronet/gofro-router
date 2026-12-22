<script lang="ts">
  import Sun from "lucide-svelte/icons/sun";
  import Moon from "lucide-svelte/icons/moon";
  import Monitor from "lucide-svelte/icons/monitor";
  import LogoutButton from "../components/logout-button.svelte";
  import { getAppContext } from "../app-context";
  import { appearance, setTheme } from "../stores/theme.svelte";
  import Dialog from "../components/dialog.svelte";
  import ChangePassword from "../components/change-password.svelte";

  const app = getAppContext();
  const status = $derived(app.status);
  const update = $derived(status.update);
  const themes = [
    { value: "light", label: "Светлая", icon: Sun },
    { value: "dark", label: "Тёмная", icon: Moon },
    { value: "system", label: "Системная", icon: Monitor },
  ] as const;
  let confirm = $state(false);
  const updateMessage = $derived(
    update.running ? "Устанавливаем обновление. Панель может ненадолго отключиться." :
    update.result === "current" ? "Установлена последняя версия." :
    update.result === "updated" ? "Панель обновлена." :
    update.result === "failed" ? "Не удалось обновить. Проверьте интернет и попробуйте снова." : ""
  );
  const disabled = $derived(Boolean(app.busy || update.running || app.statusUncertain || app.pollError));

  async function perform() {
    if (disabled) return;
    await app.startUpdate();
    if (!app.actionError) confirm = false;
  }
</script>

<svelte:head><title>Настройки · Gofro VPN</title></svelte:head>

<div class="page-heading"><h1>Настройки</h1></div>

<!-- https://21st.dev/@clevision/components/shadcn-studio-account-settings-01 -->
{#snippet section(title: string, description: string, controls: import("svelte").Snippet)}
  <section class="settings-section">
    <div>
      <h2>{title}</h2>
      <p class="small muted mt-2">{description}</p>
    </div>
    <div class="settings-controls">
      {@render controls()}
    </div>
  </section>
{/snippet}

{#snippet themeControl()}
  <div class="segmented" role="group" aria-label="Оформление панели">
    {#each themes as theme (theme.value)}
      {@const Icon = theme.icon}
      <button type="button" aria-pressed={appearance.theme === theme.value} onclick={() => setTheme(theme.value)}>
        <Icon class="icon" />{theme.label}
      </button>
    {/each}
  </div>
{/snippet}

{#snippet security()}
  <ChangePassword />
  <div class="full-row">
    <div class="row-main"><h3>Текущий сеанс</h3><p>После выхода VPN продолжит работать.</p></div>
    <LogoutButton />
  </div>
{/snippet}

{#snippet updates()}
  <div class="full-row">
    <div class="row-main">
      <h3>Версия {status.version}</h3>
      {#if updateMessage}<p class:error={update.result === "failed"} role="status">{updateMessage}</p>{/if}
    </div>
    <button class="btn" type="button" {disabled} onclick={() => { app.clearActionError(); confirm = true; }}>
      {update.running ? "Обновляем…" : "Проверить обновления"}
    </button>
  </div>
  <div class="full-row">
    <div class="row-main"><h3>Автообновление</h3><p>Устанавливать новые версии без подтверждения.</p></div>
    <button class="switch" type="button" role="switch" aria-checked={update.auto_update_enabled ?? false} aria-label="Автообновление"
      {disabled} onclick={() => app.setAutoUpdate(!update.auto_update_enabled)}><span class="switch-track"></span></button>
  </div>
{/snippet}

{@render section("Оформление", appearance.theme === "system" ? "Тема меняется вместе с настройками устройства." : "Тема сохраняется в этом браузере.", themeControl)}
{@render section("Безопасность", "Доступ к панели роутера.", security)}
{@render section("Обновления Gofro", "Перед установкой роутер проверяет подпись новой версии.", updates)}

{#if confirm}
  <Dialog title="Проверить и установить обновление?" onclose={() => confirm = false} busy={app.busy}>
    <p class="dialog-intro">Если доступна новая версия, Gofro проверит её подпись и установит обновление. Панель может временно отключиться.</p>
    <div class="form-actions">
      <button class="btn ghost" type="button" disabled={app.busy} onclick={() => confirm = false}>Отмена</button>
      <button class="btn primary" type="button" {disabled} onclick={perform}>{app.busy ? "Выполняем…" : "Проверить и обновить"}</button>
    </div>
    {#if app.actionError || app.pollError}<p class="error" role="alert">{app.actionError || app.pollError}</p>{/if}
  </Dialog>
{/if}

<style>
  .settings-section { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 40px; padding-block: 32px; border-top: 1px solid var(--border); }
  .settings-section p { max-width: 34ch; }
  .settings-controls { grid-column: span 2; }
  .settings-controls :global(.full-row:first-child) { padding-top: 0; }
  .settings-controls :global(.full-row:last-child) { padding-bottom: 0; }
  @media (max-width: 760px), (min-width: 901px) and (max-width: 1010px) {
    .settings-section { grid-template-columns: minmax(0, 1fr); gap: 18px; padding-block: 24px; }
    .settings-section p { max-width: none; }
    .settings-controls { grid-column: auto; }
  }
  @media (max-width: 470px) {
    .segmented button { flex-direction: column; font-size: 12px; padding: 9px 4px; }
    .settings-controls :global(.full-row) { align-items: flex-start; }
    .settings-controls :global(.full-row .btn) { font-size: 12px; padding-inline: 9px; }
  }
  @media (max-width: 360px) {
    .settings-controls :global(.full-row .btn) { flex-basis: 100%; }
  }
</style>
