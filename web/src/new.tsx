import { type FormEvent, useState } from 'react'
import * as api from './api/client'
import type { Agent } from './api/types'
import { ModelPicker } from './model-picker'
import { AgentPicker } from './picker'
import { go } from './route'
import { Page } from './shell'
import { Alert, AttachButton, buttonCls, Card, EmptyHint, Field, Link, Pending, Spinner, TEXTAREA, useUploads } from './ui'
import { Voice } from './voice'

const LAST = 'muliao.agent'

/** 新会话页：选 agent、可选指定模型、写消息、附件、语音，开始后跳到会话页。 */
export function New({ agents, agent: asked }: { agents: Agent[]; agent?: string | undefined }) {
  const [chosen, choose] = useState<string | null>(asked ?? null)
  const [last] = useState(() => localStorage.getItem(LAST))
  // 指定的模型 `<服务商>:<模型名>`；null＝跟 agent 配置走（不展开选择器）
  const [model, setModel] = useState<string | null>(null)
  const [text, setText] = useState('')
  const { files, setFiles, add, busy, error, run } = useUploads()
  // 自己选的，默认的，上次用的，第一个
  const agent = agents.find((a) => a.id === chosen) ?? agents.find((a) => a.default) ?? agents.find((a) => a.id === last) ?? agents[0]
  const ready = agent !== undefined && (text.trim() !== '' || files.length > 0) && !busy
  const start = (e?: FormEvent) => {
    e?.preventDefault()
    if (!ready) return
    void run(async () => {
      const { id } = await api.create({ agent: agent.id, text, files: files.map(({ hash, name }) => ({ hash, name })), ...(model !== null && model !== '' && { model }) })
      localStorage.setItem(LAST, agent.id)
      go({ page: 'session', id }, 'replace')
    })
  }
  return (
    <Page title="新会话" back={{ page: 'home' }}>
      {agent === undefined ? (
        <div className="flex flex-col items-center gap-3">
          <EmptyHint>还没有 agent。</EmptyHint>
          <Link to={{ page: 'manage', at: { kind: 'newAgent' } }} className={buttonCls('primary', 'sm')}>
            创建 agent
          </Link>
        </div>
      ) : (
        <Card>
          <form onSubmit={start} className="card__content flex flex-col gap-4">
            <AgentPicker label="Agent" value={agent.id} onChange={choose} agents={agents} keyOf={(a) => a.id} />
            <ModelChoice model={model} setModel={setModel} />
            <Field label="消息">
              <textarea
                rows={6}
                autoFocus
                value={text}
                onChange={(e) => setText(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.nativeEvent.isComposing) {
                    e.preventDefault()
                    start()
                  }
                }}
                onPaste={(e) => {
                  if (e.clipboardData.files.length === 0) return
                  e.preventDefault()
                  add(e.clipboardData.files)
                }}
                placeholder="⌘↩ 开始"
                className={TEXTAREA}
              />
            </Field>
            <Pending files={files} busy={busy} remove={(i) => setFiles(files.filter((_, j) => j !== i))} />
            {error !== null && <Alert>{error}</Alert>}
            <div className="flex items-center gap-2">
              <AttachButton add={add} busy={busy} />
              <Voice onText={(said) => setText((was) => (was.trim() === '' ? said : `${was.trimEnd()} ${said}`))} />
              <button type="submit" disabled={!ready} className={buttonCls()}>
                {busy && <Spinner />}
                开始
              </button>
            </div>
          </form>
        </Card>
      )}
    </Page>
  )
}

/** 会话用的模型：默认跟 agent 配置走，点「指定模型」展开选择器。 */
function ModelChoice({ model, setModel }: { model: string | null; setModel: (m: string | null) => void }) {
  if (model === null)
    return (
      <div className="flex items-center gap-2 text-sm text-muted">
        <span>模型：跟 agent 配置走</span>
        <button type="button" onClick={() => setModel('')} className={buttonCls('ghost', 'sm')}>
          指定模型
        </button>
      </div>
    )
  return (
    <div className="flex flex-col gap-2">
      <ModelPicker value={model} onChange={setModel} unset="<服务商>:<模型名>" />
      <div className="flex items-center gap-2 text-xs text-muted">
        <span>只对这个会话生效，建好后不变</span>
        <button type="button" onClick={() => setModel(null)} className={buttonCls('ghost', 'sm')}>
          用 agent 的模型
        </button>
      </div>
    </div>
  )
}
