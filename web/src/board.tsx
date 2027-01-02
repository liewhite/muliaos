import { MessageSquare, Pencil, Play, RefreshCw, Square, Trash2 } from 'lucide-react'
import { type CSSProperties, useContext, useEffect, useRef, useState } from 'react'
import * as api from './api/client'
import type { AssignTo, Issue, IssueAction, IssueDetail, IssueEvent, IssueLink, Overview, Priority, Status, Who } from './api/types'
import { useFetched } from './feed'
import { Files } from './files'
import { layout } from './graph'
import { Markdown } from './markdown'
import { isUnread } from './notices'
import { AgentPicker, type Opt, Pick, type PickableAgent } from './picker'
import { go, type Route, url } from './route'
import { Page } from './shell'
import {
  AgentsContext,
  Alert,
  AttachButton,
  buttonCls,
  Card,
  Chip,
  CollapsibleCard,
  EmptyHint,
  Field,
  hueOf,
  IconBtn,
  INPUT,
  Link,
  Missing,
  ownerStyle,
  Pending,
  relative,
  Segmented,
  Spinner,
  TEXTAREA,
  time,
  useAction,
  useUploads,
} from './ui'

// ---- 状态与优先级 ----

export const STATUS: Record<Status, string> = {
  backlog: 'Backlog',
  in_progress: '进行中',
  blocked: '受阻',
  in_review: '待审核',
  done: '完成',
  cancelled: '已取消',
}
export const PRIORITY: Record<Priority, string> = { urgent: '紧急', high: '高', medium: '中', low: '低', none: '无' }

/** 看板的列顺序（也是列表视图的分组顺序）：受阻排在进行中和待审核之间。 */
const STATUSES: Status[] = ['backlog', 'in_progress', 'blocked', 'in_review', 'done', 'cancelled']
const PRIORITIES: Priority[] = ['urgent', 'high', 'medium', 'low', 'none']

/** 状态圆点的颜色。 */
const STATUS_COLOR: Record<Status, string> = {
  backlog: 'border-muted',
  in_progress: 'border-warning',
  in_review: 'border-accent',
  blocked: 'border-danger',
  done: 'border-success bg-success',
  cancelled: 'border-muted bg-muted',
}

const finished = (s: Status) => s === 'done' || s === 'cancelled'

function StatusDot({ status }: { status: Status }) {
  return <span aria-hidden className={`inline-block size-3 shrink-0 rounded-full border-2 ${STATUS_COLOR[status]}`} />
}

/** 负责项目的色点；不着色时是灰点。 */
function OwnerDot({ hue }: { hue: number | null }) {
  if (hue === null) return <span aria-hidden className="inline-block size-2.5 shrink-0 rounded-full bg-muted" />
  return <span aria-hidden style={ownerStyle(hue)} className="owner-color inline-block size-2.5 shrink-0 rounded-full bg-(--owner-fg)" />
}

/** 负责项目的胶囊：浅色底 + owner 色文字。 */
function OwnerChip({ hue, name }: { hue: number | null; name: string }) {
  return (
    <span
      style={ownerStyle(hue)}
      className={
        hue === null
          ? 'inline-flex items-center gap-1.5 rounded-full bg-default px-2 py-0.5 text-xs font-medium text-muted'
          : 'owner-color inline-flex items-center gap-1.5 rounded-full bg-(--owner-bg) px-2 py-0.5 text-xs font-medium text-(--owner-fg)'
      }
    >
      <OwnerDot hue={hue} />
      {name}
    </span>
  )
}

/** 左侧色条用 owner 色。 */
const ownerBar = (hue: number | null): { className: string; style: CSSProperties | undefined } =>
  hue === null ? { className: 'border-l-transparent', style: undefined } : { className: 'owner-color border-l-(--owner-fg)', style: ownerStyle(hue) }

const assigneeLabel = (i: Issue) => (i.assignee === null ? '未指派' : i.assignee.agent === null ? '我' : i.assignee.name)

const refs = (ids: number[]) => (ids.length === 0 ? '无' : ids.map((i) => `#${i}`).join(', '))

/** 解析用户输入的依赖列表（「#1, 2 #3」）；有不是编号的内容为 null。 */
function parseRefs(text: string): number[] | null {
  const parts = text.split(/[\s,，]+/).filter((p) => p !== '')
  const ids = parts.map((p) => Number(p.replace(/^#/, '')))
  return ids.every((n) => Number.isInteger(n) && n > 0) ? ids : null
}

/** 还挡着它的上游：列表里没结束的（没列出来的是早就结束的）。 */
const waitingOn = (i: Issue, all: Issue[]) => i.upstream.filter((up) => all.some((x) => x.id === up && !finished(x.status)))

/** 每个状态默认显示的 issue 数，其余折叠：「完成」一栏会越堆越多。 */
const FOLD = 10

function FoldToggle({ total, expanded, toggle }: { total: number; expanded: boolean; toggle: () => void }) {
  if (total <= FOLD) return null
  return (
    <button type="button" onClick={toggle} className="self-start px-1 py-1 text-xs text-muted hover:text-foreground">
      {expanded ? '收起' : `展开其余 ${total - FOLD} 个`}
    </button>
  )
}

/** 按状态分组，组内最近更新的在前。 */
function groupByStatus(issues: Issue[]): Record<Status, Issue[]> {
  const sorted = [...issues].sort((a, b) => b.at - a.at)
  return Object.fromEntries(STATUSES.map((s) => [s, sorted.filter((i) => i.status === s)])) as Record<Status, Issue[]>
}

const pickable = (agents: Overview['agents']): PickableAgent[] => agents.map(({ id, name, description, team }) => ({ id, name, description, team }))

// ---- 看板页 ----

export function Board({ route, overview, changes }: { route: Route; overview: Overview; changes: number }) {
  if (route.page === 'issue') return <IssueView key={url(route)} id={route.id} sendBack={route.sendBack === true} overview={overview} changes={changes} />
  return <IssuesPage overview={overview} changes={changes} graph={route.page === 'graph'} />
}

type View = 'board' | 'list' | 'graph'
type Filters = { owner: string; assignee: string; status: Status[] }

const ALL = ''
const USER = 'user'
const NOBODY = 'nobody'

/** 选过的视图与筛选跨刷新记住。 */
function useStored<T>(key: string, initial: T): [T, (v: T) => void] {
  const [value, setValue] = useState<T>(() => {
    try {
      const had = localStorage.getItem(key)
      return had === null ? initial : (JSON.parse(had) as T)
    } catch {
      return initial
    }
  })
  return [
    value,
    (v: T) => {
      localStorage.setItem(key, JSON.stringify(v))
      setValue(v)
    },
  ]
}

function IssuesPage({ overview, changes, graph }: { overview: Overview; changes: number; graph: boolean }) {
  const [stored, setView] = useStored<View>('muliao.issues.view', 'board')
  const view = graph ? 'graph' : stored
  const [filters, setFilters] = useStored<Filters>('muliao.issues.filters', { owner: ALL, assignee: ALL, status: [] })
  const { value, error } = useFetched('issues', changes, api.issues)
  // 拖拽后先在本地挪动，重新拉到的数据落下后以服务端为准
  const [moves, setMoves] = useState<Record<number, Status>>({})
  useEffect(() => setMoves({}), [value])
  const all = (value?.issues ?? []).map((i) => (moves[i.id] === undefined ? i : { ...i, status: moves[i.id] as Status }))
  const shown = all.filter(
    (i) =>
      (filters.owner === ALL || i.owner?.agent === filters.owner) &&
      (filters.assignee === ALL || (filters.assignee === USER ? i.assignee !== null && i.assignee.agent === null : i.assignee?.agent === filters.assignee)),
  )
  const columns = filters.status.length === 0 ? STATUSES : STATUSES.filter((s) => filters.status.includes(s))
  const move = useAction()
  const onMove = (id: number, status: Status) => {
    setMoves((m) => ({ ...m, [id]: status }))
    void move.run(async () => {
      try {
        await api.actOnIssue(id, { kind: 'edit', status } as IssueAction)
      } catch (e) {
        setMoves((m) => Object.fromEntries(Object.entries(m).filter(([k]) => Number(k) !== id)))
        throw e
      }
    })
  }
  return (
    <Page title="Issues" wide>
      <div className="mx-auto w-full max-w-3xl px-4 pt-3">
        <div className="flex flex-col gap-3">
          <Segmented<View>
            label="视图"
            value={view}
            onChange={(v) => {
              setView(v)
              if (graph) go({ page: 'issues' })
            }}
            options={[
              ['board', '看板'],
              ['list', '列表'],
              ['graph', '依赖图'],
            ]}
          />
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <AgentPicker
              label="负责项目"
              value={filters.owner}
              onChange={(owner) => setFilters({ ...filters, owner })}
              agents={pickable(overview.agents)}
              keyOf={(a) => a.id}
              fixed={[{ id: ALL, label: '所有项目' }]}
              prefix={(a) => <OwnerDot hue={hueOf(overview.agents, a.id)} />}
            />
            <AgentPicker
              label="指派给"
              value={filters.assignee}
              onChange={(assignee) => setFilters({ ...filters, assignee })}
              agents={pickable(overview.agents)}
              keyOf={(a) => a.id}
              fixed={[
                { id: ALL, label: '所有人' },
                { id: USER, label: '我' },
              ]}
            />
          </div>
          <div className="flex flex-col gap-1">
            <span className="label">状态</span>
            <div className="flex flex-wrap gap-1.5" role="group" aria-label="按状态筛选">
              {STATUSES.map((s) => {
                const on = filters.status.includes(s)
                return (
                  <button
                    key={s}
                    type="button"
                    aria-pressed={on}
                    data-selected={on}
                    onClick={() => setFilters({ ...filters, status: on ? filters.status.filter((x) => x !== s) : STATUSES.filter((x) => x === s || filters.status.includes(x)) })}
                    className="toggle-button toggle-button--default toggle-button--sm flex items-center gap-1.5"
                  >
                    <StatusDot status={s} />
                    {STATUS[s]}
                  </button>
                )
              })}
            </div>
          </div>
          <NewIssue agents={overview.agents} />
          {move.error !== null && <Alert title="挪动失败">{move.error}</Alert>}
          {error !== null && <Alert title="看板没有更新">{error}</Alert>}
        </div>
      </div>
      {value === null ? (
        <Missing error={error} />
      ) : view === 'board' ? (
        <Kanban issues={shown} all={all} columns={columns} overview={overview} onMove={onMove} />
      ) : view === 'list' ? (
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-3 px-4 py-3">
          <ListView issues={shown} overview={overview} />
          {value.omitted > 0 && <p className="text-xs text-muted">更早结束的 {value.omitted} 个没列</p>}
        </div>
      ) : (
        <GraphView issues={shown} />
      )}
    </Page>
  )
}

// ---- 看板视图：按状态分列，拖动卡片改状态（鼠标拖一小段、触屏长按后拖起） ----

type Drag = { id: number; from: Status; x0: number; y0: number; dx: number; dy: number; active: boolean; over: Status | null; touch: boolean }

/** 指针下面是哪一列（拖着的卡片不接收指针事件，不会挡住）。 */
function columnAt(x: number, y: number): Status | null {
  const col = document.elementFromPoint(x, y)?.closest('[data-column]')?.getAttribute('data-column')
  return STATUSES.find((s) => s === col) ?? null
}

const MOUSE_THRESHOLD = 6
const TOUCH_SLOP = 8
const LONG_PRESS = 250

function Kanban({ issues, all, columns, overview, onMove }: { issues: Issue[]; all: Issue[]; columns: Status[]; overview: Overview; onMove: (id: number, s: Status) => void }) {
  const [drag, setDrag] = useState<Drag | null>(null)
  const dragRef = useRef<Drag | null>(null)
  dragRef.current = drag
  // 拖拽刚结束的这一刻：松手后浏览器紧接着会派发一次 click，不能把它当成「单击打开」
  const justDragged = useRef(false)
  const board = useRef<HTMLDivElement>(null)
  const moveTo = useRef(onMove)
  moveTo.current = onMove
  const [expanded, setExpanded] = useState<Set<Status>>(new Set())
  const groups = groupByStatus(issues)

  useEffect(() => {
    const moved = (d: Drag, x: number, y: number): Drag => ({ ...d, dx: x - d.x0, dy: y - d.y0, over: columnAt(x, y) })
    const finish = () => {
      const d = dragRef.current
      if (d?.active === true) {
        justDragged.current = true
        setTimeout(() => (justDragged.current = false), 0)
        if (d.over !== null && d.over !== d.from) moveTo.current(d.id, d.over)
      }
      setDrag(null)
    }
    const onPointerMove = (e: PointerEvent) => {
      const d = dragRef.current
      if (e.pointerType !== 'mouse' || d === null || d.touch) return
      const m = moved(d, e.clientX, e.clientY)
      setDrag(m.active || Math.hypot(m.dx, m.dy) > MOUSE_THRESHOLD ? { ...m, active: true } : m)
    }
    const onPointerUp = (e: PointerEvent) => {
      if (e.pointerType === 'mouse' && dragRef.current?.touch === false) finish()
    }
    // 触屏：拖起前移动超过一点点是在滚动，放弃；拖起后阻止滚动（要非被动监听才能 preventDefault）
    const onTouchMove = (e: TouchEvent) => {
      const d = dragRef.current
      const t = e.touches[0]
      if (d === null || !d.touch || t === undefined) return
      const m = moved(d, t.clientX, t.clientY)
      if (d.active) {
        e.preventDefault()
        setDrag(m)
      } else if (Math.hypot(m.dx, m.dy) > TOUCH_SLOP) setDrag(null)
    }
    const onTouchEnd = () => {
      if (dragRef.current?.touch === true) finish()
    }
    const el = board.current
    addEventListener('pointermove', onPointerMove)
    addEventListener('pointerup', onPointerUp)
    el?.addEventListener('touchmove', onTouchMove, { passive: false })
    el?.addEventListener('touchend', onTouchEnd)
    el?.addEventListener('touchcancel', onTouchEnd)
    return () => {
      removeEventListener('pointermove', onPointerMove)
      removeEventListener('pointerup', onPointerUp)
      el?.removeEventListener('touchmove', onTouchMove)
      el?.removeEventListener('touchend', onTouchEnd)
      el?.removeEventListener('touchcancel', onTouchEnd)
    }
  }, [])

  const open = (id: number) => {
    if (!justDragged.current) go({ page: 'issue', id })
  }
  const over = drag?.active === true ? drag.over : null
  return (
    <div ref={board} className="flex min-h-full gap-3 overflow-x-auto px-4 py-3">
      {columns.map((status) => {
        const items = groups[status]
        const more = expanded.has(status)
        return (
          <section
            key={status}
            data-column={status}
            className={`flex w-72 shrink-0 flex-col gap-2 rounded-xl p-2 ${over === status ? 'bg-surface-hover' : 'bg-surface-secondary'}`}
          >
            <h2 className="flex items-center gap-2 px-1 text-sm font-semibold">
              <StatusDot status={status} />
              {STATUS[status]}
              <span className="font-normal text-muted">{items.length}</span>
            </h2>
            {(more ? items : items.slice(0, FOLD)).map((issue) => {
              const mine = drag !== null && drag.id === issue.id && drag.active
              return (
                <div
                  key={issue.id}
                  role="link"
                  tabIndex={0}
                  className={`touch-manipulation select-none [-webkit-touch-callout:none] ${mine ? 'pointer-events-none relative z-10 opacity-80' : ''}`}
                  style={mine ? { transform: `translate3d(${drag.dx}px, ${drag.dy}px, 0)` } : undefined}
                  onPointerDown={(e) => {
                    if (e.pointerType === 'mouse' && e.button === 0) setDrag({ id: issue.id, from: status, x0: e.clientX, y0: e.clientY, dx: 0, dy: 0, active: false, over: null, touch: false })
                  }}
                  onTouchStart={(e) => {
                    const t = e.touches[0]
                    if (t === undefined) return
                    setDrag({ id: issue.id, from: status, x0: t.clientX, y0: t.clientY, dx: 0, dy: 0, active: false, over: null, touch: true })
                    setTimeout(() => setDrag((d) => (d !== null && d.id === issue.id && d.touch ? { ...d, active: true, over: status } : d)), LONG_PRESS)
                  }}
                  // 长按拖起时不弹系统菜单
                  onContextMenu={(e) => dragRef.current?.touch === true && e.preventDefault()}
                  onClick={() => open(issue.id)}
                  onKeyDown={(e) => e.key === 'Enter' && open(issue.id)}
                >
                  <IssueCard issue={issue} all={all} overview={overview} />
                </div>
              )
            })}
            <FoldToggle total={items.length} expanded={more} toggle={() => setExpanded(new Set(more ? [...expanded].filter((s) => s !== status) : [...expanded, status]))} />
          </section>
        )
      })}
    </div>
  )
}

function IssueCard({ issue: i, all, overview }: { issue: Issue; all: Issue[]; overview: Overview }) {
  const hue = i.owner?.agent == null ? null : hueOf(overview.agents, i.owner.agent)
  const bar = ownerBar(hue)
  const waiting = waitingOn(i, all)
  const unread = isUnread(overview, { kind: 'issue', id: i.id })
  return (
    <div style={bar.style} className={`card card--default cursor-pointer border-l-4 transition-colors hover:bg-surface-hover ${bar.className}`}>
      <div className="card__content flex flex-col gap-1.5 p-3">
        <div className="flex items-center gap-2 text-xs text-muted">
          {unread && <span className="size-2 shrink-0 rounded-full bg-accent" aria-label="未读" />}
          <span>#{i.id}</span>
          <span className="ml-auto">{relative(i.at)}</span>
        </div>
        <div className="text-sm leading-snug font-medium">{i.title}</div>
        <div className="flex flex-wrap gap-1.5">
          {i.priority !== 'none' && (
            <Chip tone={i.priority === 'urgent' ? 'danger' : 'default'} look="secondary">
              {PRIORITY[i.priority]}
            </Chip>
          )}
          {i.owner !== null && <OwnerChip hue={hue} name={i.owner.name} />}
          <Chip>→ {assigneeLabel(i)}</Chip>
          {waiting.length > 0 && <Chip>等待 {refs(waiting)}</Chip>}
          {i.standing === 'stalled' && <Chip tone="warning">没人在处理</Chip>}
          {i.standing === 'working' && <Chip tone="success">处理中</Chip>}
        </div>
      </div>
    </div>
  )
}

// ---- 列表视图 ----

function ListView({ issues, overview }: { issues: Issue[]; overview: Overview }) {
  const groups = groupByStatus(issues)
  const nonEmpty = STATUSES.filter((s) => groups[s].length > 0)
  const [expanded, setExpanded] = useState<Set<Status>>(new Set())
  if (nonEmpty.length === 0) return <EmptyHint>还没有 issue</EmptyHint>
  return (
    <div className="flex flex-col gap-4">
      {nonEmpty.map((status) => {
        const items = groups[status]
        const more = expanded.has(status)
        return (
          <section key={status} className="flex flex-col">
            <h2 className="flex items-center gap-2 py-1 text-sm font-semibold text-muted">
              <StatusDot status={status} />
              {STATUS[status]}
              <span className="font-normal">{items.length}</span>
            </h2>
            {(more ? items : items.slice(0, FOLD)).map((i) => (
              <Link key={i.id} to={{ page: 'issue', id: i.id }} className="flex items-center gap-3 border-b border-separator px-1 py-2 text-sm hover:bg-surface-hover">
                <span className="w-10 shrink-0 text-xs text-muted">#{i.id}</span>
                <StatusDot status={i.status} />
                <OwnerDot hue={i.owner?.agent == null ? null : hueOf(overview.agents, i.owner.agent)} />
                <span className="min-w-0 flex-1 truncate">{i.title}</span>
                {i.standing === 'stalled' && <span className="shrink-0 text-xs text-warning">没人在处理</span>}
                {i.priority !== 'none' && <span className="shrink-0 text-xs text-muted">{PRIORITY[i.priority]}</span>}
                <span className="w-20 shrink-0 truncate text-right text-xs text-muted">{assigneeLabel(i)}</span>
              </Link>
            ))}
            <FoldToggle total={items.length} expanded={more} toggle={() => setExpanded(new Set(more ? [...expanded].filter((s) => s !== status) : [...expanded, status]))} />
          </section>
        )
      })}
    </div>
  )
}

// ---- 依赖图 ----

const [WIDTH, HEIGHT, GAP_X, GAP_Y] = [240, 64, 56, 16]

function GraphView({ issues }: { issues: Issue[] }) {
  const agents = useContext(AgentsContext)
  const [hover, setHover] = useState<number | null>(null)
  const { nodes, edges, columns, rows } = layout(issues)
  const x = (column: number) => column * (WIDTH + GAP_X)
  const y = (row: number) => row * (HEIGHT + GAP_Y)
  if (nodes.length === 0) return <EmptyHint>没有互相依赖、还没结束的 issue</EmptyHint>
  const [w, h] = [x(columns) - GAP_X, y(rows) - GAP_Y]
  return (
    <div className="overflow-auto px-4 py-3">
      <div className="relative" style={{ width: w, height: h }}>
        <svg className="pointer-events-none absolute inset-0" width={w} height={h} aria-hidden>
          <defs>
            <marker id="issue-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto">
              <path d="M0,0 L10,5 L0,10 z" className="fill-muted" />
            </marker>
            <marker id="issue-arrow-hover" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto">
              <path d="M0,0 L10,5 L0,10 z" className="fill-accent" />
            </marker>
          </defs>
          {edges.map(([from, to]) => {
            const on = hover === from.issue.id || hover === to.issue.id
            const settled = finished(from.issue.status)
            const [x1, y1, x2, y2] = [x(from.column) + WIDTH, y(from.row) + HEIGHT / 2, x(to.column), y(to.row) + HEIGHT / 2]
            return (
              <path
                key={`${from.issue.id}-${to.issue.id}`}
                d={`M${x1} ${y1}C${x1 + GAP_X / 2} ${y1} ${x2 - GAP_X / 2} ${y2} ${x2} ${y2}`}
                fill="none"
                strokeWidth={on ? 2.5 : 1.5}
                strokeDasharray={settled ? '5 4' : undefined}
                className={on ? 'stroke-accent' : 'stroke-muted'}
                markerEnd={on ? 'url(#issue-arrow-hover)' : 'url(#issue-arrow)'}
              />
            )
          })}
        </svg>
        {nodes.map(({ issue: i, column, row }) => {
          const bar = ownerBar(i.owner?.agent == null ? null : hueOf(agents, i.owner.agent))
          return (
            <Link key={i.id} to={{ page: 'issue', id: i.id }} className="contents">
              <span
                title={`#${i.id} ${i.title}`}
                onMouseEnter={() => setHover(i.id)}
                onMouseLeave={() => setHover(null)}
                style={{ ...bar.style, left: x(column), top: y(row), width: WIDTH, height: HEIGHT }}
                className={`absolute flex flex-col justify-between gap-1 rounded-lg border border-l-4 border-separator bg-surface px-2.5 py-1.5 text-sm shadow-sm transition-colors hover:bg-surface-hover ${finished(i.status) ? 'opacity-60' : ''} ${bar.className}`}
              >
                <span className="line-clamp-2 leading-snug font-medium">{i.title}</span>
                <span className="flex items-center gap-1.5 text-xs text-muted">
                  <StatusDot status={i.status} />
                  <span>#{i.id}</span>
                  <span>{STATUS[i.status]}</span>
                  {i.standing === 'stalled' && <span className="text-warning">没人在处理</span>}
                  <span className="ml-auto truncate">→ {assigneeLabel(i)}</span>
                </span>
              </span>
            </Link>
          )
        })}
      </div>
    </div>
  )
}

// ---- 新建 ----

const assign = (to: string): AssignTo => (to === NOBODY ? { kind: 'nobody' } : to === USER ? { kind: 'user' } : { kind: 'agent', id: to })

const STATUS_OPTIONS: Opt<Status>[] = STATUSES.map((s) => ({ id: s, label: STATUS[s] }))
const PRIORITY_OPTIONS: Opt<Priority>[] = PRIORITIES.map((p) => ({ id: p, label: PRIORITY[p] }))
/** 指派人里 agent 以外的两项。 */
const ASSIGNEE_FIXED: Opt<string>[] = [
  { id: NOBODY, label: '未指派' },
  { id: USER, label: '我' },
]

function NewIssue({ agents }: { agents: Overview['agents'] }) {
  return (
    <CollapsibleCard title="新建 issue">
      <NewIssueForm agents={agents} />
    </CollapsibleCard>
  )
}

function NewIssueForm({ agents }: { agents: Overview['agents'] }) {
  const [title, setTitle] = useState('')
  const [desc, setDesc] = useState('')
  const [status, setStatus] = useState<Status>('in_progress')
  const [priority, setPriority] = useState<Priority>('none')
  const [assignee, setAssignee] = useState(NOBODY)
  // 负责的项目必填：不猜
  const [owner, setOwner] = useState<string | null>(null)
  const [deps, setDeps] = useState('')
  const parsed = parseRefs(deps)
  const { files, setFiles, add, busy, error, run } = useUploads()
  const ready = title.trim() !== '' && owner !== null && parsed !== null && !busy
  const submit = () => {
    if (!ready) return
    void run(async () => {
      const { id } = await api.createIssue({ title: title.trim(), description: desc, status, priority, owner, assignee: assign(assignee), upstream: parsed })
      if (files.length > 0) await api.actOnIssue(id, { kind: 'comment', text: '', files: files.map(({ hash, name }) => ({ hash, name })) })
      setTitle('')
      setDesc('')
      setDeps('')
      setFiles([])
    })
  }
  return (
    <>
      <Field label="标题">
        <input value={title} onChange={(e) => setTitle(e.target.value)} className={INPUT} />
      </Field>
      <Field label="描述（Markdown）">
        <textarea
          rows={4}
          value={desc}
          onChange={(e) => setDesc(e.target.value)}
          onPaste={(e) => {
            if (e.clipboardData.files.length === 0) return
            e.preventDefault()
            add(e.clipboardData.files)
          }}
          className={TEXTAREA}
        />
      </Field>
      <Pending files={files} busy={busy} remove={(i) => setFiles(files.filter((_, j) => j !== i))} />
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <AgentPicker
          label="负责项目（owner）"
          value={owner}
          onChange={setOwner}
          agents={pickable(agents)}
          keyOf={(a) => a.id}
          prefix={(a) => <OwnerDot hue={hueOf(agents, a.id)} />}
          hint="转派给别人做也不变"
        />
        <Pick label="状态" value={status} options={STATUS_OPTIONS} onChange={setStatus} />
        <Pick label="优先级" value={priority} options={PRIORITY_OPTIONS} onChange={setPriority} />
        <AgentPicker label="指派给" value={assignee} onChange={setAssignee} agents={pickable(agents)} keyOf={(a) => a.id} fixed={ASSIGNEE_FIXED} />
      </div>
      <DepsField label="依赖的 issue（编号，逗号分隔，可不填）" value={deps} onChange={setDeps} />
      <p className="text-xs text-muted">指派给 agent 且状态为进行中时，会唤醒它来处理；有依赖的要等依赖全部完成或取消后才唤醒。</p>
      {error !== null && <Alert>{error}</Alert>}
      <div className="flex items-center gap-2">
        <AttachButton add={add} busy={busy} />
        <button type="button" disabled={!ready} onClick={submit} className={buttonCls()}>
          {busy && <Spinner />}
          创建
        </button>
      </div>
    </>
  )
}

/** 依赖的 issue 编号输入框，写了不是编号的内容时下面提示。 */
function DepsField({ label, value, onChange }: { label: string; value: string; onChange: (v: string) => void }) {
  return (
    <>
      <Field label={label}>
        <input value={value} onChange={(e) => onChange(e.target.value)} className={INPUT} />
      </Field>
      {parseRefs(value) === null && <p className="text-xs text-danger">只能填 issue 编号，如 #12, #15</p>}
    </>
  )
}

// ---- 一个 issue：属性（随改随存）、开始与叫停、依赖、关联会话、审核、描述、时间线、评论 ----

function IssueView({ id, sendBack, overview, changes }: { id: number; sendBack: boolean; overview: Overview; changes: number }) {
  const { value, error } = useFetched(`issue ${id}`, changes, () => api.issue(id))
  const [editing, setEditing] = useState(false)
  const remove = useAction()
  const del = () => {
    if (!confirm(`删除 #${id}？\n评论与时间线一起删除，agent 的会话保留。`)) return
    void remove.run(async () => {
      await api.actOnIssue(id, { kind: 'delete' })
      go({ page: 'issues' }, 'replace')
    })
  }
  return (
    <Page
      title={`#${id}`}
      back={{ page: 'issues' }}
      actions={
        <>
          <IconBtn Icon={Pencil} label="编辑" iconCls="size-4" onClick={() => setEditing(true)} />
          <IconBtn Icon={Trash2} label="删除" iconCls="size-4" disabled={remove.busy} onClick={del} />
        </>
      }
    >
      {remove.error !== null && <Alert>{remove.error}</Alert>}
      {error !== null && value !== null && <Alert title="重新加载失败，显示的是之前的内容">{error}</Alert>}
      {value === null ? <Missing error={error} /> : <IssueBody detail={value} sendBack={sendBack} overview={overview} editing={editing} done={() => setEditing(false)} />}
    </Page>
  )
}

function IssueBody({ detail, sendBack, overview, editing, done }: { detail: IssueDetail; sendBack: boolean; overview: Overview; editing: boolean; done: () => void }) {
  const { issue } = detail
  const change = useAction()
  const act = (action: IssueAction) => api.actOnIssue(issue.id, action)
  const patch = (edit: Record<string, unknown>) => void change.run(() => act({ kind: 'edit', ...edit } as IssueAction))
  const agents = pickable(overview.agents)
  // 当前值对应的 agent 归档了也要显示得出
  const withCurrent = (who: Who | null) => (who?.agent != null && !agents.some((a) => a.id === who.agent) ? [...agents, { id: who.agent, name: who.name, description: '', team: null, archived: true }] : agents)
  const assignee = issue.assignee === null ? NOBODY : (issue.assignee.agent ?? USER)
  return (
    <>
      {editing ? (
        <Editor detail={detail} done={done} />
      ) : (
        <h2 className="flex items-center gap-2 text-xl font-semibold">
          <StatusDot status={issue.status} />
          {issue.title}
        </h2>
      )}
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
        <AgentPicker
          label="负责项目（owner）"
          value={issue.owner?.agent ?? null}
          onChange={(o) => o !== issue.owner?.agent && patch({ owner: o })}
          agents={withCurrent(issue.owner)}
          keyOf={(a) => a.id}
          prefix={(a) => <OwnerDot hue={hueOf(overview.agents, a.id)} />}
          placeholder="无负责项目"
          disabled={change.busy}
        />
        <Pick label="状态" value={issue.status} options={STATUS_OPTIONS} onChange={(s) => s !== issue.status && patch({ status: s })} disabled={change.busy} />
        <Pick label="优先级" value={issue.priority} options={PRIORITY_OPTIONS} onChange={(p) => p !== issue.priority && patch({ priority: p })} disabled={change.busy} />
        <AgentPicker
          label="指派给"
          value={assignee}
          onChange={(a) => a !== assignee && patch({ assignee: assign(a) })}
          agents={withCurrent(issue.assignee)}
          keyOf={(a) => a.id}
          fixed={ASSIGNEE_FIXED}
          disabled={change.busy}
        />
      </div>
      <p className="text-xs text-muted">{detail.handling}</p>
      <Controls detail={detail} act={act} />
      {change.error !== null && <Alert>{change.error}</Alert>}
      <Links detail={detail} />
      <Sessions detail={detail} act={act} />
      {issue.standing === 'with_user' && <Review act={act} focus={sendBack} />}
      {!editing && (
        <div className="border-t border-separator pt-3">{detail.description.trim() === '' ? <p className="text-sm text-muted">没有描述</p> : <Markdown text={detail.description} />}</div>
      )}
      <h3 className="mt-2 text-sm font-semibold text-muted">动态</h3>
      <Timeline events={detail.events} />
      <CommentBox act={act} />
    </>
  )
}

type Halt = 'backlog' | 'blocked' | 'cancelled' | 'in_progress'
const HALTS: [Halt, string][] = [
  ['backlog', '放回 Backlog'],
  ['blocked', '受阻'],
  ['cancelled', '已取消'],
  ['in_progress', '改方向'],
]

/** 开始与叫停的按钮行（都不可用时不占位）+ 展开的叫停表单。 */
function Controls({ detail, act }: { detail: IssueDetail; act: (a: IssueAction) => Promise<unknown> }) {
  const { issue } = detail
  const { busy, error, run } = useAction()
  const [stopping, setStopping] = useState(false)
  const agentHasIt = issue.standing === 'working' || issue.standing === 'stalled' || issue.standing === 'waiting'
  // 已经不归它做了，它那个会话却还在跑
  const running = detail.workers.find((w) => w.current && (w.state.kind === 'running' || w.state.kind === 'waiting'))?.session ?? null
  const startable = issue.standing === 'parked' && issue.assignee?.agent != null
  return (
    <>
      <div className="flex flex-wrap items-center gap-2 empty:hidden">
        {startable && (
          <span className="flex items-center gap-2">
            <button type="button" disabled={busy} onClick={() => void run(() => act({ kind: 'start' }))} className={buttonCls('primary', 'sm')}>
              {busy ? <Spinner /> : <Play className="size-4" aria-hidden />}
              开始
            </button>
            <span className="text-xs text-muted">改成进行中，交给指派的 agent</span>
          </span>
        )}
        {agentHasIt && (
          <button type="button" onClick={() => setStopping(!stopping)} className={buttonCls('danger-soft', 'sm')}>
            <Square className="size-4" aria-hidden />
            叫停
          </button>
        )}
        {!agentHasIt && running !== null && (
          <button type="button" disabled={busy} onClick={() => void run(() => api.stop(running))} className={buttonCls('danger-soft', 'sm')}>
            <Square className="size-4" aria-hidden />
            停止会话
          </button>
        )}
      </div>
      {error !== null && <Alert>{error}</Alert>}
      {stopping && agentHasIt && <StopForm act={act} close={() => setStopping(false)} />}
    </>
  )
}

function StopForm({ act, close }: { act: (a: IssueAction) => Promise<unknown>; close: () => void }) {
  const [halt, setHalt] = useState<Halt>('backlog')
  const [message, setMessage] = useState('')
  const { busy, error, run } = useAction()
  const needsMessage = halt === 'in_progress'
  const ready = !needsMessage || message.trim() !== ''
  const submit = () => {
    if (!ready) return
    void run(async () => {
      await act({ kind: 'stop', status: halt, message: message.trim() === '' ? null : message.trim() })
      close()
    })
  }
  return (
    <Card>
      <div className="card__content flex flex-col gap-3">
        <p className="text-sm font-medium">叫停：停掉处理它的会话（连同开出的 thread），再改状态</p>
        <div className="flex flex-col gap-1">
          <span className="text-sm font-medium">叫停后改成</span>
          <Segmented<Halt> label="叫停后改成" value={halt} onChange={setHalt} options={HALTS} />
        </div>
        <Field label="留言（记成评论并交给指派的 agent，让它收尾或按新方向做）" hint={needsMessage ? '改方向必须留言，说清接下来做什么' : '可不填'}>
          <textarea rows={2} value={message} onChange={(e) => setMessage(e.target.value)} className={TEXTAREA} />
        </Field>
        {error !== null && <Alert>{error}</Alert>}
        <div className="flex gap-2">
          <button type="button" disabled={busy || !ready} onClick={submit} className={buttonCls('danger')}>
            {busy && <Spinner />}
            确认叫停
          </button>
          <button type="button" onClick={close} className={buttonCls('ghost')}>
            取消
          </button>
        </div>
      </div>
    </Card>
  )
}

function IssueLinkChip({ link }: { link: IssueLink }) {
  return (
    <Link to={{ page: 'issue', id: link.id }} className="flex items-center gap-1 text-accent" label={`#${link.id}（${STATUS[link.status]}）`}>
      <StatusDot status={link.status} />#{link.id}
    </Link>
  )
}

function Links({ detail }: { detail: IssueDetail }) {
  const waiting = detail.upstream.filter((l) => !finished(l.status)).map((l) => l.id)
  if (detail.upstream.length === 0 && detail.downstream.length === 0) return null
  return (
    <div className="flex flex-col gap-1 text-sm">
      {detail.upstream.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-muted">依赖</span>
          {detail.upstream.map((l) => (
            <IssueLinkChip key={l.id} link={l} />
          ))}
          <span className="text-muted">{waiting.length > 0 ? `等待 ${refs(waiting)} 完成` : '已全部完成'}</span>
        </div>
      )}
      {detail.downstream.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-muted">被依赖</span>
          {detail.downstream.map((l) => (
            <IssueLinkChip key={l.id} link={l} />
          ))}
        </div>
      )}
    </div>
  )
}

const WORK: Record<string, string> = { idle: '空闲', running: '处理中', waiting: '处理中', failed: '失败了' }

/** 关联会话：处理它的会话（工作状态，可换新会话接手），再列换下的会话。 */
function Sessions({ detail, act }: { detail: IssueDetail; act: (a: IssueAction) => Promise<unknown> }) {
  const { busy, error, run } = useAction()
  if (detail.workers.length === 0) return null
  const replace = (session: string, agent: string) => {
    if (!confirm(`让 ${agent} 换新会话接手？\n旧会话保留，在会话列表里还能打开、续写；这个 issue 以后的动态投给新会话。新会话不带旧会话的上下文，从描述和时间线接着做。`)) return
    void run(() => act({ kind: 'replace_session', session }))
  }
  const sorted = [...detail.workers].sort((a, b) => Number(b.current) - Number(a.current))
  return (
    <div className="flex flex-col gap-1 text-sm">
      <span className="text-muted">关联会话</span>
      {sorted.map(({ session, agent, current, state }) => {
        const idle = state.kind === 'idle' || state.kind === 'failed'
        return (
          <div key={session} className="flex flex-wrap items-center gap-x-2 gap-y-1">
            {!current && <span className="text-xs text-muted">已换下</span>}
            <Link to={{ page: 'session', id: session }} className="flex items-center gap-1 text-accent">
              <MessageSquare className="size-4" aria-hidden />
              {agent} 的会话
            </Link>
            <span className={`text-xs ${state.kind === 'failed' ? 'text-danger' : 'text-muted'}`}>{WORK[state.kind]}</span>
            {current && (
              <button
                type="button"
                disabled={busy || !idle}
                title={idle ? '旧会话保留可查，之后的动态投给一个不带旧上下文的新会话' : '会话在跑或在等，先叫停再换'}
                onClick={() => replace(session, agent)}
                className={buttonCls('secondary', 'sm')}
              >
                {busy ? <Spinner /> : <RefreshCw className="size-3.5" aria-hidden />}
                换新会话
              </button>
            )}
          </div>
        )
      })}
      {error !== null && <Alert>{error}</Alert>}
    </div>
  )
}

/** 指派给用户的 issue 在这里审核（通知上的「打回」点进来时聚焦理由）。 */
function Review({ act, focus }: { act: (a: IssueAction) => Promise<unknown>; focus: boolean }) {
  const [reason, setReason] = useState('')
  const { busy, error, run } = useAction()
  const sendBack = () => {
    if (busy || reason.trim() === '') return
    void run(async () => {
      await act({ kind: 'send_back', reason: reason.trim() })
      setReason('')
    })
  }
  return (
    <Card>
      <div className="card__content flex flex-col gap-2">
        <p className="text-sm font-medium">待你审核</p>
        <Field label="打回理由（记成评论，回到进行中并指派回交给你的 agent）">
          <textarea rows={2} autoFocus={focus} value={reason} onChange={(e) => setReason(e.target.value)} className={TEXTAREA} />
        </Field>
        {error !== null && <Alert>{error}</Alert>}
        <div className="flex gap-2">
          <button type="button" disabled={busy} onClick={() => void run(() => act({ kind: 'approve' }))} className={buttonCls()}>
            通过
          </button>
          <button type="button" disabled={busy || reason.trim() === ''} onClick={sendBack} className={buttonCls('danger-soft')}>
            打回
          </button>
        </div>
      </div>
    </Card>
  )
}

/** 这条动态发生在哪个会话：点开看过程。 */
function SourceSession({ session }: { session: string | null }) {
  if (session === null) return null
  return (
    <Link to={{ page: 'session', id: session }} label="打开做这件事的会话" className="flex shrink-0 items-center text-muted hover:text-accent">
      <MessageSquare className="size-3.5" aria-hidden />
    </Link>
  )
}

function Timeline({ events }: { events: IssueEvent[] }) {
  return (
    <ol className="flex flex-col gap-3">
      {events.map((e) => (
        // 有正文或附件的（评论、带附件的、出错的）显示成卡片，其余是一行
        <li key={e.id} className={e.body === null && e.files.length === 0 ? 'flex items-center gap-2 px-1 text-xs text-muted' : ''}>
          {e.body === null && e.files.length === 0 ? (
            <>
              <span aria-hidden className="size-1.5 shrink-0 rounded-full bg-muted" />
              <span className="font-medium text-foreground">{e.who}</span>
              <span className="min-w-0 break-words">{e.what}</span>
              <span className="ml-auto shrink-0">{time(e.at)}</span>
              <SourceSession session={e.session} />
            </>
          ) : (
            <Card>
              <div className="card__content flex flex-col gap-1 p-3">
                <div className="flex items-center gap-2 text-xs text-muted">
                  <span className="font-medium text-foreground">{e.who}</span>
                  <span>{e.what}</span>
                  <span>{time(e.at)}</span>
                  <SourceSession session={e.session} />
                </div>
                {e.body !== null && (e.said ? <Markdown text={e.body} /> : <pre className="max-h-60 overflow-auto text-xs whitespace-pre-wrap text-muted">{e.body}</pre>)}
                <Files files={e.files} />
              </div>
            </Card>
          )}
        </li>
      ))}
    </ol>
  )
}

/** 评论框：正文与附件至少有一样。 */
function CommentBox({ act }: { act: (a: IssueAction) => Promise<unknown> }) {
  const [text, setText] = useState('')
  const { files, setFiles, add, busy, error, run } = useUploads()
  const ready = (text.trim() !== '' || files.length > 0) && !busy
  const post = () => {
    if (!ready) return
    void run(async () => {
      await act({ kind: 'comment', text, files: files.map(({ hash, name }) => ({ hash, name })) })
      setText('')
      setFiles([])
    })
  }
  return (
    <Card>
      <div className="card__content flex flex-col gap-2">
        <Field label="评论">
          <textarea
            rows={3}
            value={text}
            placeholder="⌘↩ 发送"
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.nativeEvent.isComposing) {
                e.preventDefault()
                post()
              }
            }}
            onPaste={(e) => {
              if (e.clipboardData.files.length === 0) return
              e.preventDefault()
              add(e.clipboardData.files)
            }}
            className={TEXTAREA}
          />
        </Field>
        <Pending files={files} busy={busy} remove={(i) => setFiles(files.filter((_, j) => j !== i))} />
        {error !== null && <Alert>{error}</Alert>}
        <div className="flex items-center gap-2">
          <AttachButton add={add} busy={busy} />
          <button type="button" disabled={!ready} onClick={post} className={buttonCls()}>
            {busy && <Spinner />}
            发表评论
          </button>
        </div>
      </div>
    </Card>
  )
}

/** 编辑标题、正文与依赖：只提交改过的字段（编辑期间 agent 可能改了别的）。 */
function Editor({ detail, done }: { detail: IssueDetail; done: () => void }) {
  const { issue } = detail
  const [title, setTitle] = useState(issue.title)
  const [desc, setDesc] = useState(detail.description)
  const [deps, setDeps] = useState(issue.upstream.map((i) => `#${i}`).join(', '))
  const parsed = parseRefs(deps)
  const { busy, error, run } = useAction()
  const ready = title.trim() !== '' && parsed !== null
  const save = () => {
    if (!ready) return
    const edit: Record<string, unknown> = {}
    if (title.trim() !== issue.title) edit['title'] = title.trim()
    if (desc !== detail.description) edit['description'] = desc
    // 依赖按解析后的编号比较：只改了空格不算改过
    if (JSON.stringify(parsed) !== JSON.stringify(issue.upstream)) edit['upstream'] = parsed
    if (Object.keys(edit).length === 0) return done()
    void run(async () => {
      await api.actOnIssue(issue.id, { kind: 'edit', ...edit } as IssueAction)
      done()
    })
  }
  return (
    <Card>
      <div className="card__content flex flex-col gap-3">
        <Field label="标题">
          <input value={title} onChange={(e) => setTitle(e.target.value)} className={INPUT} />
        </Field>
        <Field label="描述（Markdown）">
          <textarea rows={8} value={desc} onChange={(e) => setDesc(e.target.value)} className={TEXTAREA} />
        </Field>
        <DepsField label="依赖的 issue（编号，逗号分隔；全部完成或取消后才交给被指派的 agent）" value={deps} onChange={setDeps} />
        {error !== null && <Alert>{error}</Alert>}
        <div className="flex gap-2">
          <button type="button" disabled={busy || !ready} onClick={save} className={buttonCls()}>
            {busy && <Spinner />}
            保存
          </button>
          <button type="button" onClick={done} className={buttonCls('ghost')}>
            取消
          </button>
        </div>
      </div>
    </Card>
  )
}

