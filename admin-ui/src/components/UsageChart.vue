<script setup lang="ts">
import { computed } from 'vue'
import { Line } from 'vue-chartjs'
import {
  Chart,
  LineElement,
  PointElement,
  LinearScale,
  CategoryScale,
  Filler,
  Tooltip,
  Legend,
  type ChartOptions,
} from 'chart.js'
import type { TimeseriesPoint } from '../client'
import { usageChartData, type Period, type Metric } from '../utils/usageChart'
import { formatTokenCount } from '../utils/format'

Chart.register(LineElement, PointElement, LinearScale, CategoryScale, Filler, Tooltip, Legend)
const props = defineProps<{ points: TimeseriesPoint[]; period: Period; metric: Metric }>()
const data = computed(() => usageChartData(props.points, props.period, props.metric))
const options = computed<ChartOptions<'line'>>(() => {
  const tokens = props.metric === 'tokens'
  const dark = document.documentElement.classList.contains('dark')
  const color = dark ? '#9ca3af' : '#6b7280'
  const grid = { color: dark ? 'rgba(108,119,140,0.25)' : 'rgba(200,200,210,0.3)' }
  const format = tokens
    ? formatTokenCount
    : (n: number) => `$${n.toFixed(n >= 1 ? 2 : n >= 0.01 ? 3 : 4)}`
  return {
    responsive: true,
    maintainAspectRatio: false,
    interaction: { intersect: false, mode: 'index' },
    plugins: {
      legend: { display: tokens, labels: { color, usePointStyle: true, pointStyle: 'circle' } },
      tooltip: {
        callbacks: {
          label: (ctx) => `${tokens ? `${ctx.dataset.label}: ` : ''}${format(ctx.parsed.y ?? 0)}`,
        },
      },
    },
    scales: {
      x: { grid, ticks: { color, maxTicksLimit: 6 } },
      y: { grid, ticks: { color, maxTicksLimit: 4, callback: (v) => format(Number(v)) } },
    },
    elements: { point: { radius: 0, hoverRadius: 4 }, line: { tension: 0.3 } },
  }
})
</script>
<template><Line :data="data" :options="options" /></template>
