<script lang="ts">
    import { onMount, tick } from "svelte";
    import X from "lucide-svelte/icons/x";
    import LoaderCircle from "lucide-svelte/icons/loader-circle";
    import type { Snippet } from "svelte";

    let {
        title,
        onclose,
        busy = false,
        children,
    }: {
        title: string;
        onclose: () => void;
        busy?: boolean;
        children: Snippet;
    } = $props();
    const titleId = $props.id();
    let dialog = $state<HTMLDialogElement>();
    let restoreFocus: Element | null = null;
    let previousTitle: string | undefined;

    function close() {
        if (!busy) onclose();
    }
    function cancel(event: Event) {
        // The parent can return to an earlier step in the same open dialog.
        event.preventDefault();
        close();
    }
    function backdrop(event: MouseEvent) {
        if (event.target !== dialog || !dialog) return;
        const { left, right, top, bottom } = dialog.getBoundingClientRect();
        if (
            event.clientX < left ||
            event.clientX > right ||
            event.clientY < top ||
            event.clientY > bottom
        )
            close();
    }

    function focusContent() {
        if (!dialog?.open) return;
        dialog.scrollTop = 0;
        const first = dialog.querySelector<HTMLElement>(
            '.dialog-body :is(input:not([type="hidden"]):not([type="file"]), textarea, select, button, a[href]):not(:disabled)',
        );
        first?.focus({ preventScroll: true });
    }

    onMount(() => {
        restoreFocus = document.activeElement;
        dialog?.showModal();
        void tick().then(focusContent);
        return () => {
            if (dialog?.open) dialog.close();
            if (restoreFocus instanceof HTMLElement && restoreFocus.isConnected)
                restoreFocus.focus({ preventScroll: true });
        };
    });

    $effect(() => {
        const changed = previousTitle !== undefined && title !== previousTitle;
        previousTitle = title;
        if (changed) void tick().then(focusContent);
    });
</script>

<dialog
    bind:this={dialog}
    aria-labelledby={titleId}
    oncancel={cancel}
    onclick={backdrop}
>
    <div class="dialog-head">
        <h2 id={titleId}>{title}</h2>
        <button
            class="icon-btn"
            type="button"
            aria-label={busy ? "Выполняем операцию" : "Закрыть"}
            disabled={busy}
            onclick={close}
        >
            {#if busy}<LoaderCircle class="icon motion-safe:animate-spin" />
            {:else}<X class="icon" />{/if}
        </button>
    </div>
    <div class="dialog-body">{@render children()}</div>
</dialog>
