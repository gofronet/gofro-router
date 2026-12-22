<script lang="ts">
  import { getAppContext } from "../app-context";
  import type { RoutingTest } from "../domain/models";
  import { routeHost, targets } from "../pages/routing-rules";

  const app = getAppContext();
  let value = $state("");
  let result = $state<RoutingTest | null>(null);
  let error = $state("");
  let testing = $state(false);

  async function test(event: SubmitEvent) {
    event.preventDefault();
    if (!value.trim() || testing) return;
    testing = true;
    error = "";
    result = null;
    try {
      result = await app.testRouting(routeHost(value));
    } catch (reason) {
      error = reason instanceof Error ? reason.message : "Не удалось проверить маршрут";
    } finally {
      testing = false;
    }
  }
</script>

<form onsubmit={test}>
  <label class="field">Сайт или IP-адрес
    <input bind:value placeholder="Например, example.com" required autocapitalize="off" spellcheck="false"
      disabled={testing} oninput={() => { result = null; error = ""; }} />
  </label>
  {#if result}
    <div class="notice" role="status">
      <strong>{result.value} → {targets.find(target => target.value === result?.target)?.label}</strong>
      <p class="mt-1">{result.matched_rule ? `Правило: ${result.matched_rule}` : "Маршрут по умолчанию"}</p>
      {#if result.scope === "domain_preview"}<p class="mt-2">Предварительный результат. Правила для IP и локальной сети зависят от ответа DNS.</p>{/if}
      {#if !app.status.vpn_enabled}<p class="mt-2">VPN отключён. Правила блокировки могут оставаться активными.</p>
      {:else if !app.connected}<p class="mt-2">Соединение с VPN не подтверждено.</p>{/if}
    </div>
  {/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  <button class="btn primary w-full" disabled={testing || !value.trim()}>{testing ? "Проверяем…" : "Проверить"}</button>
</form>
