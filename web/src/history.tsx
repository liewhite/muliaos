import { useState } from 'react'
import * as api from './api/client'
import type { HistoryEntry, Importance, Who } from './api/types'
import { useFetched } from './feed'
import { Markdown } from './markdown'
import { useSettled } from './search'
import { Page } from './shell'
import { Alert, Chip, EmptyHint, Missing, SearchBox, Select } from './ui'

const MORE = 50
const IMPORTANCE: [Importance, string][] = [
  ['routine', '不论轻重'],
  ['notable', '值得注意以上'],
  ['major', '只看重大'],
]

/** 工作历史，可搜可筛。`agent`：只看它的；没有就看全部，可以选。 */
export function History({ agent = null, changes }: { agent?: string | null; changes: number }) {
  const [text, setText] = useState('')
  const [chosen, choose] = useState('')
  const [importance, setImportance] = useState<Importance>('routine')
  const [limit, setLimit] = useState(MORE)
  const q = useSettled(text.trim())
  const filter = { q, agent: agent ?? chosen, importance, limit }
  const { value, error } = useFetched(`history:${JSON.stringify(filter)}`, changes, () => api.history(filter))
  const [last, setLast] = useState(value)
  // 换了筛选、还没取到时先留着旧的，免得闪一下
  if (value !== null && value !== last) setLast(value)
  const shown = value ?? last
  const reset = <T,>(set: (value: T) => void) => (value: T) => {
    set(value)
    setLimit(MORE)
  }
  if (shown === null) return <Missing error={error} />
  const agents = [['', '全部 agent'], ...shown.agents.map((a: Who) => [a.agent ?? '', a.name])] as [string, string][]
  return (
    <div className="flex flex-col gap-4">
      <div className={`grid gap-2 ${agent === null ? 'grid-cols-2 sm:grid-cols-[2fr_1fr_1fr]' : 'sm:grid-cols-[2fr_1fr]'}`}>
        <div className={agent === null ? 'col-span-2 sm:col-span-1' : ''}>
          <SearchBox label="搜索历史" placeholder="搜标题、摘要、引用" value={text} onChange={(v) => reset(setText)(v)} />
        </div>
        {agent === null && <Select value={chosen} options={agents} onChange={reset(choose)} />}
        <Select value={importance} options={IMPORTANCE} onChange={reset(setImportance)} />
      </div>
      {error !== null && <Alert>历史没有更新：{error}</Alert>}
      <ul className={`flex flex-col gap-3 ${value === null ? 'opacity-60' : ''}`}>
        {shown.entries.map((entry) => (
          <li key={entry.id}>
            <Entry entry={entry} named={agent === null} />
          </li>
        ))}
      </ul>
      {shown.entries.length === 0 && (
        <EmptyHint>{q === '' && importance === 'routine' ? '还没有记过。agent 做完事会自己记在这里' : '没有找到'}</EmptyHint>
      )}
      {shown.more && (
        <button type="button" onClick={() => setLimit(limit + MORE)} className="button button--secondary button--md self-center">
          再多看一些
        </button>
      )}
    </div>
  )
}

function Entry({ entry, named }: { entry: HistoryEntry; named: boolean }) {
  const { agent, day, title, summary, refs, importance } = entry
  return (
    <article className="card card--default gap-1">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted">
        <span className="tabular-nums">{day}</span>
        {named && <Chip tone="accent">{agent.name}</Chip>}
        {importance === 'notable' && <Chip tone="warning">值得注意</Chip>}
        {importance === 'major' && <Chip tone="danger">重大</Chip>}
      </div>
      <h2 className="font-medium break-words">{title}</h2>
      <Markdown text={summary} />
      {refs.length > 0 && <Markdown text={refs.join('、')} />}
    </article>
  )
}

export function HistoryPage({ changes }: { changes: number }) {
  return (
    <Page title="工作历史">
      <p className="text-sm text-muted">agent 做完事自己记的，一件一条，记下后不能改。</p>
      <History changes={changes} />
    </Page>
  )
}
