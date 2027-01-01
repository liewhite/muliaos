import { type FormEvent, useState } from 'react'
import * as api from './api/client'
import type { Agent, AssignTo, IssueDetail, IssueEdit, NewIssue, Priority, Status, Who } from './api/types'
import { PRIORITY, STATUS } from './board'
import { Alert, Field, Select, useAction } from './ui'

const NOBODY = ''
const USER = 'user'

/** 新建（`before` 是 null）或编辑；编辑只交变了的，不会盖掉别人同时改的别的字段。 */
export function IssueForm({ agents, before, done, cancel }: { agents: Agent[]; before: IssueDetail | null; done: (id: number) => void; cancel: () => void }) {
  const [was] = useState(() => initial(before, agents))
  const [now, setNow] = useState(was)
  const { busy, error, run } = useAction()
  const set = (change: Partial<Draft>) => setNow({ ...now, ...change })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      if (before === null) {
        done((await api.createIssue(whole(now))).id)
        return
      }
      const [old, next] = [whole(was), whole(now)]
      const changed = Object.entries(next).filter(([key, value]) => JSON.stringify(value) !== JSON.stringify(old[key as keyof NewIssue]))
      if (changed.length > 0) await api.actOnIssue(before.issue.id, { kind: 'edit', ...(Object.fromEntries(changed) as IssueEdit) })
      done(before.issue.id)
    })
  }
  const owners = people(agents, before?.issue.owner)
  return (
    <div className="h-full overflow-y-auto">
      <form onSubmit={submit} className="mx-auto flex max-w-2xl flex-col gap-4 px-4 py-6">
        <h1 className="text-lg font-medium">{before === null ? '新建 issue' : `编辑 #${before.issue.id}`}</h1>
        <Field label="标题">
          <input value={now.title} onChange={(e) => set({ title: e.target.value })} className="input input--primary w-full" />
        </Field>
        <Field label="描述" hint="背景、做成什么样算完。可以用 Markdown">
          <textarea rows={8} value={now.description} onChange={(e) => set({ description: e.target.value })} className="textarea textarea--primary w-full" />
        </Field>
        <div className="grid gap-4 sm:grid-cols-2">
          <Field label="负责">
            <Select value={now.owner} options={before?.issue.owner === null ? [[NOBODY, '无'], ...owners] : owners} onChange={(owner) => set({ owner })} />
          </Field>
          <Field label="指派">
            <Select value={now.assignee} options={[[NOBODY, '不指派'], [USER, '用户'], ...people(agents, before?.issue.assignee)]} onChange={(assignee) => set({ assignee })} />
          </Field>
          <Field label="状态" hint="指派给 agent 的，进行中才会开始做">
            <Select value={now.status} options={Object.entries(STATUS) as [Status, string][]} onChange={(status) => set({ status })} />
          </Field>
          <Field label="优先级">
            <Select value={now.priority} options={Object.entries(PRIORITY) as [Priority, string][]} onChange={(priority) => set({ priority })} />
          </Field>
        </div>
        <Field label="上游" hint="写编号，如 #3 #5。它们都结束了才开始">
          <input value={now.upstream} onChange={(e) => set({ upstream: e.target.value })} className="input input--primary w-full" />
        </Field>
        {error !== null && <Alert>{error}</Alert>}
        <div className="flex justify-end gap-2">
          <button type="button" onClick={cancel} className="button button--ghost button--sm">
            取消
          </button>
          <button type="submit" disabled={busy || now.title.trim() === '' || (before === null && now.owner === NOBODY)} className="button button--primary button--sm">
            {before === null ? '新建' : '保存'}
          </button>
        </div>
      </form>
    </div>
  )
}

type Draft = Omit<NewIssue, 'assignee' | 'upstream'> & { assignee: string; upstream: string }

function initial(before: IssueDetail | null, agents: Agent[]): Draft {
  if (before === null) {
    const first = agents[0]?.id ?? NOBODY
    return { title: '', description: '', status: 'in_progress', priority: 'none', owner: first, assignee: first, upstream: '' }
  }
  const { title, status, priority, owner, assignee, upstream } = before.issue
  return {
    title,
    description: before.description,
    status,
    priority,
    owner: owner?.agent ?? NOBODY,
    assignee: assignee === null ? NOBODY : (assignee.agent ?? USER),
    upstream: upstream.map((id) => `#${id}`).join(' '),
  }
}

function whole(draft: Draft): NewIssue {
  return { ...draft, assignee: assign(draft.assignee), upstream: (draft.upstream.match(/\d+/g) ?? []).map(Number) }
}

function assign(to: string): AssignTo {
  if (to === NOBODY) return { kind: 'nobody' }
  return to === USER ? { kind: 'user' } : { kind: 'agent', id: to }
}

/** 没归档的，加上现在的那个（可能已经归档）。 */
function people(agents: Agent[], now: Who | null | undefined): [string, string][] {
  const all = agents.map((a): [string, string] => [a.id, a.name])
  const extra = now?.agent != null && !agents.some((a) => a.id === now.agent)
  return extra ? [...all, [now.agent as string, now.name]] : all
}
