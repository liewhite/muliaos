import { useState } from 'react'
import * as api from './api/client'
import type { Agent, Say } from './api/types'
import { ModelPicker } from './model-picker'
import { go } from './route'
import { Avatar, Composer, Link } from './ui'

const LAST = 'muliao.agent'

export function New({ agents, agent: asked }: { agents: Agent[]; agent?: string | undefined }) {
  const [chosen, choose] = useState<string | null>(asked ?? null)
  const [last] = useState(() => localStorage.getItem(LAST))
  const [model, setModel] = useState('')
  // 自己选的，默认的，上次用的，第一个
  const agent = agents.find((a) => a.id === chosen) ?? agents.find((a) => a.default) ?? agents.find((a) => a.id === last) ?? agents[0]
  const start = async (say: Say) => {
    if (agent === undefined) return
    const { id } = await api.create({ agent: agent.id, ...say, ...(model !== '' && { model }) })
    localStorage.setItem(LAST, agent.id)
    go({ page: 'session', id }, 'replace')
  }
  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto flex max-w-2xl flex-col gap-4 px-4 py-6">
        <div className="flex items-center gap-2">
          <Link to={{ page: 'home' }} className="button button--ghost button--sm md:hidden">
            ‹ 返回
          </Link>
          <h1 className="text-lg font-medium">新会话</h1>
        </div>
        {agent === undefined ? (
          <p className="text-sm text-muted">
            还没有 agent。
            <Link to={{ page: 'manage', at: { kind: 'newAgent' } }} className="underline">
              建一个
            </Link>
          </p>
        ) : (
          <>
            <div role="radiogroup" aria-label="交给谁" className="grid gap-2 sm:grid-cols-2">
              {agents.map((a) => (
                <button
                  key={a.id}
                  type="button"
                  role="radio"
                  aria-checked={a === agent}
                  onClick={() => choose(a.id)}
                  className={`flex items-center gap-3 rounded-xl border p-3 text-left ${a === agent ? 'border-accent bg-accent/5' : 'border-separator bg-surface'}`}
                >
                  <Avatar name={a.name} />
                  <span className="min-w-0">
                    <span className="block truncate font-medium">{a.name}</span>
                    <span className="line-clamp-2 text-xs text-muted">{a.description}</span>
                  </span>
                </button>
              ))}
            </div>
            <ModelPicker value={model} onChange={setModel} unset="用这个 agent 的模型" />
            <Composer submit={start} />
          </>
        )}
      </div>
    </div>
  )
}
