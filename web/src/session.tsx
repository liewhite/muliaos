import { AlarmClock, Archive, ArrowDown, CornerLeftUp, GitBranch, Hourglass, Quote, RotateCcw, SquareKanban, Trash2 } from 'lucide-react'
import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import * as api from './api/client'
import type { Overview, Size, State } from './api/types'
import { quotable } from './quote'
import { percent, tokens } from './report'
import type { Conversation } from './conversation'
import { go } from './route'
import { Page } from './shell'
import { Current, Queued, ThreadLink, Transcript } from './transcript'
import { Alert, buttonCls, CenteredSpinner, Chip, CODE_BLOCK, Composer, EmptyHint, IconBtn, Link, Spinner, time, useAction, useDraft } from './ui'

export function Session({ id, conversation: c, overview }: { id: string; conversation: Conversation; overview: Overview }) {
  const line = overview.sessions.find((s) => s.id === id)
  const open = c.kind === 'open' ? c : null
  const agentName = open !== null ? (overview.agents.find((a) => a.id === open.agent)?.name ?? line?.agent_name) : line?.agent_name
  const action = useAction()
  // 压缩单独一个：它要做完才返回，期间停止等操作照常可用
  const compaction = useAction()
  const draft = useDraft()
  const scroller = useRef<HTMLElement>(null)
  const pinned = useRef(true)
  const [atBottom, setAtBottom] = useState(true)
  const lastTop = useRef(0)

  // 停在末尾时跟着新内容走；往上翻着看时不打扰
  useLayoutEffect(() => {
    const el = scroller.current
    if (el !== null && pinned.current) {
      el.scrollTop = el.scrollHeight
      lastTop.current = el.scrollTop
    }
  })
  const onScroll = (el: HTMLElement) => {
    if (el.scrollHeight - el.scrollTop - el.clientHeight <= 50) pinned.current = true
    else if (el.scrollTop < lastTop.current) pinned.current = false
    lastTop.current = el.scrollTop
    setAtBottom(pinned.current)
  }
  const pin = () => {
    pinned.current = true
    setAtBottom(true)
    const el = scroller.current
    if (el !== null) el.scrollTop = el.scrollHeight
  }

  const back = open?.parent != null ? { page: 'session' as const, id: open.parent } : { page: 'home' as const }
  const resting = open !== null && (open.state.kind === 'idle' || open.state.kind === 'failed')
  const remove = () => {
    if (!confirm('删除这个会话？\n会话的全部消息和它委派开出的会话都会被删除，删了找不回来。')) return
    void action.run(async () => {
      await api.remove(id)
      go(back, 'replace')
    })
  }
  const working = open !== null && (open.state.kind === 'running' || (open.state.kind === 'idle' && open.queued.length > 0))
  const active = open !== null && (working || open.state.kind === 'waiting' || open.state.kind === 'failed' || open.waits.length > 0)

  const footer = (
    // 底部安全区由下面的导航栏留出，这里不重复
    <div className="border-t border-separator bg-surface px-3 pt-2 pb-2">
      <div className="relative mx-auto flex w-full max-w-3xl flex-col gap-2">
        {!atBottom && (
          <IconBtn Icon={ArrowDown} label="回到底部" variant="secondary" iconCls="size-4" className="absolute -top-14 right-0 rounded-full shadow" onClick={pin} />
        )}
        {action.error !== null && <Alert>{action.error}</Alert>}
        {compaction.error !== null && <Alert>{compaction.error}</Alert>}
        {open !== null && <SizeLine size={open.size} />}
        {open !== null && (
          <Composer
            draft={draft}
            submit={async (say) => {
              await api.send(id, say)
              pin()
            }}
            stop={active ? () => void action.run(() => api.stop(id)) : undefined}
            stopping={action.busy}
          />
        )}
      </div>
    </div>
  )

  return (
    <Page
      title={line?.title ?? '会话'}
      back={back}
      actions={
        <>
          <button
            type="button"
            title="把早期对话压缩成摘要，减少发给模型的上下文"
            disabled={compaction.busy || action.busy || open?.state.kind === 'failed'}
            onClick={() => void compaction.run(() => api.compact(id))}
            className={buttonCls('secondary', 'sm')}
          >
            {compaction.busy ? <Spinner /> : <Archive className="size-4" aria-hidden />}
            {/* 手机上只留图标，给标题腾地方 */}
            <span className="sr-only sm:not-sr-only">压缩</span>
          </button>
          <IconBtn Icon={Trash2} label="删除会话" iconCls="size-4" disabled={!resting || action.busy} onClick={remove} />
        </>
      }
      footer={footer}
      wide
    >
      <ScrollArea scroller={scroller} onScroll={onScroll}>
        {c.kind === 'loading' && <CenteredSpinner />}
        {c.kind === 'gone' && <EmptyHint>没有这个会话，可能已经删除了</EmptyHint>}
        {c.kind === 'broken' && <Alert title="加载失败">这个会话读不出来，正在重试：{c.error}</Alert>}
        {open !== null && (
          <>
            <div className="flex items-center justify-center gap-2">
              <Link to={{ page: 'manage', at: { kind: 'agent', id: open.agent } }} className="contents">
                <Chip tone="accent">{agentName ?? open.agent}</Chip>
              </Link>
              {line !== undefined && <span className="text-xs text-muted">{time(line.at)}</span>}
            </div>
            {open.parent !== null && (
              <Link to={{ page: 'session', id: open.parent }} className="flex items-center justify-center gap-1 text-xs text-accent">
                <CornerLeftUp className="size-3.5" aria-hidden />
                来自上级会话的 thread
              </Link>
            )}
            {open.issue !== null && (
              <Link to={{ page: 'issue', id: open.issue }} className="flex items-center justify-center gap-1 text-xs text-accent">
                <SquareKanban className="size-3.5" aria-hidden />
                处理 issue #{open.issue} 的会话
              </Link>
            )}
            <Transcript session={id} items={open.items} outputs={open.outputs} />
            <Current now={open.now} working={working} />
            {open.queued.length > 0 && open.state.kind === 'waiting' && (
              <div className="self-end text-xs text-muted">下面的消息在排队：等待中的事（见等待面板）结束后再交给它</div>
            )}
            {open.queued.map((text, i) => (
              <Queued key={i} text={text} />
            ))}
            {open.state.kind === 'failed' && <Failed error={open.state.error} busy={action.busy} retry={() => void action.run(() => api.retry(id))} />}
            <Waits waits={open.waits} threads={open.threads} />
          </>
        )}
      </ScrollArea>
      {open !== null && <QuoteButton within={scroller} quote={draft.quote} />}
    </Page>
  )
}

/** 输入框上方的一行小字：上下文现在多大、到多大会压缩，以及累计花掉的 token。 */
function SizeLine({ size: { context, compact_above, input, output, cache_read } }: { size: Size }) {
  return (
    <div className="flex flex-wrap items-center gap-x-2 px-1 text-xs text-muted">
      <span title="发给模型的上下文：现在的大小 / 压缩阈值（超过就压缩）">
        上下文 {context === null ? '—' : tokens(context)} / {tokens(compact_above)}
      </span>
      <span title="这个会话累计花掉的 token（每次模型请求完成就记上）">
        累计 输入 {tokens(input)} · 输出 {tokens(output)} · 缓存命中 {percent(cache_read, input)}%
      </span>
    </div>
  )
}

function ScrollArea({ scroller, onScroll, children }: { scroller: React.RefObject<HTMLElement | null>; onScroll: (el: HTMLElement) => void; children: React.ReactNode }) {
  // Page 的滚动容器是它的 main；这里自己滚，好知道在不在底部
  return (
    <section ref={scroller} onScroll={(e) => onScroll(e.currentTarget)} className="h-full overflow-y-auto">
      <div className="mx-auto flex w-full max-w-3xl flex-col gap-3 px-4 py-3">{children}</div>
    </section>
  )
}

/** 在会话消息里选中文字时，选区下方浮出「引用」：点了把选中的文字放进输入框上方的引用里。
 * 放在选区下方：手机系统自己的拷贝菜单出在选区上方。 */
function QuoteButton({ within, quote }: { within: React.RefObject<HTMLElement | null>; quote: (text: string) => void }) {
  const [picked, setPicked] = useState<{ text: string; left: number; top: number } | null>(null)
  useEffect(() => {
    const update = () => {
      const sel = document.getSelection()
      const box = within.current
      if (sel === null || sel.rangeCount === 0 || sel.isCollapsed || box === null) return setPicked(null)
      const range = sel.getRangeAt(0)
      const text = quotable(sel.toString())
      if (text === null || !box.contains(range.commonAncestorContainer)) return setPicked(null)
      const rect = range.getBoundingClientRect()
      const area = box.getBoundingClientRect()
      // 选区下沿滚出了消息区就贴着消息区底边
      setPicked({ text, left: Math.min(Math.max(rect.left + rect.width / 2, area.left + 40), area.right - 40), top: Math.min(rect.bottom + 8, area.bottom - 40) })
    }
    document.addEventListener('selectionchange', update)
    // 滚动时跟着选区走
    const box = within.current
    box?.addEventListener('scroll', update)
    return () => {
      document.removeEventListener('selectionchange', update)
      box?.removeEventListener('scroll', update)
    }
  }, [within])
  if (picked === null) return null
  return (
    <button
      type="button"
      style={{ left: picked.left, top: picked.top }}
      // 按下时不让选区消失
      onMouseDown={(e) => e.preventDefault()}
      onClick={() => {
        quote(picked.text)
        document.getSelection()?.removeAllRanges()
        setPicked(null)
      }}
      className={`${buttonCls('secondary', 'sm')} fixed z-50 -translate-x-1/2 shadow`}
    >
      <Quote className="size-4" aria-hidden />
      引用
    </button>
  )
}

/** 最终失败：给原因和重试。 */
function Failed({ error, busy, retry }: { error: string; busy: boolean; retry: () => void }) {
  return (
    <div className="flex flex-col gap-2 rounded-xl bg-danger-soft p-3 text-sm text-danger-soft-foreground">
      <div>运行失败了</div>
      <pre className={CODE_BLOCK}>{error}</pre>
      <div className="text-xs">如果是上下文过长，先点右上角「压缩」，完成后再重试。重试从失败的那一步继续。</div>
      <button type="button" disabled={busy} onClick={retry} className={`${buttonCls('secondary', 'sm')} self-start`}>
        <RotateCcw className="size-4" aria-hidden />
        重试
      </button>
    </div>
  )
}

/** 等待面板：会话在等的事、委派开出的会话——让人看得出它为什么挂起、在等谁。 */
function Waits({ waits, threads }: { waits: (Conversation & { kind: 'open' })['waits']; threads: (Conversation & { kind: 'open' })['threads'] }) {
  if (waits.length === 0 && threads.length === 0) return null
  const busy = (s: State) => s.kind === 'running'
  return (
    <div className="flex flex-col gap-1.5 rounded-xl border border-dashed border-separator p-3 text-sm">
      {waits.length > 0 && (
        <>
          <div className="flex items-center gap-1.5 text-muted">
            <Hourglass className="size-3.5" aria-hidden />
            等待中
          </div>
          {waits.map((w, i) => (
            <div key={i} className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5">
              <AlarmClock className="size-3.5 shrink-0 text-muted" aria-hidden />
              <span className="max-w-full truncate">{w.what}</span>
              <span className="text-muted">{w.until === null ? `从 ${time(w.since)} 起` : `到 ${time(w.until)}`}</span>
            </div>
          ))}
        </>
      )}
      {threads.length > 0 && (
        <>
          <div className="flex items-center gap-1.5 text-muted">
            <GitBranch className="size-3.5" aria-hidden />
            开出的 thread
          </div>
          {threads.map((t) => (
            <ThreadLink key={t.session} session={t.session} name={t.name} agent={t.agent} running={busy(t.state)} waiting={t.state.kind === 'waiting'} />
          ))}
        </>
      )}
    </div>
  )
}
