<script module lang="ts">
    export type ServerDialogFlow =
        | { kind: "choose" | "add" | "import" | "vps" | "disconnect" }
        | { kind: "edit" | "delete"; publicKey: string }
        | { kind: "connect"; publicKey: string; fromPicker?: boolean }
        | null;
</script>

<script lang="ts">
    import Check from "lucide-svelte/icons/check";
    import ServerIcon from "lucide-svelte/icons/server";
    import Search from "lucide-svelte/icons/search";
    import Upload from "lucide-svelte/icons/upload";

    import { getAppContext } from "../app-context";
    import Dialog from "./dialog.svelte";
    import VpsSetup from "./vps-setup.svelte";
    import type { Server } from "../domain/models";
    import { protocol, serverSearch, serverState, supported } from "../domain/servers";
    import { tableRows } from "./data-table";
    import { p as path, serverManagementPath, isActive, navigate, route } from "../router";
    import ServerMarker from "./server-marker.svelte";

    let {
        flow = $bindable<ServerDialogFlow>(null),
        onadded,
    }: { flow?: ServerDialogFlow; onadded?: () => void } = $props();

    const app = getAppContext();
    const status = $derived(app.status);
    let name = $state("");
    let profile = $state("");
    let endpoint = $state("");
    let publicKey = $state("");
    let setupRunning = $state(false);
    const busy = $derived(app.busy || setupRunning);
    const stale = $derived(Boolean(app.pollError || app.statusUncertain));
    let error = $state("");
    let fileName = $state("Файл не выбран");
    let fileSelected = $state(false);
    let fileInput = $state<HTMLInputElement>();
    let fileVersion = 0;
    let emoji = $state("");
    let query = $state("");
    let originalProfile = $state("");
    let lastFlow = "";
    const fileId = $props.id();

    function flowServer(next: ServerDialogFlow): Server | undefined {
        if (!next || !("publicKey" in next)) return undefined;
        return status.servers.find(
            (item) => item.public_key === next.publicKey,
        );
    }

    const server = $derived(flowServer(flow));
    const profileChanged = $derived(Boolean(server && originalProfile && originalProfile !== JSON.stringify(server)));
    const editBlocked = $derived(busy || stale || profileChanged);
    const choices = $derived(tableRows(status.servers, [], serverSearch, query, null));
    const active = $derived(server?.public_key === status.active_server_key);
    // The agent switches to the first remaining profile. It refuses to delete
    // the last selected profile while VPN is on.
    const fallback = $derived(active ? status.servers.find(item => item.public_key !== status.active_server_key) : undefined);
    const lastInUse = $derived(active && status.vpn_enabled && !fallback);
    const invalidFallback = $derived(status.vpn_enabled && fallback && !supported(status, fallback));
    const flowKey = $derived(
        flow ? `${flow.kind}:${"publicKey" in flow ? flow.publicKey : ""}` : "",
    );

    $effect(() => {
        if (flowKey === lastFlow) return;
        const returningToEdit = flow?.kind === "edit" && lastFlow === `delete:${flow.publicKey}`;
        lastFlow = flowKey;
        if (flow) app.clearActionError();
        error = "";
        if (flow?.kind !== "choose" && flow?.kind !== "connect") query = "";
        setupRunning = false;
        fileName = "Файл не выбран";
        fileSelected = false;
        fileVersion++;
        if (returningToEdit || flow?.kind === "delete") return;
        originalProfile = "";
        if (flow?.kind === "edit" && server) {
            originalProfile = JSON.stringify(server);
            name = server.name;
            endpoint = server.endpoint;
            publicKey = server.public_key;
            emoji = server.emoji || "";
            return;
        }
        name = "";
        profile = "";
        endpoint = "";
        publicKey = "";
        emoji = "";
    });

    function close() {
        if (busy) return;
        fileVersion++;
        profile = "";
        flow = null;
    }

    function dismiss() {
        if (flow?.kind === "delete" && server) {
            flow = { kind: "edit", publicKey: server.public_key };
        } else if (flow?.kind === "connect" && flow.fromPicker) {
            flow = { kind: "choose" };
        } else close();
    }

    function showError(message: string) {
        error = message;
    }

    function clearFile() {
        fileVersion++;
        if (fileInput) fileInput.value = "";
        fileSelected = false;
        fileName = "Файл не выбран";
        profile = "";
        error = "";
    }

    async function readFile(
        event: Event & { currentTarget: HTMLInputElement },
    ) {
        const file = event.currentTarget.files?.[0];
        const version = ++fileVersion;
        fileName = file?.name || "Файл не выбран";
        fileSelected = Boolean(file);
        profile = "";
        if (!file) return;
        if (file.size > 65536) {
            showError("Размер профиля не должен превышать 64 КиБ.");
            return;
        }
        try {
            const text = await file.text();
            if (version !== fileVersion) return;
            if (!text.trim()) return showError("Файл пуст. Выберите другой профиль или вставьте текст.");
            if (!name.trim()) name = file.name.replace(/\.(json|conf)$/i, "");
            profile = text;
            error = "";
        } catch {
            if (version === fileVersion)
                showError("Не удалось прочитать выбранный файл.");
        }
    }

    async function importProfile(event: SubmitEvent) {
        event.preventDefault();
        if (busy || stale) return;
        const trimmedName = name.trim();
        if (!trimmedName || !profile.trim())
            return showError("Введите название и добавьте профиль VPN.");
        if (Array.from(trimmedName).length > 60)
            return showError("Название не должно быть длиннее 60 символов.");
        if (new TextEncoder().encode(profile).length > 65536)
            return showError(
                "Размер профиля не должен превышать 64 КиБ.",
            );
        if (status.core_only && !profile.trimStart().startsWith("{"))
            return showError("Для этого роутера нужен профиль Gofro Core в формате JSON.");
        if (profile.trimStart().startsWith("{")) {
            try { JSON.parse(profile); }
            catch { return showError("Не удалось прочитать JSON. Проверьте, что профиль скопирован полностью."); }
        }
        error = "";
        if (
            await app.importServer({
                name: trimmedName,
                profile: profile.trim(),
            })
        ) {
            profile = "";
            onadded?.();
            close();
        }
    }

    async function connect() {
        if (!server || busy || !supported(status, server)) return;
        if (!app.requireFreshStatus()) return;
        if (
            server.public_key !== status.active_server_key &&
            !(await app.selectServer(server.public_key))
        )
            return;
        if (app.actionWarning && !app.warningServerKey) {
            close();
            return;
        }
        if (await app.setMode(true)) close();
    }

    async function disconnect() {
        if (busy) return;
        if (await app.setMode(false)) close();
    }

    async function saveEdit(event: SubmitEvent) {
        event.preventDefault();
        if (!server || editBlocked) return;
        if (!name.trim())
            return showError("Введите название профиля.");
        if (Array.from(name.trim()).length > 60)
            return showError("Название не должно быть длиннее 60 символов.");
        const next = {
            name: name.trim(),
            endpoint: server.managed || server.core ? server.endpoint : endpoint.trim(),
            public_key: server.managed || server.core ? server.public_key : publicKey.trim(),
            emoji,
        };
        if (!next.endpoint || !next.public_key)
            return showError("Введите адрес сервера и публичный ключ.");
        error = "";
        const key = server.public_key;
        if (await app.updateServer(key, next)) {
            close();
            if (key !== next.public_key && !app.statusUncertain && isActive("/server-management") && route.search.server === key) {
                void navigate("/server-management", { replace: true, search: { server: next.public_key } });
            }
        }
    }

    async function remove() {
        if (!server || editBlocked || lastInUse || invalidFallback) return;
        const key = server.public_key;
        if (await app.removeServer(key)) {
            close();
            if (isActive("/server-management") && route.search.server === key) {
                void navigate("/servers", { replace: true });
            }
        }
    }

    const emojiGroups = [
        {
            title: "Значки",
            options: [
                ["", "Без значка"],
                ["🌍", "Земля"],
                ["🏠", "Дом"],
                ["💼", "Работа"],
                ["🚀", "Ракета"],
                ["⚡", "Молния"],
                ["🛡️", "Щит"],
                ["🔑", "Ключ"],
                ["🐈", "Кот"],
                ["🦊", "Лиса"],
                ["🐻", "Медведь"],
                ["🛰️", "Спутник"],
            ],
        },
        {
            title: "Флаги",
            options: [
                ["🇩🇪", "Германия"],
                ["🇳🇱", "Нидерланды"],
                ["🇫🇮", "Финляндия"],
                ["🇸🇪", "Швеция"],
                ["🇨🇭", "Швейцария"],
                ["🇫🇷", "Франция"],
                ["🇬🇧", "Великобритания"],
                ["🇺🇸", "США"],
                ["🇨🇦", "Канада"],
                ["🇯🇵", "Япония"],
                ["🇸🇬", "Сингапур"],
                ["🇹🇷", "Турция"],
            ],
        },
    ];
    const emojiOptions = $derived(
        emojiGroups.flatMap((group) => group.options.map(([value]) => value)),
    );
</script>

{#if flow}
    <Dialog
        title={flow.kind === "choose"
            ? "Выбрать сервер"
            : flow.kind === "add"
              ? "Добавить сервер"
              : flow.kind === "import"
                ? "Импорт профиля VPN"
                : flow.kind === "vps"
                  ? "Свой сервер"
                  : flow.kind === "edit"
                    ? "Изменить профиль"
                    : flow.kind === "connect"
                      ? status.vpn_enabled && server?.public_key !== status.active_server_key ? "Сменить сервер?" : "Подключить VPN?"
                      : flow.kind === "delete"
                        ? "Удалить сервер?"
                        : "Отключить VPN?"}
        onclose={dismiss}
        {busy}
    >
        {#if "publicKey" in flow && !server}
            <p class="dialog-intro" role="status">Этого профиля уже нет в списке серверов.</p>
            <button type="button" class="btn" onclick={close}>Закрыть окно</button>
        {:else if flow.kind === "choose"}
            {#if status.servers.length > 6 || query}
                <label class="search-input mb-3">
                    <Search class="icon" />
                    <input type="search" aria-label="Поиск серверов" placeholder="Имя, адрес, протокол" bind:value={query} />
                </label>
            {/if}
            {#each choices as item (item.public_key)}
                <button
                    class="choice-button"
                    class:chosen={item.public_key === status.active_server_key}
                    type="button"
                    disabled={busy || stale || !supported(status, item) ||
                        (item.public_key === status.active_server_key && status.vpn_enabled && status.tunnel_active)}
                    onclick={() =>
                        (flow = {
                             kind: "connect",
                             publicKey: item.public_key,
                             fromPicker: true,
                        })}
                    ><ServerMarker emoji={item.emoji} /><span
                        ><strong>{item.name}</strong><small
                            >{protocol(item)} · {supported(status, item) ? item.endpoint : "Недоступен на этом роутере"}</small
                        ></span
                    >{#if item.public_key === status.active_server_key}<Check
                            size={20}
                        />{/if}</button
                >
            {:else}
                <p class="dialog-intro">{query ? "Серверы не найдены." : "Нет настроенных серверов."}</p>
            {/each}
            <div class="form-actions">
                <a class="btn" href={path("/servers")} onclick={close}
                    >Все серверы</a
                ><button
                    class="btn primary"
                    type="button"
                    disabled={busy || stale}
                    onclick={() => (flow = { kind: "add" })}
                    >Добавить сервер</button
                >
            </div>
        {:else if flow.kind === "add"}
            <button
                class="choice-button"
                type="button"
                onclick={() => (flow = { kind: "import" })}
                ><Upload size={20} /><span
                    ><strong>Файл настроек VPN</strong><small
                        >Gofro Core (.json){#if !status.core_only} или WireGuard (.conf){/if}</small
                    ></span
                ></button
            >
            <button
                class="choice-button"
                type="button"
                onclick={() => (flow = { kind: "vps" })}
                ><ServerIcon size={20} /><span
                    ><strong>Свой сервер</strong><small
                        >Настройка Gofro Core{#if !status.core_only} или WireGuard{/if} через SSH</small
                    ></span
                ></button
            >
        {:else if flow.kind === "import"}
            <form onsubmit={importProfile}>
                <label class="field"
                    >Название<input
                        bind:value={name}
                        required
                        maxlength="120"
                        autocomplete="off"
                    /></label
                >
                <span class="file-field"
                    >Профиль клиента (.json{#if !status.core_only} или .conf{/if})<span class="file-upload"
                        ><input
                            id={fileId}
                            bind:this={fileInput}
                            type="file"
                            accept={status.core_only ? ".json,application/json" : ".json,.conf,application/json,text/plain"}
                            aria-label="Выберите профиль VPN"
                            onchange={readFile}
                        /><label class="btn file-upload-button" for={fileId}
                            ><Upload size={17} />Выбрать файл</label
                        ><span class="file-upload-name">{fileName}</span></span
                    ></span
                >
                {#if fileSelected}
                    <button class="text-link mb-3" type="button" disabled={busy} onclick={clearFile}>Убрать файл и вставить текст</button>
                {:else}
                    <label class="field"
                        >Или вставьте настройки<textarea
                            bind:value={profile}
                            maxlength="65536"
                            spellcheck="false"
                            autocomplete="off"
                            placeholder="Содержимое клиентского профиля"></textarea></label
                    >
                {/if}
                <p class="notice">
                    Профиль содержит закрытый ключ. Передавайте его только
                    своему роутеру по HTTPS.
                </p>
                <div class="form-actions">
                    <button class="btn primary" type="submit" disabled={busy || stale || (fileSelected && !profile)}
                        >Импортировать</button
                    >
                </div>
            </form>
        {:else if flow.kind === "vps"}
            <VpsSetup
                {app}
                coreOnly={status.core_only}
                {stale}
                bind:running={setupRunning}
                {onadded}
                onclose={close}
            />
        {:else if flow.kind === "edit" && server}
            <form onsubmit={saveEdit}>
                <label class="field"
                    >Название<input
                        bind:value={name}
                        required
                        maxlength="120"
                        autocomplete="off"
                    /></label
                >
                <label class="field">Значок сервера
                    <select bind:value={emoji}>
                        {#if server.emoji && !emojiOptions.includes(server.emoji)}
                            <option value={server.emoji}>{server.emoji} Текущий значок</option>
                        {/if}
                        {#each emojiGroups as group (group.title)}
                            <optgroup label={group.title}>
                                {#each group.options as [value, label] (value)}
                                    <option {value}>{value} {label}</option>
                                {/each}
                            </optgroup>
                        {/each}
                    </select>
                </label>
                {#if !server.managed && !server.core}<label class="field"
                        >Адрес и порт сервера<input
                            bind:value={endpoint}
                            placeholder="vpn.example.org:51820"
                            autocapitalize="off"
                            spellcheck="false"
                            required
                            maxlength="255"
                        /></label
                    ><label class="field"
                        >Публичный ключ WireGuard<input
                            bind:value={publicKey}
                            autocapitalize="off"
                            spellcheck="false"
                            required
                            maxlength="128"
                        /></label
                    >{/if}
                <dl class="key-values">
                    {#if server.managed || server.core}<div>
                        <dt>Адрес сервера</dt>
                        <dd class="mono">{server.endpoint}</dd>
                    </div>{/if}
                    <div>
                        <dt>Состояние</dt>
                        <dd>{serverState(status, server, stale, app.connected).label}</dd>
                    </div>
                </dl>
                {#if server.managed && !isActive("/server-management")}<a
                        class="text-link"
                        href={serverManagementPath(server.public_key)}
                        onclick={close}>Управление сервером</a
                    >{/if}
                {#if profileChanged}<p class="notice warning mt-3" role="alert">
                    Профиль изменился на роутере. Откройте его заново, чтобы увидеть актуальные данные.
                </p>{:else if lastInUse}<p class="notice mt-3">
                    Чтобы удалить последний сервер, сначала отключите VPN.
                </p>{:else if invalidFallback}<p class="notice mt-3">
                    Резервный профиль WireGuard недоступен. Сначала выберите другой сервер Gofro Core или отключите VPN.
                </p>{/if}
                <div class="form-actions">
                    <button
                        class="btn ghost danger"
                        type="button"
                        disabled={editBlocked || lastInUse || invalidFallback}
                        onclick={() =>
                            (flow = {
                                kind: "delete",
                                publicKey: server.public_key,
                            })}>Удалить</button
                    ><button class="btn primary" type="submit" disabled={editBlocked}
                        >Сохранить</button
                    >
                </div>
            </form>
        {:else if flow.kind === "connect" && server}
            {#if supported(status, server)}
                <p class="dialog-intro">Подключиться к серверу «{server.name}»? Интернет может ненадолго прерваться.</p>
            {:else}
                <p class="notice warning">На этом роутере доступен только Gofro Core.</p>
            {/if}
            <div class="form-actions">
                <button
                    class="btn ghost"
                    type="button"
                    disabled={busy}
                    onclick={dismiss}>Отмена</button
                ><button
                    class="btn primary"
                    type="button"
                    disabled={busy || stale || !supported(status, server)}
                    onclick={connect}>Подключить</button
                >
            </div>
        {:else if flow.kind === "disconnect"}
            <p class="dialog-intro">
                Трафик пойдёт без VPN. Правила сохранятся, а блокировки могут остаться активными.
            </p>
            <div class="form-actions">
                <button
                    class="btn ghost"
                    type="button"
                    disabled={busy}
                    onclick={close}>Отмена</button
                ><button
                    class="btn primary"
                    type="button"
                    disabled={busy || stale}
                    onclick={disconnect}>Отключить</button
                >
            </div>
        {:else if flow.kind === "delete" && server}
            <p class="dialog-intro">
                Профиль «{server.name}» будет удалён с роутера.
                {server.managed ? "Сам VPS продолжит работать." : ""}
            </p>
            {#if profileChanged}
                <p class="notice warning" role="alert">Профиль изменился на роутере. Перед удалением откройте его заново.</p>
            {:else if lastInUse}
                <p class="notice warning">Чтобы удалить последний сервер, сначала отключите VPN.</p>
            {:else if invalidFallback}
                <p class="notice warning">Сначала выберите другой сервер Gofro Core или отключите VPN.</p>
            {:else if fallback}
                <p class="notice" class:warning={status.vpn_enabled}>
                    {status.vpn_enabled
                        ? `VPN переключится на «${fallback.name}». Интернет может ненадолго прерваться.`
                        : `Для следующего подключения будет выбран сервер «${fallback.name}».`}
                </p>
            {/if}
            <div class="form-actions">
                <button
                    class="btn ghost"
                    type="button"
                    disabled={busy}
                    onclick={dismiss}>Отмена</button
                ><button
                    class="btn primary danger"
                    type="button"
                    disabled={editBlocked || lastInUse || invalidFallback}
                    onclick={remove}>Удалить</button
                >
            </div>
        {/if}
        {#if stale}
            <p class="notice warning mt-3" role="status">
                Состояние роутера не подтверждено.
                <button class="text-link" type="button" disabled={busy} onclick={app.refresh}>Обновить состояние</button>
            </p>
        {/if}
        {#if flow.kind !== "vps" && (error || app.actionError)}<p
                class="error"
                role="alert"
            >
                {error || app.actionError}
            </p>{/if}
    </Dialog>
{/if}
