<script lang="ts">
    import { onMount, untrack } from "svelte";
    import type {
        Chart as ChartInstance,
        ChartConfiguration,
        ChartDataset,
    } from "chart.js";
    import { formatRate } from "../format";
    import type { HistoryPoint } from "../domain/models";
    import { isDark } from "../stores/theme.svelte";
    import { timeMs } from "./traffic";

    let {
        history,
        label,
    }: {
        history: HistoryPoint[];
        label: string;
    } = $props();

    let canvas: HTMLCanvasElement;
    let chart: ChartInstance<"line"> | null = null;
    let ChartConstructor: typeof import("chart.js").Chart | null = null;
    let loadFailed = $state(false);
    let selectedTime = $state<number | null>(null);
    const position = $derived.by(() => {
        if (selectedTime === null) return history.length - 1;
        const index = history.findIndex(point => point.timestamp >= selectedTime!);
        return index < 0 ? history.length - 1 : index;
    });
    const reading = $derived(history[position]);
    const time = new Intl.DateTimeFormat("ru-RU", {
        hour: "2-digit",
        minute: "2-digit",
        second: "2-digit",
    });

    function colors() {
        const style = getComputedStyle(document.documentElement);
        return {
            foreground: style.getPropertyValue("--fg").trim(),
            muted: style.getPropertyValue("--muted").trim(),
            border: style.getPropertyValue("--border").trim(),
            surface: style.getPropertyValue("--surface").trim(),
            down: style.getPropertyValue("--down").trim(),
            up: style.getPropertyValue("--up").trim(),
        };
    }

    function datasets(
        points: HistoryPoint[],
    ): ChartDataset<"line">[] {
        const theme = colors();
        const common = {
            borderWidth: 2,
            pointRadius: points.length === 1 ? 3 : 0,
            pointHoverRadius: 4,
            pointHoverBorderColor: theme.surface,
            pointHoverBorderWidth: 1.5,
            pointHitRadius: 12,
            cubicInterpolationMode: "monotone" as const,
        };
        return [
            {
                ...common,
                label: "Скачивание",
                data: points.map(point => ({ x: timeMs(point.timestamp), y: point.rx_bps })),
                borderColor: theme.down,
                pointBackgroundColor: theme.down,
                backgroundColor: theme.down,
            },
            {
                ...common,
                label: "Отдача",
                data: points.map(point => ({ x: timeMs(point.timestamp), y: point.tx_bps })),
                borderColor: theme.up,
                pointBackgroundColor: theme.up,
                backgroundColor: theme.up,
            },
        ];
    }

    function config(points: HistoryPoint[]): ChartConfiguration<"line"> {
        const theme = colors();
        // Panel UI Line Chart (https://21st.dev/@panelui/components/panel-line-chart):
        // both input methods read the same time slice with an x-only crosshair.
        return {
            type: "line",
            plugins: [{
                id: "crosshair",
                beforeDatasetsDraw({ ctx, chartArea, tooltip }) {
                    const active = tooltip?.getActiveElements()[0];
                    if (!active) return;
                    const x = active.element.x;
                    ctx.save();
                    ctx.strokeStyle = theme.muted;
                    ctx.globalAlpha = 0.45;
                    ctx.beginPath();
                    ctx.moveTo(x, chartArea.top);
                    ctx.lineTo(x, chartArea.bottom);
                    ctx.stroke();
                    ctx.restore();
                },
            }],
            data: {
                datasets: datasets(points),
            },
            options: {
                responsive: true,
                maintainAspectRatio: false,
                animation: false,
                normalized: true,
                interaction: { mode: "index", axis: "x", intersect: false },
                layout: { padding: { top: 2, right: 2 } },
                plugins: {
                    legend: { display: false },
                    tooltip: {
                        backgroundColor: theme.surface,
                        borderColor: theme.border,
                        borderWidth: 1,
                        titleColor: theme.muted,
                        bodyColor: theme.foreground,
                        titleFont: { family: "Manrope, sans-serif", weight: 600 },
                        bodyFont: { family: "Manrope, sans-serif" },
                        usePointStyle: true,
                        boxWidth: 7,
                        boxHeight: 7,
                        boxPadding: 5,
                        bodySpacing: 7,
                        titleMarginBottom: 8,
                        caretSize: 0,
                        caretPadding: 12,
                        padding: 12,
                        callbacks: {
                            title: items => items[0]?.parsed.x == null ? "" : time.format(items[0].parsed.x),
                            label: (item) => {
                                const value = item.parsed.y;
                                return `${item.dataset.label}: ${value === null ? "нет данных" : formatRate(value)}`;
                            },
                        },
                    },
                },
                scales: {
                    x: {
                        type: "linear",
                        display: points.length > 1,
                        bounds: "data",
                        grid: { display: false },
                        border: { display: false },
                        afterBuildTicks(scale) {
                            // Wall-clock timestamps don't normally start on a round tick.
                            // Space labels across the visible span rather than rounding
                            // them to neighbouring seconds that collide on small screens.
                            const divisions = Math.min(6, Math.max(1, Math.floor(scale.width / 80)));
                            const span = scale.max - scale.min;
                            if (span < 1000) return;
                            const count = Math.min(divisions, Math.floor(span / 1000));
                            scale.ticks = Array.from({ length: count + 1 }, (_, i) => ({
                                value: scale.min + (i / count) * span,
                            }));
                        },
                        ticks: {
                            color: theme.muted,
                            autoSkip: false,
                            padding: 8,
                            callback: value => time.format(Number(value)),
                            maxRotation: 0,
                            font: {
                                family: "Manrope, sans-serif",
                                size: 11,
                            },
                        },
                    },
                    y: {
                        beginAtZero: true,
                        grid: { color: theme.border, drawTicks: false },
                        border: { display: false, dash: [4, 4] },
                        ticks: {
                            color: theme.muted,
                            maxTicksLimit: 5,
                            precision: 0,
                            padding: 8,
                            callback: (value) =>
                                value === 0 ? "0" : formatRate(Number(value)),
                            font: {
                                family: "Manrope, sans-serif",
                                size: 11,
                            },
                        },
                    },
                },
            },
        };
    }

    function createChart() {
        if (!ChartConstructor) return;
        chart?.destroy();
        chart = new ChartConstructor(canvas, config(history));
        if (selectedTime !== null) focusPoint(position);
    }

    function focusPoint(index: number) {
        if (!chart) return;
        const active = index < 0 ? [] : chart.data.datasets.map((_, datasetIndex) => ({ datasetIndex, index }));
        chart.setActiveElements(active);
        chart.tooltip?.setActiveElements(active, { x: 0, y: 0 });
        chart.update("none");
    }

    function clearFocus() {
        selectedTime = null;
        focusPoint(-1);
    }

    function inspect(index: number) {
        selectedTime = history[index]?.timestamp ?? null;
        focusPoint(index);
    }

    onMount(() => {
        let mounted = true;

        void import("chart.js")
            .then((module) => {
                if (!mounted) return;
                const {
                    Chart,
                    LinearScale,
                    LineController,
                    LineElement,
                    PointElement,
                    Tooltip,
                } = module;
                Chart.register(
                    LinearScale,
                    LineController,
                    LineElement,
                    PointElement,
                    Tooltip,
                );
                ChartConstructor = Chart;
                createChart();
            })
            .catch(() => {
                if (mounted) loadFailed = true;
            });

        return () => {
            mounted = false;
            chart?.destroy();
            chart = null;
        };
    });

    $effect(() => {
        isDark();
        untrack(createChart);
    });

    $effect(() => {
        const points = history;
        if (!chart) return;
        if (chart.options.scales?.x) chart.options.scales.x.display = points.length > 1;
        chart.data.datasets = datasets(points);
        chart.update("none");
        untrack(() => {
            if (selectedTime !== null) focusPoint(position);
        });
    });
</script>

<div class="chart-wrap" class:no-points={!history.length}>
    <canvas
        bind:this={canvas}
        aria-label={label}>{label}</canvas
    >
    {#if reading && !loadFailed}
        <input
            type="range" class="sr-only" aria-label="Замеры трафика по времени"
            min="0" max={history.length - 1} value={position}
            aria-valuetext={`${time.format(timeMs(reading.timestamp))}. Скачивание ${formatRate(reading.rx_bps)}, отдача ${formatRate(reading.tx_bps)}`}
            onfocus={() => inspect(position)} onblur={clearFocus}
            oninput={event => inspect(event.currentTarget.valueAsNumber)}
            onkeydown={event => { if (event.key === "Escape") clearFocus(); }}
        />
    {/if}
    {#if loadFailed || history.length === 0}
        <div
            class="absolute inset-x-1 bottom-6 top-3 grid place-items-center rounded-lg border border-dashed border-(--border) px-4 text-center text-xs text-(--muted)"
        >
            {loadFailed
                ? "Обновите страницу для загрузки графика"
                : "График появится после первых замеров"}
        </div>
    {/if}
</div>
