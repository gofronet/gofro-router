<script lang="ts">
  import ChevronDown from "lucide-svelte/icons/chevron-down";
  import { getAppContext } from "../app-context";
  import { formatBytes, formatRate } from "../format";
  import Chart from "./chart.svelte";
  import { recentHistory } from "./traffic";

  const app = getAppContext();
  const status = $derived(app.status);
  const stale = $derived(Boolean(app.pollError || app.statusUncertain));
  let minutes = $state(5);
  const history = $derived(recentHistory(status.history, minutes));
  const rates = $derived([
    { key: "rx", label: "Скачивание", total: "Получено", value: formatRate(status.stats.rx_bps), bytes: status.peer?.rx_bytes },
    { key: "tx", label: "Отдача", total: "Передано", value: formatRate(status.stats.tx_bps), bytes: status.peer?.tx_bytes },
  ]);
</script>

<!-- Header, value/caption pairs and trailing range picker from Panel UI's Line Chart. -->
<section class="traffic" aria-label="Трафик VPN">
  <div class="traffic-header">
    {#each rates as rate (rate.key)}
      {@const [value, unit] = rate.value.split(" ")}
      <div class="speed" class:upload={rate.key === "tx"}>
        <h2><span class="dot"></span>{rate.label}</h2>
        <strong>{#if stale}—{:else}{value} <small>{unit}</small>{/if}</strong>
        {#if rate.bytes != null}<p>{rate.total} {formatBytes(rate.bytes)}</p>{/if}
      </div>
    {/each}
    <label class="period">
      <select aria-label="Период графика" bind:value={minutes}>
        <option value={1}>1 минута</option>
        <option value={5}>5 минут</option>
        <option value={0}>Вся история</option>
      </select>
      <ChevronDown class="icon" />
    </label>
  </div>
  <Chart {history} label="Трафик VPN: скачивание и отдача" />
</section>
