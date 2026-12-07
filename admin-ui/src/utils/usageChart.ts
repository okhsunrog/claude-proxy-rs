import type { TimeseriesPoint } from '../client'

export type Period = '24h' | '7d' | '30d'
export type Metric = 'cost' | 'tokens'
export const periods = [
  { label: '24h', value: '24h' },
  { label: '7d', value: '7d' },
  { label: '30d', value: '30d' },
] as const
export const categoryColors = [
  '#22c55e',
  '#3b82f6',
  '#f59e0b',
  '#ef4444',
  '#8b5cf6',
  '#ec4899',
  '#06b6d4',
  '#f97316',
]

const tokenSeries = [
  ['inputTokens', 'Input', '#3b82f6'],
  ['outputTokens', 'Output', '#22c55e'],
  ['cacheReadTokens', 'Cache Read', '#f59e0b'],
  ['cacheWriteTokens', 'Cache Write', '#8b5cf6'],
] as const

export function usageChartData(points: TimeseriesPoint[], period: Period, metric: Metric) {
  const fmt = new Intl.DateTimeFormat(
    undefined,
    period === '24h' ? { hour: '2-digit', minute: '2-digit' } : { month: 'short', day: 'numeric' },
  )
  const labels = points.map((p) => fmt.format(p.timestamp))
  const datasets =
    metric === 'cost'
      ? [
          {
            label: 'Cost ($)',
            data: points.map((p) => p.costMicrodollars / 1_000_000),
            borderColor: '#22c55e',
            backgroundColor: 'rgba(34, 197, 94, 0.15)',
            fill: true,
          },
        ]
      : tokenSeries.map(([field, label, color]) => ({
          label,
          data: points.map((p) => p[field]),
          borderColor: color,
          backgroundColor: `${color}1a`,
          fill: true,
        }))
  return { labels, datasets }
}
