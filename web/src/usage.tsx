import { type ReactNode, useState } from 'react'
import * as api from './api/client'
import { useFetched } from './feed'
import { percent, type Row, type Sum, summarize } from './report'
import { Page } from './shell'
import { Alert, Card, EmptyHint, Missing, Segmented } from './ui'

type Period = '7' | '30' | '90'

export function Usage({ changes }: { changes: number }) {
  const [period, choose] = useState<Period>('7')
  const { value, error } = useFetched(`usage:${period}`, changes, () => api.usage(Number(period)))
  const report = value === null ? null : summarize(value)
  return (
    <Page title="用量">
      <div>
        <Segmented<Period>
          label="统计区间"
          value={period}
          onChange={choose}
          options={[
            ['7', '近 7 天'],
            ['30', '近 30 天'],
            ['90', '近 90 天'],
          ]}
        />
      </div>
      {value !== null && error !== null && <Alert title="重新加载失败，显示的是之前的内容">{error}</Alert>}
      {report === null ? (
        <Missing error={error} />
      ) : (
        <div className="flex flex-col gap-3">
          <Card className="p-0">
            <Line label="合计" sum={report.total} />
            <div className="border-t border-separator px-4 py-2 text-xs text-muted">
              输入 token 已包含缓存读写；这段时间缓存命中 {percent(report.total.cache_read, report.total.input)}%。中途停掉、断掉的请求不知道用了多少，没有算进来。
            </div>
          </Card>
          <Titled title="按 agent">
            <Rows rows={report.agents} />
          </Titled>
          <Titled title="按模型">
            <Rows rows={report.models} />
          </Titled>
          <Titled title="按天（输入 token，深色部分为缓存命中）">
            <Days days={report.days} />
          </Titled>
        </div>
      )}
    </Page>
  )
}

/** token 数按千/百万缩写：几十万的数字逐位读没有意义。 */
function short(n: number): string {
  if (n >= 1_000_000) return `${(n / 1e6).toFixed(1)}M`
  if (n >= 10_000) return `${Math.round(n / 1000)}K`
  if (n >= 1000) return `${(n / 1000).toFixed(1)}K`
  return `${n}`
}

function Titled({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Card className="p-0">
      <div className="border-b border-separator px-4 py-2 text-sm font-medium text-muted">{title}</div>
      {children}
    </Card>
  )
}

function Stat({ label, value }: { label: string; value: number }) {
  return (
    <div className="flex flex-col">
      <span className="text-[11px] text-muted">{label}</span>
      <span className="font-mono text-sm tabular-nums">{short(value)}</span>
    </div>
  )
}

function Line({ label, sum }: { label: string; sum: Sum }) {
  return (
    <div className="flex flex-col gap-1.5 px-4 py-3">
      <div className="flex items-baseline justify-between gap-2">
        <span className="min-w-0 truncate font-medium">{label}</span>
        <span className="shrink-0 text-xs text-muted">{sum.requests} 次请求</span>
      </div>
      <div className="grid grid-cols-4 gap-2">
        <Stat label="输入" value={sum.input} />
        <Stat label="输出" value={sum.output} />
        <Stat label="缓存读" value={sum.cache_read} />
        <Stat label="缓存写" value={sum.cache_write} />
      </div>
    </div>
  )
}

function Rows({ rows }: { rows: Row[] }) {
  if (rows.length === 0) return <EmptyHint>这段时间没有用量</EmptyHint>
  return (
    <div className="flex flex-col divide-y divide-separator">
      {rows.map(({ key, label, sum }) => (
        <Line key={key} label={label === '' ? '未知' : label} sum={sum} />
      ))}
    </div>
  )
}

/** 按天的输入 token 条形图：条长按这段时间里的最大值归一，深色部分为缓存命中。 */
function Days({ days }: { days: Row[] }) {
  if (days.length === 0) return <EmptyHint>这段时间没有用量</EmptyHint>
  const peak = Math.max(...days.map((d) => d.sum.input), 1)
  return (
    <div className="flex flex-col gap-2 px-4 py-3">
      {days.map(({ key, label, sum }) => (
        <div key={key} className="flex items-center gap-2" title={`${label}：输入 ${short(sum.input)}，输出 ${short(sum.output)}，${sum.requests} 次请求`}>
          <span className="w-12 shrink-0 font-mono text-[11px] text-muted tabular-nums">{label.slice(5)}</span>
          <div className="h-4 min-w-0 flex-1 overflow-hidden rounded bg-surface-secondary">
            <div className="h-full bg-accent-soft" style={{ width: `${(sum.input / peak) * 100}%` }}>
              <div className="h-full bg-accent" style={{ width: `${percent(sum.cache_read, sum.input)}%` }} />
            </div>
          </div>
          <span className="w-12 shrink-0 text-right font-mono text-[11px] tabular-nums">{short(sum.input)}</span>
        </div>
      ))}
    </div>
  )
}
