import { expect, test } from 'vitest'
import type { UsageTotal } from './api/types'
import { percent, summarize, tokens } from './report'

const used = (agent: string, model: string, input: number): UsageTotal => ({
  agent: { agent, name: `${agent}名` },
  model,
  requests: 1,
  input,
  output: 1,
  cache_read: input / 2,
  cache_write: 0,
})

test('按 agent、模型、天各自汇总，用得多的在前', () => {
  const { total, agents, models, days } = summarize({
    days: [
      { day: '2026-01-01', totals: [] },
      { day: '2026-01-02', totals: [used('甲', 'x', 10), used('乙', 'x', 100), used('甲', 'y', 20)] },
    ],
  })
  expect(total).toEqual({ requests: 3, input: 130, output: 3, cache_read: 65, cache_write: 0 })
  expect(agents.map((r) => [r.label, r.sum.input])).toEqual([['乙名', 100], ['甲名', 30]])
  expect(models.map((r) => [r.key, r.sum.requests])).toEqual([['x', 2], ['y', 1]])
  expect(days.map((r) => r.sum.input)).toEqual([0, 130])
})

test('数字写得短', () => {
  expect([0, 9999, 10_000, 1_234_567, 99_994_999, 123_456_789].map(tokens)).toEqual(['0', '9,999', '1.0万', '123.5万', '9999万', '1.2亿'])
  expect([percent(1, 3), percent(0, 0)]).toEqual([33, 0])
})
