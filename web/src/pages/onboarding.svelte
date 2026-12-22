<script lang="ts">
    import ChevronRight from "lucide-svelte/icons/chevron-right";
    import Server from "lucide-svelte/icons/server";
    import Upload from "lucide-svelte/icons/upload";
    import { getAppContext } from "../app-context";
    import { supported } from "../domain/servers";
    import ServerDialogs, {
        type ServerDialogFlow,
    } from "../components/server-dialogs.svelte";
    import OperationWarning from "../components/operation-warning.svelte";
    import Brand from "../components/brand.svelte";
    import ThemeToggle from "../components/theme-toggle.svelte";

    const app = getAppContext();
    const onboarding = $derived(app.onboarding);
    const busy = $derived(app.busy);
    const hasServer = $derived(app.hasStatus && app.status.servers.some(server => supported(app.status, server)));
    let flow = $state<ServerDialogFlow>(null);

    async function finish() {
        if (!busy) await app.completeOnboarding();
    }
</script>

<svelte:head><title>Настройка · Gofro VPN</title></svelte:head>

<main class="access-page">
    <section class="access-card" aria-labelledby="onboarding-title">
        <div class="access-brand"><Brand /><ThemeToggle /></div>
        <ol class="setup-progress" aria-label="Ход настройки">
            <li
                class:done={onboarding?.step === "server" ||
                    onboarding?.step === "complete"}
                class:current={onboarding?.step === "admin"}
            >
                <span>1</span>Пароль
            </li>
            <li class:current={onboarding?.step === "server"}>
                <span>2</span>VPN
            </li>
        </ol>
        <div class="access-copy">
            <OperationWarning />
            {#if !onboarding}
                <h1 id="onboarding-title">Настройка Gofro VPN</h1>
                <p class="access-note">Получаем состояние настройки...</p>
            {:else if onboarding.step === "server"}
                <h1 id="onboarding-title">{hasServer ? "Сервер добавлен" : "Добавьте сервер"}</h1>
                <p class="access-note">{hasServer ? "Откройте панель, чтобы проверить подключение или выбрать сервер." : "Выберите способ настройки. Сервер можно добавить и позже."}</p>
                {#if app.hasStatus}
                    <div class="setup-choices">
                        <button
                            class="choice-button"
                            type="button"
                            disabled={busy}
                            onclick={() => (flow = { kind: "import" })}
                        >
                            <Upload size={20} />
                            <span>
                                <strong>Импортировать настройки</strong>
                                <small>Gofro Core (.json){#if !app.status.core_only} или WireGuard (.conf){/if}</small>
                            </span>
                            <ChevronRight size={20} />
                        </button>
                        <button
                            class="choice-button"
                            type="button"
                            disabled={busy}
                            onclick={() => (flow = { kind: "vps" })}
                        >
                            <Server size={20} />
                            <span>
                                <strong>Подключить свой сервер</strong>
                                <small>Настройка VPS по SSH</small>
                            </span>
                            <ChevronRight size={20} />
                        </button>
                    </div>
                {:else}
                    <p class="notice">Не удалось загрузить данные VPN.</p>
                    <button
                        class="btn ghost access-submit"
                        type="button"
                        onclick={app.refresh}>Повторить</button
                    >
                {/if}
                {#if app.actionError}
                    <p class="error" role="alert">
                        {app.actionError}
                    </p>
                {/if}
                <button
                    class="btn access-submit"
                    class:primary={hasServer}
                    class:ghost={!hasServer}
                    type="button"
                    onclick={finish}
                    disabled={busy}
                    >{busy
                        ? "Завершаем..."
                        : hasServer
                          ? "Завершить настройку"
                          : "Настроить позже"}
                </button>
            {:else}
                <h1 id="onboarding-title">Требуется миграция OpenWrt</h1>
                <p class="access-note" role="alert">
                    Сервер вернул устаревший этап настройки сети. Обновите Gofro
                    VPN: панель не изменяет настройки OpenWrt.
                </p>
            {/if}
        </div>
    </section>
</main>

{#if app.hasStatus}<ServerDialogs bind:flow />{/if}
