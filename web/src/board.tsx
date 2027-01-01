import { useState } from 'react'
import * as api from './api/client'
import type { Issue, IssueAction, IssueDetail, IssueEvent, Issues, Overview, Priority, Standing, Status } from './api/types'
import { type Fetched, useFetched } from './feed'
import { layout } from './graph'
import { IssueForm } from './issue-form'
import { Markdown } from './markdown'
import { Dot, isUnread } from './notices'
import { go, type Route, url } from './route'
import { Files } from './files'
import { Alert, Composer, Field, Link, Missing, Nothing, Panes, Select, Spinner, time, useAction } from './ui'

export const STATUS: Record<Status, string> = {
  backlog: '以后做',
  in_progress: '进行中',
  in_review: '待审核',
  blocked: '卡住了',
  done: '已完成',
  cancelled: '已取消',
}
export const PRIORITY: Record<Priority, string> = { none: '无', low: '低', medium: '中', high: '高', urgent: '紧急' }

const GROUPS: [Standing, string][] = [
  ['with_user', '等你处理'],
  ['stalled', '没人在做'],
  ['working', '正在做'],
  ['waiting', '等上游'],
  ['parked', '没开始'],
  ['closed', '已结束'],
]

const COLOR: Record<Standing, string> = {
  with_user: 'text-warning',
  stalled: 'text-danger',
  working: 'text-accent',
  waiting: 'text-muted',
  parked: 'text-muted',
  closed: 'text-success',
}

export function Board({ route, overview, changes }: { route: Route; overview: Overview; changes: number }) {
  const list = useFetched('issues', changes, api.issues)
  const issues = list.value?.issues ?? []
  const shown = route.page === 'issue' ? route.id : null
  return (
    <Panes label="看板" list={<List list={list} shown={shown} overview={overview} />} open={route.page !== 'issues'}>
      {route.page === 'issue' ? (
        <Detail key={url(route)} id={route.id} sendBack={route.sendBack === true} issues={issues} overview={overview} changes={changes} />
      ) : route.page === 'newIssue' ? (
        <IssueForm agents={overview.agents} before={null} done={(id) => go({ page: 'issue', id }, 'replace')} cancel={() => go({ page: 'issues' })} />
      ) : (
        <Graph issues={issues} />
      )}
    </Panes>
  )
}

function List({ list: { value, error }, shown, overview }: { list: Fetched<Issues>; shown: number | null; overview: Overview }) {
  const [wanted, want] = useState('')
  const has = ({ id, title, owner, assignee }: Issue) =>
    [`#${id}`, title, owner?.name, assignee?.name].some((text) => text?.toLowerCase().includes(wanted.trim().toLowerCase()))
  const issues = value?.issues.filter(has) ?? []
  return (
    <>
      <div className="flex items-center gap-2 px-4 py-3">
        <input aria-label="筛选" placeholder="标题、编号、谁" value={wanted} onChange={(e) => want(e.target.value)} className="input input--primary min-w-0 flex-1" />
        <Link to={{ page: 'graph' }} className="button button--ghost button--sm md:hidden">
          依赖图
        </Link>
        <Link to={{ page: 'newIssue' }} className="button button--primary button--sm shrink-0">
          新建
        </Link>
      </div>
      {error !== null && <Alert>看板没有更新：{error}</Alert>}
      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-4">
        {value === null && error === null && <Missing error={null} />}
        {value !== null && issues.length === 0 && <p className="p-4 text-center text-sm text-muted">{wanted === '' ? '还没有 issue' : '没有符合的'}</p>}
        {GROUPS.map(([standing, name]) => {
          const group = issues.filter((issue) => issue.standing === standing)
          if (group.length === 0) return null
          return (
            <details key={standing} open={standing !== 'closed' || wanted !== ''}>
              <summary className="cursor-pointer px-2.5 py-2 text-xs text-muted">
                <span className={COLOR[standing]}>{name}</span> {group.length}
              </summary>
              <ul>
                {group.map((issue) => (
                  <li key={issue.id}>
                    <Row issue={issue} active={issue.id === shown} unread={isUnread(overview, { kind: 'issue', id: issue.id })} />
                  </li>
                ))}
              </ul>
              {standing === 'closed' && value !== null && value.omitted > 0 && <p className="px-2.5 py-2 text-xs text-muted">更早的 {value.omitted} 个没列</p>}
            </details>
          )
        })}
      </div>
    </>
  )
}

function Row({ issue, active, unread }: { issue: Issue; active: boolean; unread: boolean }) {
  const urgent = issue.priority === 'high' || issue.priority === 'urgent'
  return (
    <Link to={{ page: 'issue', id: issue.id }} className={`block rounded-xl px-2.5 py-2 ${active ? 'bg-accent/10' : 'hover:bg-surface-hover'}`}>
      <span className="flex items-baseline gap-2">
        {unread && <Dot />}
        <span className="truncate text-sm font-medium">{issue.title}</span>
        <span className="ml-auto shrink-0 text-xs text-muted">{time(issue.at)}</span>
      </span>
      <span className="flex items-center gap-1.5 text-xs text-muted">
        <span>#{issue.id}</span>
        {urgent && <span className="text-danger">{PRIORITY[issue.priority]}</span>}
        <span>{STATUS[issue.status]}</span>
        <span className="truncate">{issue.assignee?.name ?? '没有指派'}</span>
        {issue.standing === 'working' && <Spinner />}
      </span>
    </Link>
  )
}

// ---- 依赖图 ----

const [WIDTH, HEIGHT, GAP_X, GAP_Y] = [200, 56, 56, 16]

function Graph({ issues }: { issues: Issue[] }) {
  const { nodes, edges, columns, rows } = layout(issues)
  const x = (column: number) => 16 + column * (WIDTH + GAP_X)
  const y = (row: number) => 16 + row * (HEIGHT + GAP_Y)
  return (
    <div className="flex h-full flex-col">
      <header className="flex items-center gap-2 border-b border-separator px-4 py-3">
        <Link to={{ page: 'issues' }} className="button button--ghost button--sm md:hidden">
          ‹ 返回
        </Link>
        <h1 className="font-medium">依赖图</h1>
      </header>
      {nodes.length === 0 ? (
        <Nothing>没有互相依赖、还没结束的 issue</Nothing>
      ) : (
        <div className="min-h-0 flex-1 overflow-auto">
          <svg role="img" aria-label="issue 的依赖图，上游在左" width={x(columns)} height={y(rows)}>
            <defs>
              <marker id="arrow" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto">
                <path d="M0 0L8 4L0 8z" className="fill-muted" />
              </marker>
            </defs>
            {edges.map(([from, to]) => {
              const [x1, y1, x2, y2] = [x(from.column) + WIDTH, y(from.row) + HEIGHT / 2, x(to.column), y(to.row) + HEIGHT / 2]
              return (
                <path
                  key={`${from.issue.id}-${to.issue.id}`}
                  d={`M${x1} ${y1}C${x1 + GAP_X / 2} ${y1} ${x2 - GAP_X / 2} ${y2} ${x2} ${y2}`}
                  className="fill-none stroke-muted"
                  markerEnd="url(#arrow)"
                />
              )
            })}
            {nodes.map(({ issue, column, row }) => (
              <foreignObject key={issue.id} x={x(column)} y={y(row)} width={WIDTH} height={HEIGHT}>
                <Link to={{ page: 'issue', id: issue.id }} className="flex h-full flex-col justify-center rounded-xl border border-separator bg-surface px-3 hover:bg-surface-hover">
                  <span className="truncate text-sm font-medium">{issue.title}</span>
                  <span className="truncate text-xs text-muted">
                    #{issue.id} <span className={COLOR[issue.standing]}>{GROUPS.find(([s]) => s === issue.standing)?.[1]}</span> {issue.assignee?.name}
                  </span>
                </Link>
              </foreignObject>
            ))}
          </svg>
        </div>
      )}
    </div>
  )
}

// ---- 一个 issue ----

function Detail({ id, sendBack, issues, overview, changes }: { id: number; sendBack: boolean; issues: Issue[]; overview: Overview; changes: number }) {
  const { value, error } = useFetched(`issue ${id}`, changes, () => api.issue(id))
  const [editing, edit] = useState(false)
  if (value === null) return <Missing error={error} />
  if (editing) return <IssueForm agents={overview.agents} before={value} done={() => edit(false)} cancel={() => edit(false)} />
  return <Shown detail={value} sendBack={sendBack} trouble={error} issues={issues} edit={() => edit(true)} />
}

function Shown({ detail, sendBack, trouble, issues, edit }: { detail: IssueDetail; sendBack: boolean; trouble: string | null; issues: Issue[]; edit: () => void }) {
  const { issue, description, handling, events, workers } = detail
  const act = (action: IssueAction) => api.actOnIssue(issue.id, action)
  return (
    <div className="flex h-full min-w-0 flex-col">
      <header className="flex items-start gap-2 border-b border-separator px-4 py-3">
        <Link to={{ page: 'issues' }} className="button button--ghost button--sm md:hidden">
          ‹ 返回
        </Link>
        <div className="min-w-0 flex-1">
          <h1 className="font-medium break-words">
            <span className="text-muted">#{issue.id}</span> {issue.title}
          </h1>
          <div className={`text-xs ${COLOR[issue.standing]}`}>
            {handling}
            {issue.standing === 'stalled' && '，但没在做'}
          </div>
        </div>
        <button type="button" onClick={edit} className="button button--ghost button--sm">
          编辑
        </button>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex max-w-3xl flex-col gap-4 px-4 py-5">
          {trouble !== null && <Alert>没有更新：{trouble}</Alert>}
          <Actions issue={issue} sendBack={sendBack} running={detail.workers.find((w) => w.current && BUSY[w.state.kind])?.session ?? null} act={act} />
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm [&_dt]:text-muted">
            <dt>状态</dt>
            <dd>{STATUS[issue.status]}</dd>
            <dt>优先级</dt>
            <dd>{PRIORITY[issue.priority]}</dd>
            <dt>负责</dt>
            <dd>{issue.owner?.name ?? '无'}</dd>
            <dt>指派</dt>
            <dd>{issue.assignee?.name ?? '无'}</dd>
            {detail.upstream.length > 0 && (
              <>
                <dt>上游</dt>
                <dd>
                  <Links links={detail.upstream} issues={issues} />
                </dd>
              </>
            )}
            {detail.downstream.length > 0 && (
              <>
                <dt>下游</dt>
                <dd>
                  <Links links={detail.downstream} issues={issues} />
                </dd>
              </>
            )}
            {workers.length > 0 && (
              <>
                <dt>会话</dt>
                <dd>
                  <Workers workers={workers} act={act} />
                </dd>
              </>
            )}
          </dl>
          {description.trim() !== '' && (
            <div className="rounded-2xl bg-surface px-4 py-3 shadow-sm">
              <Markdown text={description} />
            </div>
          )}
          <ol aria-label="动态" className="flex flex-col gap-3">
            {events.map((event) => (
              <li key={event.id}>
                <Event event={event} />
              </li>
            ))}
          </ol>
        </div>
      </div>
      <div className="border-t border-separator px-4 pt-3 pb-[max(0.75rem,env(safe-area-inset-bottom))]">
        <div className="mx-auto max-w-3xl">
          <Composer hint="写评论…" submit={({ text, files }) => act({ kind: 'comment', text, files })} />
        </div>
      </div>
    </div>
  )
}

function Event({ event: { at, who, what, body, files, said, session } }: { event: IssueEvent }) {
  const head = (
    <span className="text-xs text-muted">
      {session === null ? (
        who
      ) : (
        <Link to={{ page: 'session', id: session }} className="underline">
          {who}
        </Link>
      )}{' '}
      {what} · {time(at)}
    </span>
  )
  if (body === null && files.length === 0) return head
  return (
    <div className={`flex flex-col gap-1 ${said ? 'rounded-2xl bg-surface px-3.5 py-2.5 shadow-sm' : ''}`}>
      {head}
      {body !== null && (said ? <Markdown text={body} /> : <pre className="max-h-60 overflow-auto text-xs whitespace-pre-wrap text-muted">{body}</pre>)}
      <Files files={files} />
    </div>
  )
}

function Links({ links, issues }: { links: IssueDetail['upstream']; issues: Issue[] }) {
  return (
    <ul>
      {links.map(({ id, status }) => (
        <li key={id}>
          <Link to={{ page: 'issue', id }} className="hover:underline">
            <span className="text-muted">#{id}</span> {issues.find((issue) => issue.id === id)?.title} <span className="text-xs text-muted">{STATUS[status]}</span>
          </Link>
        </li>
      ))}
    </ul>
  )
}

const BUSY = { idle: false, running: true, waiting: true, failed: false }
const DOING = { idle: '歇着', running: '在做', waiting: '等待中', failed: '失败了' }

function Workers({ workers, act }: { workers: IssueDetail['workers']; act: (action: IssueAction) => Promise<unknown> }) {
  const { busy, error, run } = useAction()
  return (
    <ul className="flex flex-col gap-1">
      {workers.map(({ session, agent, current, state }) => (
        <li key={session} className="flex items-center gap-2">
          <Link to={{ page: 'session', id: session }} className="underline">
            {agent}
          </Link>
          <span className={`text-xs ${state.kind === 'failed' ? 'text-danger' : 'text-muted'}`}>{current ? DOING[state.kind] : '已经换下'}</span>
          {current && !BUSY[state.kind] && (
            <button
              type="button"
              disabled={busy}
              title="上下文乱了或一直失败时，让它从头接手；旧会话留着"
              onClick={() => void run(() => act({ kind: 'replace_session', session }))}
              className="button button--ghost button--sm"
            >
              换新会话
            </button>
          )}
        </li>
      ))}
      {error !== null && <Alert>{error}</Alert>}
    </ul>
  )
}

type Asking = 'send_back' | 'stop'
type StopTo = 'backlog' | 'blocked' | 'cancelled' | 'in_progress'

function Actions({ issue, sendBack, running, act }: { issue: Issue; sendBack: boolean; running: string | null; act: (action: IssueAction) => Promise<unknown> }) {
  const { busy, error, run } = useAction()
  const [asking, ask] = useState<Asking | null>(sendBack && issue.standing === 'with_user' ? 'send_back' : null)
  const [text, setText] = useState('')
  const [status, setStatus] = useState<StopTo>('cancelled')
  const open = (what: Asking) => {
    setText('')
    ask(asking === what ? null : what)
  }
  const send = (action: IssueAction) =>
    void run(async () => {
      await act(action)
      ask(null)
    })
  const remove = () => {
    if (!confirm(`删除 #${issue.id}「${issue.title}」？时间线一起删掉，不能恢复。处理过它的会话留着。`)) return
    void run(async () => {
      await act({ kind: 'delete' })
      go({ page: 'issues' }, 'replace')
    })
  }
  const agentHasIt = issue.standing === 'working' || issue.standing === 'stalled' || issue.standing === 'waiting'
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap gap-2">
        {issue.standing === 'with_user' && (
          <>
            <button type="button" disabled={busy} onClick={() => send({ kind: 'approve' })} className="button button--primary button--sm">
              通过
            </button>
            <button type="button" disabled={busy} onClick={() => open('send_back')} className="button button--secondary button--sm">
              打回
            </button>
          </>
        )}
        {issue.standing === 'parked' && (
          <button type="button" disabled={busy} onClick={() => send({ kind: 'start' })} className="button button--primary button--sm">
            开始
          </button>
        )}
        {agentHasIt && (
          <button type="button" disabled={busy} onClick={() => open('stop')} className="button button--danger-soft button--sm">
            叫停
          </button>
        )}
        {/* 已经不归它做了，它那个会话却还在跑 */}
        {!agentHasIt && running !== null && (
          <button type="button" disabled={busy} onClick={() => void run(() => api.stop(running))} className="button button--danger-soft button--sm">
            停止会话
          </button>
        )}
        <button type="button" disabled={busy} onClick={remove} className="button button--ghost button--sm">
          删除
        </button>
      </div>
      {error !== null && <Alert>{error}</Alert>}
      {asking !== null && (
        <form
          onSubmit={(e) => {
            e.preventDefault()
            send(asking === 'send_back' ? { kind: 'send_back', reason: text } : { kind: 'stop', status, message: text })
          }}
          className="flex flex-col gap-3 rounded-2xl border border-separator p-3"
        >
          {asking === 'stop' && (
            <Field label="停下之后">
              <Select<StopTo>
                value={status}
                onChange={setStatus}
                options={[
                  ['cancelled', '取消，不做了'],
                  ['backlog', '以后再做'],
                  ['blocked', '先卡着'],
                  ['in_progress', '改做别的'],
                ]}
              />
            </Field>
          )}
          <Field label={asking === 'send_back' ? '哪里要改' : status === 'in_progress' ? '接下来做什么' : '留言（可以不写）'}>
            <textarea rows={3} value={text} onChange={(e) => setText(e.target.value)} className="textarea textarea--primary w-full" />
          </Field>
          <button type="submit" disabled={busy || (text.trim() === '' && (asking === 'send_back' || status === 'in_progress'))} className="button button--primary button--sm self-end">
            {asking === 'send_back' ? '打回' : '停下'}
          </button>
        </form>
      )}
    </div>
  )
}
