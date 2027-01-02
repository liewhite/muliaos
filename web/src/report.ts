import type { UsageReport, UsageTotal } from './api/types'

export type Sum = Pick<UsageTotal, 'requests' | 'input' | 'output' | 'cache_read' | 'cache_write'>
export type Row = { key: string; label: string; sum: Sum }

const ZERO: Sum = { requests: 0, input: 0, output: 0, cache_read: 0, cache_write: 0 }

const add = (a: Sum, b: Sum): Sum => ({
  requests: a.requests + b.requests,
  input: a.input + b.input,
  output: a.output + b.output,
  cache_read: a.cache_read + b.cache_read,
  cache_write: a.cache_write + b.cache_write,
})

const sum = (all: Sum[]) => all.reduce(add, ZERO)

/** 用得多的在前。 */
function by(all: UsageTotal[], name: (t: UsageTotal) => [key: string, label: string]): Row[] {
  const rows = new Map<string, Row>()
  for (const total of all) {
    const [key, label] = name(total)
    rows.set(key, { key, label, sum: add(rows.get(key)?.sum ?? ZERO, total) })
  }
  return [...rows.values()].sort((a, b) => b.sum.input + b.sum.output - a.sum.input - a.sum.output)
}

/** 接口给的是每天、每个 agent、每个模型的，各种汇总都从它算。 */
export function summarize({ days }: UsageReport) {
  const all = days.flatMap((d) => d.totals)
  return {
    total: sum(all),
    agents: by(all, (t) => [t.agent.agent ?? '', t.agent.name]),
    models: by(all, (t) => [t.model, t.model]),
    days: days.map((d): Row => ({ key: d.day, label: d.day, sum: sum(d.totals) })),
  }
}

/** token 数按千/百万缩写：几十万的数字逐位读没有意义。 */
export function tokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1e6).toFixed(1)}M`
  if (n >= 10_000) return `${Math.round(n / 1000)}K`
  if (n >= 1000) return `${(n / 1000).toFixed(1)}K`
  return `${n}`
}

export const percent = (part: number, whole: number) => (whole === 0 ? 0 : Math.round((part / whole) * 100))
