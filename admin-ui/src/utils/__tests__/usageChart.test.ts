import { expect, test } from 'vite-plus/test'
import { usageChartData } from '../usageChart'

const points = [
  {
    timestamp: 0,
    costMicrodollars: 12500,
    inputTokens: 1,
    outputTokens: 2,
    cacheReadTokens: 3,
    cacheWriteTokens: 4,
    requestCount: 1,
  },
]

test('cost series uses recorded microdollars in dollars', () => {
  expect(usageChartData(points, '24h', 'cost').datasets[0]?.data).toEqual([0.0125])
})
test('both dashboards get all four token series, including cache writes', () => {
  expect(usageChartData(points, '7d', 'tokens').datasets.map((s) => [s.label, s.data])).toEqual([
    ['Input', [1]],
    ['Output', [2]],
    ['Cache Read', [3]],
    ['Cache Write', [4]],
  ])
})
