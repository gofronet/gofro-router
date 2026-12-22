<script lang="ts">
    import Server from "lucide-svelte/icons/server";
    let { emoji }: { emoji?: string } = $props();
</script>

<span class="country-code" aria-hidden="true">
    {#if emoji}{emoji}{:else}<Server class="icon" />{/if}
</span>
