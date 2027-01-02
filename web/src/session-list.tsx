import { Hourglass, Inbox, MessageSquarePlus } from 'lucide-react'
import { type ReactNode, useState } from 'react'
import * as api from './api/client'
import type { Agent, Line, Overview, State } from './api/types'
import { useFetched } from './feed'
import { isUnread } from './notices'
import { originTag } from './origin'
import { useSettled } from './search'
import { Page } from './shell'
import { Alert, Avatar, CenteredSpinner, Chip, EmptyHint, IconBtn, LinkCard, relative, SearchBox, Spinner, useStored } from './ui'

/** 选中的 agent（编号；空是「全部」）跨刷新记住。 */
const OPENED = 'muliao.sessions.agent'

/** 会话列表（首页左列），像 Telegram 的文件夹栏：最左一竖列是「全部」和各 agent 的头像（角标显示运行、等待、未读），
 * 右边是选中项的会话列表。 */
export function SessionList({ overview, changes, shown }: { overview: Overview; changes: number; shown: string | null }) {
  const [opened, open] = useStored(OPENED, '')
  const agent = overview.agents.find((a) => a.id === opened) ?? null
  return (
    <div className="flex h-full min-w-0">
      <Rail overview={overview} chosen={agent?.id ?? ''} pick={open} />
      <div className="h-full min-w-0 flex-1">
        <SessionsOf key={agent?.id ?? ''} agent={agent} overview={overview} changes={changes} shown={shown} />
      </div>
    </div>
  )
}

type Work = State['kind']

/** 有运行中的就是运行中，其次等待。 */
const busier = (a: Work, b: Work): Work => (a === 'running' || b === 'running' ? 'running' : a === 'waiting' || b === 'waiting' ? 'waiting' : 'idle')

type Tile = { agent: Agent; work: Work; unread: number; last: number | null }

/** 竖栏里的 agent：要注意的（运行、等待或有未读）在前，其余按最近活动；都没会话的保持 agent 列表的顺序。 */
function tiles(overview: Overview): Tile[] {
  return overview.agents
    .map((agent, i) => {
      const mine = overview.sessions.filter((s) => s.agent === agent.id)
      const tile: Tile = {
        agent,
        work: mine.map((s) => s.state.kind).reduce(busier, 'idle'),
        unread: mine.filter((s) => isUnread(overview, { kind: 'session', id: s.id })).length,
        last: mine.length === 0 ? null : Math.max(...mine.map((s) => s.at)),
      }
      return { tile, i }
    })
    .sort((x, y) => {
      const notable = (t: Tile) => (t.work !== 'idle' || t.unread > 0 ? 0 : 1)
      return notable(x.tile) - notable(y.tile) || (y.tile.last ?? -Infinity) - (x.tile.last ?? -Infinity) || x.i - y.i
    })
    .map(({ tile }) => tile)
}

function RailItem({ selected, label, title, pick, children }: { selected: boolean; label: string; title?: string; pick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      onClick={pick}
      aria-pressed={selected}
      title={title}
      className={`flex w-full min-w-0 flex-col items-center gap-1 rounded-lg px-1 py-2 transition-colors ${selected ? 'bg-accent/10 text-accent' : 'hover:bg-surface-hover'}`}
    >
      <span className="relative">{children}</span>
      <span className="w-full truncate text-center text-[11px] leading-tight">{label}</span>
    </button>
  )
}

/** 最左的竖栏：「全部」加各 agent。 */
function Rail({ overview, chosen, pick }: { overview: Overview; chosen: string; pick: (agent: string) => void }) {
  return (
    <nav
      aria-label="按 agent 看会话"
      className="flex w-[4.5rem] shrink-0 flex-col gap-1 overflow-y-auto border-r border-separator bg-surface px-1 pt-[calc(env(safe-area-inset-top)+0.5rem)] pb-2"
    >
      <RailItem selected={chosen === ''} label="全部" pick={() => pick('')}>
        <span className="flex size-11 items-center justify-center rounded-full bg-default">
          <Inbox className="size-5" aria-hidden />
        </span>
      </RailItem>
      {tiles(overview).map(({ agent, work, unread }) => (
        <RailItem
          key={agent.id}
          selected={chosen === agent.id}
          label={agent.name}
          title={agent.description === '' ? agent.name : `${agent.name}：${agent.description}`}
          pick={() => pick(agent.id)}
        >
          <Avatar name={agent.name} who={agent.id} className="size-11 text-base" />
          {work === 'running' && (
            <span className="absolute -right-1 -bottom-1 flex rounded-full bg-surface p-0.5" aria-label="工作中">
              <Spinner accent />
            </span>
          )}
          {work === 'waiting' && <span className="absolute right-0 bottom-0 size-3 rounded-full bg-warning ring-2 ring-surface" aria-label="等待中" />}
          {unread > 0 && (
            <span
              className="absolute -top-1 -right-1.5 min-w-5 rounded-full bg-danger px-1 text-center text-[11px] leading-5 font-medium text-danger-foreground ring-2 ring-surface"
              aria-label={`${unread} 条未读`}
            >
              {unread > 99 ? '99+' : unread}
            </span>
          )}
        </RailItem>
      ))}
    </nav>
  )
}

/** 选中项的会话列表：「全部」时卡片带 agent 名；选了 agent 时标题是它的头像和名字，右上可和它开新会话。 */
function SessionsOf({ agent, overview, changes, shown }: { agent: Agent | null; overview: Overview; changes: number; shown: string | null }) {
  const [text, setText] = useState('')
  const q = useSettled(text.trim())
  const mine = (line: Line) => agent === null || line.agent === agent.id
  const card = (line: Line, excerpt?: string) => (
    <SessionCard key={line.id} line={line} excerpt={excerpt} withAgent={agent === null} agentModel={overview.agents.find((a) => a.id === line.agent)?.model} active={line.id === shown} unread={isUnread(overview, { kind: 'session', id: line.id })} />
  )
  const lines = overview.sessions.filter(mine)
  return (
    <Page
      title={
        agent === null ? (
          '会话'
        ) : (
          <span className="flex min-w-0 items-center gap-2">
            <Avatar name={agent.name} who={agent.id} className="size-7 text-sm" />
            <span className="truncate">{agent.name}</span>
          </span>
        )
      }
      actions={agent !== null && <IconBtn Icon={MessageSquarePlus} label="和它开新会话" to={{ page: 'new', agent: agent.id }} />}
    >
      <SearchBox label="搜索会话" value={text} placeholder="搜索标题或消息内容" onChange={setText} />
      {q === '' ? (
        <div className="flex flex-col gap-2">
          {lines.length === 0 && <EmptyHint>没有会话</EmptyHint>}
          {lines.map((line) => card(line))}
        </div>
      ) : (
        <Found q={q} changes={changes} mine={mine} card={card} />
      )}
    </Page>
  )
}

function Found({ q, changes, mine, card }: { q: string; changes: number; mine: (line: Line) => boolean; card: (line: Line, excerpt: string) => ReactNode }) {
  const { value, error } = useFetched(`search:${q}`, changes, () => api.findSessions(q))
  if (error !== null) return <Alert title="加载失败">{error}</Alert>
  if (value === null) return <CenteredSpinner />
  const found = value.sessions.filter(({ line }) => mine(line))
  return (
    <div className="flex flex-col gap-2">
      {found.length === 0 && <EmptyHint>没有匹配的会话</EmptyHint>}
      {found.map(({ line, excerpt }) => card(line, excerpt))}
      {value.more && <p className="p-2 text-center text-xs text-muted">只列了最近提到的 {value.sessions.length} 个，多写几个字缩小范围</p>}
    </div>
  )
}

/** 模型 `<服务商>:<模型名>` 只显示模型名。 */
const modelName = (m: string) => m.slice(m.indexOf(':') + 1)

const STATE_CARD: Record<Work, string> = {
  running: 'border-l-4 border-accent bg-accent/5',
  waiting: 'border-l-4 border-accent/40',
  idle: '',
  failed: '',
}

/** 一张会话卡片；`withAgent` 时（「全部」列表）带上 agent 名和它现在配置的模型。`agentModel`：归档的 agent 没有。 */
function SessionCard({ line, excerpt, withAgent, agentModel, active, unread }: { line: Line; excerpt?: string | undefined; withAgent: boolean; agentModel: string | undefined; active: boolean; unread: boolean }) {
  const work = line.state.kind
  return (
    <LinkCard to={{ page: 'session', id: line.id }} active={active} className={STATE_CARD[work]}>
      <div className="card__content flex flex-row items-center gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 font-medium">
            {work === 'running' && <Spinner accent />}
            {work === 'waiting' && (
              <span aria-label="等待中">
                <Hourglass className="size-4 shrink-0 text-muted" aria-hidden />
              </span>
            )}
            {unread && <span className="size-2 shrink-0 rounded-full bg-accent" aria-label="未读" />}
            <span className="truncate">{line.title}</span>
          </div>
          <div className="mt-1 flex flex-wrap gap-1.5">
            {withAgent && <Chip look="secondary">{line.agent_name}</Chip>}
            <Chip look="secondary">{originTag(line.from)}</Chip>
            {line.model !== null && (
              <span title={`建会话时指定的模型：${line.model}`} className="contents">
                <Chip tone="accent" className="shrink-0">
                  {modelName(line.model)}
                </Chip>
              </span>
            )}
            {line.model === null && withAgent && agentModel !== undefined && (
              <span title="跟 agent 配置走" className="shrink-0 self-center text-xs text-muted">
                {modelName(agentModel)}
              </span>
            )}
            {work === 'running' && <Chip tone="accent">运行中</Chip>}
            {work === 'waiting' && <Chip>等待中</Chip>}
            {work === 'failed' && <Chip tone="danger">失败</Chip>}
          </div>
          {excerpt !== undefined && <p className="mt-1 line-clamp-2 text-xs break-words text-muted">{excerpt}</p>}
        </div>
        <span className="shrink-0 text-xs text-muted">{relative(line.at)}</span>
      </div>
    </LinkCard>
  )
}
