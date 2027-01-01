import { useEffect, useSyncExternalStore } from 'react'
import * as api from './api/client'
import type { Notice, Overview, Target } from './api/types'
import { Todos } from './card'
import { setBadge } from './device'
import { useFetched } from './feed'
import { type Route, routeOf, targetOf, url } from './route'
import { Alert, Link, Missing, Nothing, time, useAction } from './ui'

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

export function Dot() {
  return <span role="img" aria-label="未读" className="size-2 shrink-0 self-center rounded-full bg-accent" />
}

export function Notices({ overview, changes }: { overview: Overview; changes: number }) {
  const { value, error } = useFetched('notices', changes, api.notices)
  const { busy, error: trouble, run } = useAction()
  const newest = value?.[0]
  if (value === null) return <Missing error={error} />
  return (
    <main className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto flex max-w-3xl flex-col gap-3 px-4 py-5">
        <Todos todos={overview.todos} />
        <div className="flex min-h-8 items-center justify-between gap-2">
          <h1 className="text-lg font-medium">通知</h1>
          {newest !== undefined && value.some((n) => n.unread) && (
            <button type="button" disabled={busy} onClick={() => void run(() => api.readNotices({ kind: 'through', id: newest.id }))} className="button button--ghost button--sm">
              全部已读
            </button>
          )}
        </div>
        {(trouble ?? error) !== null && <Alert>{trouble ?? error}</Alert>}
        {value.length === 0 && <Nothing>还没有通知</Nothing>}
        <ul className="flex flex-col gap-2">
          {value.map((notice) => (
            <li key={notice.id}>
              <Item notice={notice} />
            </li>
          ))}
        </ul>
      </div>
    </main>
  )
}

const CARD = 'block rounded-2xl bg-surface px-4 py-3 shadow-sm'

function Item({ notice: { title, body, at, target, unread } }: { notice: Notice }) {
  const content = (
    <>
      <span className="flex items-baseline gap-2">
        {unread && <Dot />}
        <span className={`min-w-0 break-words text-sm ${unread ? 'font-medium' : ''}`}>{title}</span>
        <span className="ml-auto shrink-0 text-xs text-muted">{time(at)}</span>
      </span>
      <span className="mt-1 line-clamp-6 text-sm break-words whitespace-pre-wrap text-muted">{body}</span>
    </>
  )
  if (target.kind === 'inbox') return <div className={CARD}>{content}</div>
  return (
    <Link to={routeOf(target, false)} className={`${CARD} hover:bg-surface-hover`}>
      {content}
    </Link>
  )
}
