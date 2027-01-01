import { useLayoutEffect, useRef } from 'react'
import * as api from './api/client'
import type { Overview, State } from './api/types'
import type { Conversation } from './conversation'
import { Current, Transcript } from './transcript'
import { go } from './route'
import { Alert, Composer, Link, Spinner, time, useAction } from './ui'

export function Session({ id, conversation, overview }: { id: string; conversation: Conversation; overview: Overview }) {
  const line = overview.sessions.find((s) => s.id === id)
  const agent = conversation.kind === 'open' ? overview.agents.find((a) => a.id === conversation.agent)?.name : undefined
  return (
    <div className="flex h-full min-w-0 flex-col">
      <header className="flex items-center gap-2 border-b border-separator px-4 py-3">
        <Link to={{ page: 'home' }} className="button button--ghost button--sm md:hidden">
          ‹ 返回
        </Link>
        {conversation.kind === 'open' && conversation.parent !== null && (
          <Link to={{ page: 'session', id: conversation.parent }} className="button button--ghost button--sm">
            ‹ 发起它的会话
          </Link>
        )}
        <div className="min-w-0 flex-1">
          <h1 className="truncate font-medium">{line?.title ?? '会话'}</h1>
          <div className="truncate text-xs text-muted">{agent ?? line?.agent_name}</div>
        </div>
        {conversation.kind === 'open' && <More id={id} state={conversation.state} />}
      </header>
      <Body id={id} conversation={conversation} />
    </div>
  )
}

function More({ id, state }: { id: string; state: State }) {
  const { busy, error, run } = useAction()
  const resting = state.kind === 'idle' || state.kind === 'failed'
  const remove = () => {
    if (!confirm('删除这个会话和它委派开出的会话？删了找不回来。')) return
    void run(async () => {
      await api.remove(id)
      go({ page: 'home' }, 'replace')
    })
  }
  return (
    <div className="flex shrink-0 items-center gap-1">
      {error !== null && <span className="max-w-48 truncate text-xs text-danger" title={error}>{error}</span>}
      <button type="button" disabled={busy || state.kind === 'failed'} onClick={() => void run(() => api.compact(id))} className="button button--ghost button--sm">
        压缩
      </button>
      <button type="button" disabled={busy || !resting} onClick={remove} className="button button--ghost button--sm">
        删除
      </button>
    </div>
  )
}

const STATES: Record<State['kind'], string> = { idle: '空闲', running: '在运行', waiting: '在等待', failed: '失败' }

/** 在等的事和委派开出的会话。 */
function Around({ c }: { c: Conversation & { kind: 'open' } }) {
  if (c.waits.length === 0 && c.threads.length === 0) return null
  return (
    <div className="flex flex-col gap-1 rounded-xl border border-separator p-3 text-xs text-muted">
      {c.waits.map((w, i) => (
        <div key={i} className="truncate">
          在等 {w.what}（{w.until === null ? `从 ${time(w.since)} 起` : time(w.until)}）
        </div>
      ))}
      {c.threads.map((t) => (
        <Link key={t.session} to={{ page: 'session', id: t.session }} className="truncate text-accent">
          {t.agent} 的 thread「{t.name}」· {STATES[t.state.kind]} ›
        </Link>
      ))}
    </div>
  )
}

function Body({ id, conversation: c }: { id: string; conversation: Conversation }) {
  const scroller = useRef<HTMLDivElement>(null)
  const atEnd = useRef(true)
  const { busy, error, run } = useAction()

  // 停在末尾时跟着新内容走；往上翻着看时不打扰
  useLayoutEffect(() => {
    const el = scroller.current
    if (el !== null && atEnd.current) el.scrollTop = el.scrollHeight
  })

  if (c.kind === 'loading') {
    return (
      <div className="flex flex-1 items-center justify-center text-muted">
        <Spinner />
      </div>
    )
  }
  if (c.kind === 'gone') {
    return <div className="flex flex-1 items-center justify-center text-sm text-muted">没有这个会话，可能已经删除了</div>
  }
  if (c.kind === 'broken') {
    return (
      <div className="p-4">
        <Alert>这个会话读不出来，正在重试：{c.error}</Alert>
      </div>
    )
  }
  const working = c.state.kind === 'running' || (c.state.kind === 'idle' && c.queued.length > 0)
  const follow = (el: HTMLElement) => (atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 48)
  return (
    <>
      <div ref={scroller} onScroll={(e) => follow(e.currentTarget)} className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex max-w-3xl flex-col gap-4 px-4 py-5">
          <Transcript session={id} items={c.items} outputs={c.outputs} />
          <Current now={c.now} working={working} />
          <Around c={c} />
          {c.queued.map((text, i) => (
            <div key={i} className="max-w-[88%] self-end rounded-2xl rounded-br-md border border-accent px-3.5 py-2.5 break-words whitespace-pre-wrap opacity-70">
              {text}
              <div className="text-xs text-muted">排队中</div>
            </div>
          ))}
          {c.state.kind === 'failed' && (
            <>
              <Alert>{c.state.error}</Alert>
              <button type="button" disabled={busy} onClick={() => void run(() => api.retry(id))} className="button button--secondary button--sm self-start">
                重试
              </button>
            </>
          )}
        </div>
      </div>
      <div className="border-t border-separator px-4 pt-3 pb-[max(0.75rem,env(safe-area-inset-bottom))]">
        <div className="mx-auto max-w-3xl">
          {error !== null && <Alert>{error}</Alert>}
          <Composer
            submit={(say) => {
              atEnd.current = true
              return api.send(id, say)
            }}
          >
            {(working || c.state.kind === 'waiting' || c.state.kind === 'failed' || c.waits.length > 0) && (
              <button type="button" disabled={busy} onClick={() => void run(() => api.stop(id))} className="button button--danger-soft button--sm">
                停止
              </button>
            )}
          </Composer>
        </div>
      </div>
    </>
  )
}
