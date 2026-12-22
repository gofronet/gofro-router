<script lang="ts" generics="Row">
  import type { Snippet } from "svelte";
  import ArrowDown from "lucide-svelte/icons/arrow-down";
  import ArrowDownUp from "lucide-svelte/icons/arrow-down-up";
  import ArrowUp from "lucide-svelte/icons/arrow-up";
  import ChevronsUpDown from "lucide-svelte/icons/chevrons-up-down";
  import ChevronLeft from "lucide-svelte/icons/chevron-left";
  import ChevronRight from "lucide-svelte/icons/chevron-right";
  import Search from "lucide-svelte/icons/search";
  import { untrack } from "svelte";
  import { nextSort, pageOf, tableRows, type Column, type Sort } from "./data-table";

  let {
    rows, columns, caption, placeholder, searchLabel, search, keyOf, row, empty, filters,
    query = $bindable(""), initialSort = null, pageSize = 20, filterKey = "",
  }: {
    rows: Row[];
    columns: Column<Row>[];
    caption: string;
    placeholder: string;
    searchLabel: string;
    search: (item: Row) => string;
    keyOf: (item: Row) => string;
    row: Snippet<[Row]>;
    empty: Snippet;
    filters?: Snippet;
    query?: string;
    initialSort?: Sort | null;
    pageSize?: number;
    filterKey?: string;
  } = $props();

  let sort = $state<Sort | null>(untrack(() => initialSort));
  let request = $state(1);
  const sorted = $derived(tableRows(rows, columns, search, query, sort));
  const slice = $derived(pageOf(sorted, request, pageSize));
  let table = $state<HTMLTableElement>();

  $effect.pre(() => {
    // Reset on a new search or filter, never on a background poll.
    void query;
    void filterKey;
    request = 1;
  });

  function changePage(page: number) {
    request = page;
    table?.focus({ preventScroll: true });
    table?.scrollIntoView({ block: "start" });
  }

  function sortBy(value: string) {
    const [index, order] = value.split(":");
    sort = value ? { column: Number(index), direction: order === "ascending" ? "ascending" : "descending" } : null;
    request = 1;
  }
</script>

<div class="table-toolbar">
  <div class="table-search">
    <label class="search-input">
      <Search class="icon" />
      <input type="search" aria-label={searchLabel} {placeholder} bind:value={query} />
    </label>
    <label class="compact-sort">
      <ArrowDownUp size={16} />
      <select aria-label="Сортировка" value={sort ? `${sort.column}:${sort.direction}` : ""} onchange={event => sortBy(event.currentTarget.value)}>
        <option value="">Исходный порядок</option>
        {#each columns as column, index (column.label)}
          {#if column.value}
            <option value={`${index}:ascending`}>{column.label} ↑</option>
            <option value={`${index}:descending`}>{column.label} ↓</option>
          {/if}
        {/each}
      </select>
    </label>
  </div>
  {@render filters?.()}
</div>
{#if sorted.length}
  <table bind:this={table} tabindex="-1" aria-label={caption}>
    <thead>
      <tr>
        {#each columns as column, index (column.label)}
          {@const direction = sort?.column === index ? sort.direction : undefined}
          <th scope="col" aria-label={column.label} aria-sort={direction} class:end={column.end}>
            {#if column.value}
              <button type="button" class:sorted={direction} onclick={() => { sort = nextSort(sort, index); request = 1; }}>
                {column.label}
                {#if direction === "ascending"}<ArrowUp size={13} />
                {:else if direction === "descending"}<ArrowDown size={13} />
                {:else}<ChevronsUpDown size={13} />{/if}
              </button>
            {:else}
              {column.label}
            {/if}
          </th>
        {/each}
      </tr>
    </thead>
    <tbody>
      {#each slice.items as item (keyOf(item))}
        {@render row(item)}
      {/each}
    </tbody>
  </table>
  {#if slice.pages > 1}
    <div class="pagination">
      <span role="status">{slice.start + 1}–{slice.start + slice.items.length} из {sorted.length}</span>
      <button class="icon-btn" type="button" aria-label="Предыдущая страница" disabled={slice.page === 1}
        onclick={() => changePage(slice.page - 1)}><ChevronLeft size={16} /></button>
      <span>{slice.page} / {slice.pages}</span>
      <button class="icon-btn" type="button" aria-label="Следующая страница" disabled={slice.page >= slice.pages}
        onclick={() => changePage(slice.page + 1)}><ChevronRight size={16} /></button>
    </div>
  {/if}
{:else}
  {@render empty()}
{/if}

<style>
  .table-toolbar, .pagination { display: flex; align-items: center; gap: 12px; }
  .table-toolbar { justify-content: space-between; margin-block: 0 16px; }
  .table-search { display: flex; gap: 8px; flex: 1; min-width: 0; max-width: 360px; }
  .search-input { flex: 1; }
  .compact-sort { display: none; position: relative; }
  .compact-sort select { width: 42px; height: 100%; color: transparent; appearance: none; }
  .compact-sort option { color: var(--fg); background: var(--surface); }
  .compact-sort :global(svg) { position: absolute; pointer-events: none; }
  table { width: 100%; text-align: left; font-size: 13px; border-collapse: collapse; scroll-margin-block: 12px; }
  th { height: 40px; font-size: 12px; color: var(--muted); font-weight: 500; white-space: nowrap; }
  th button { display: inline-flex; align-items: center; gap: 5px; min-height: 36px; border-radius: 3px; }
  th button:hover, th .sorted { color: var(--fg); }
  th.end { text-align: right; }
  th, tbody :global(td) { padding-inline: 10px; }
  th:first-child, tbody :global(td:first-child) { padding-left: 0; }
  th:last-child, tbody :global(td:last-child) { padding-right: 0; }
  tbody :global(tr) { border-top: 1px solid var(--line); }
  tbody :global(tr:first-child) { border-color: var(--border); }
  tbody :global(td) { vertical-align: middle; padding-block: 12px; overflow-wrap: anywhere; }
  .pagination { margin-top: 8px; border-top: 1px solid var(--border); padding-top: 10px; color: var(--muted); font-size: 12px; }
  .pagination span:first-child { margin-right: auto; }
  @container workspace (max-width: 790px) {
    th, tbody :global(td) { padding-inline: 6px; }
  }
  @container workspace (width < 600px) {
    table, tbody { display: block; }
    thead { position: absolute; width: 1px; height: 1px; clip-path: inset(50%); overflow: hidden; }
    thead button { visibility: hidden; }
    .compact-sort { display: grid; place-items: center; }
    tbody :global(td) { padding: 0; }
    .table-toolbar { display: grid; grid-template-columns: minmax(0, 1fr); margin-bottom: 18px; }
    .table-search { max-width: none; }
  }
</style>
