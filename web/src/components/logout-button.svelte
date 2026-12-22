<script lang="ts">
  import LogOut from "lucide-svelte/icons/log-out";
  import { getAppContext } from "../app-context";
  import Dialog from "./dialog.svelte";

  let { compact = false }: { compact?: boolean } = $props();
  const app = getAppContext();
  let open = $state(false);
</script>

<button
  type="button" class={compact ? "nav-link" : "btn"}
  aria-label={compact ? "Выйти из панели" : undefined} title="Выйти из панели"
  disabled={app.busy} onclick={() => open = true}
>
  <LogOut class="icon" />{#if compact}<span>Выйти из панели</span>{:else}Выйти{/if}
</button>

{#if open}
  <Dialog title="Выйти из панели?" busy={app.busy} onclose={() => open = false}>
    <p class="dialog-intro">Состояние VPN и правила не изменятся. Чтобы вернуться, введите пароль администратора.</p>
    <div class="form-actions">
      <button class="btn ghost" type="button" onclick={() => open = false}>Отмена</button>
      <button class="btn primary" type="button" disabled={app.busy} onclick={app.logoutAuth}>Выйти</button>
    </div>
  </Dialog>
{/if}
