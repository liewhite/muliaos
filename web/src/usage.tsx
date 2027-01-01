import { useState } from 'react'
import * as api from './api/client'
import { useFetched } from './feed'
import { percent, type Row, type Sum, summarize, tokens } from './report'
import { Alert, Missing } from './ui'

const PERIODS = [7, 30, 90]

export function Usage({ changes }: { changes: number }) {
  const [period, choose] = useState(7)
  const { value, error } = useFetched(`usage:${period}`, changes, () => api.usage(period))
  const report = value === null ? null : summarize(value)
  return (
    <main className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto flex max-w-3xl flex-col gap-4 px-4 py-5">
        <div className="flex flex-wrap items-center gap-2">
          <h1 className="mr-auto text-lg font-medium">用量</h1>
          <div role="radiogroup" aria-label="看多久" className="flex gap-1">
            {PERIODS.map((days) => (
              <button
                key={days}
                type="button"
                role="radio"
                aria-checked={days === period}
                onClick={() => choose(days)}
                className={`button button--sm ${days === period ? 'button--secondary' : 'button--ghost'}`}
              >
                近 {days} 天
              </button>
            ))}
          </div>
        </div>
        {value !== null && error !== null && <Alert>用量没有更新：{error}</Alert>}
        {report === null ? (
          <Missing error={error} />
        ) : report.total.requests === 0 ? (
          <p className="p-4 text-center text-sm text-muted">这段时间没有用过模型</p>
        ) : (
          <>
            <Card title={`合计 · 缓存命中 ${percent(report.total.cache_read, report.total.input)}%`}>
              <Numbers sum={report.total} />
            </Card>
            <Card title="按天，输入 token">
              <Days days={report.days} />
            </Card>
            <Card title="按 agent">
              <Rows rows={report.agents} />
            </Card>
            <Card title="按模型">
              <Rows rows={report.models} />
            </Card>
            <p className="text-xs text-muted">输入里已经包含缓存读和缓存写。中途停掉、断掉的请求不知道用了多少，没有算进来。</p>
          </>
        )}
      </div>
    </main>
  )
}

function Card({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="rounded-2xl bg-surface px-4 py-3 shadow-sm">
      <h2 className="mb-2 text-sm font-medium text-muted">{title}</h2>
      {children}
    </section>
  )
}

function Rows({ rows }: { rows: Row[] }) {
  return (
    <ul className="flex flex-col divide-y divide-separator">
      {rows.map(({ key, label, sum }) => (
        <li key={key} className="py-2.5 first:pt-0 last:pb-0">
          <div className="mb-1 text-sm font-medium break-words">{label}</div>
          <Numbers sum={sum} />
        </li>
      ))}
    </ul>
  )
}

function Numbers({ sum }: { sum: Sum }) {
  const all: [string, string][] = [
    ['输入', tokens(sum.input)],
    ['缓存读', tokens(sum.cache_read)],
    ['缓存写', tokens(sum.cache_write)],
    ['输出', tokens(sum.output)],
    ['请求', sum.requests.toLocaleString('zh-CN')],
  ]
  return (
    <dl className="grid grid-cols-3 gap-x-3 gap-y-2 sm:grid-cols-5">
      {all.map(([label, value]) => (
        <div key={label}>
          <dt className="text-xs text-muted">{label}</dt>
          <dd className="text-sm tabular-nums">{value}</dd>
        </div>
      ))}
    </dl>
  )
}

/** 一天一条，长短按最多的那天比。 */
function Days({ days }: { days: Row[] }) {
  const peak = Math.max(...days.map((d) => d.sum.input), 1)
  return (
    <ul className="flex flex-col gap-1">
      {days.map(({ key, label, sum }) => (
        <li
          key={key}
          title={`${label}：输入 ${tokens(sum.input)}（缓存读 ${tokens(sum.cache_read)}，缓存写 ${tokens(sum.cache_write)}），输出 ${tokens(sum.output)}，${sum.requests} 次请求`}
          className="flex items-center gap-2 text-xs tabular-nums hover:bg-surface-hover"
        >
          <span className="w-10 shrink-0 text-muted">{label.slice(5)}</span>
          <span className="h-3 min-w-0 flex-1">
            <span className="block h-full rounded-r bg-accent" style={{ width: `${(sum.input / peak) * 100}%` }} />
          </span>
          <span className="w-14 shrink-0 text-right">{sum.input === 0 ? '–' : tokens(sum.input)}</span>
        </li>
      ))}
    </ul>
  )
}
