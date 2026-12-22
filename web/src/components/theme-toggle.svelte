<script lang="ts">
  import Moon from "lucide-svelte/icons/moon";
  import Sun from "lucide-svelte/icons/sun";
  import { isDark, setTheme } from "../stores/theme.svelte";

  let { sidebar = false }: { sidebar?: boolean } = $props();
  const dark = $derived(isDark());
  const label = $derived(dark ? "Светлая тема" : "Тёмная тема");
</script>

<button class={sidebar ? "nav-link" : "icon-btn"} type="button" aria-label={label} title={label} onclick={() => setTheme(dark ? "light" : "dark")}>
  {#if dark}<Sun class="icon" />{:else}<Moon class="icon" />{/if}
  {#if sidebar}<span>{label}</span>{/if}
</button>
