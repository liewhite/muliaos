import { useEffect, useSyncExternalStore } from 'react'
import * as api from './api/client'
import type { Notice, Overview, Target } from './api/types'
import { Todos } from './card'
import { setBadge } from './device'
import { useFetched } from './feed'
import { type Route, routeOf, targetOf, url } from './route'
import { CheckCheck, ChevronRight } from 'lucide-react'
import { Markdown } from './markdown'
import { Page } from './shell'
import { Alert, buttonCls, Card, CenteredSpinner, EmptyHint, Link, time, useAction } from './ui'

/** 有没有指向它的未读通知。 */
export const isUnread = ({ unread }: Overview, target: Target) => unread.some((t) => same(t, target))

const same = (a: Target, b: Target) => JSON.stringify(a) === JSON.stringify(b)

function useVisible(): boolean {
  return useSyncExternalStore(
    (changed) => {
      document.addEventListener('visibilitychange', changed)
      return () => document.removeEventListener('visibilitychange', changed)
    },
    () => document.visibilityState === 'visible',
  )
}

/** 看着哪个页面，指向它的通知就标成已读；图标上的数跟着变。 */
export function useSeen(route: Route, overview: Overview | null) {
  const visible = useVisible()
  useEffect(() => {
    if (overview === null || !visible) return
    setBadge(overview.badge)
    const target = targetOf(route)
    // 没标成也不要紧，下次刷新时再来
    if (target !== null && isUnread(overview, target)) void api.readNotices({ kind: 'opened', target }).catch(() => {})
    // route 每次渲染都是新的，是不是同一个由地址说了算
  }, [url(route), overview, visible])
}

export function Notices({ overview, changes }: { overview: Overview; changes: number }) {
  const { value, error } = useFetched('notices', changes, api.notices)
  const { busy, error: trouble, run } = useAction()
  const newest = value?.[0]
  return (
    <Page
      title="通知"
      actions={
        newest !== undefined &&
        value?.some((n) => n.unread) === true && (
          <button type="button" disabled={busy} onClick={() => void run(() => api.readNotices({ kind: 'through', id: newest.id }))} className={buttonCls('ghost', 'sm')}>
            <CheckCheck className="size-4" aria-hidden />
            全部已读
          </button>
        )
      }
    >
      <Todos todos={overview.todos} handed={overview.handed} />
      {overview.todos.length + overview.handed.length > 0 && <div className="pt-2 text-sm font-medium text-muted">通知</div>}
      {(trouble ?? error) !== null && <Alert>{trouble ?? error}</Alert>}
      {value === null ? (
        error === null && <CenteredSpinner />
      ) : (
        <div className="flex flex-col gap-2">
          {value.length === 0 && <EmptyHint>没有通知</EmptyHint>}
          {value.map((notice) => (
            <Item key={notice.id} notice={notice} />
          ))}
        </div>
      )}
    </Page>
  )
}

/** 一条通知：指向别处的点开去那里；系统通知留在本页。 */
function Item({ notice: { title, body, at, target, unread } }: { notice: Notice }) {
  const linked = target.kind !== 'inbox'
  const card = (
    <Card className={linked ? 'transition-colors hover:bg-surface-hover' : ''}>
      <div className="card__content flex flex-row items-start gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 font-medium">
            {unread && (
              <span className="contents">
                <span aria-hidden className="size-2 shrink-0 rounded-full bg-accent" />
                <span className="sr-only">未读</span>
              </span>
            )}
            <span className="truncate">{title}</span>
          </div>
          {/* 正文常写成 Markdown；整张卡是链接时里面的链接点不了，点哪都去卡指的地方 */}
          <div className={`mt-1 max-h-40 overflow-hidden text-muted ${linked ? 'pointer-events-none' : ''}`}>
            <Markdown text={body} />
          </div>
          <div className="mt-1 text-xs text-muted">{time(at)}</div>
        </div>
        {linked && <ChevronRight className="mt-0.5 size-4 shrink-0 text-muted" aria-hidden />}
      </div>
    </Card>
  )
  if (!linked) return card
  return (
    <Link to={routeOf(target, false)} className="block">
      {card}
    </Link>
  )
}
