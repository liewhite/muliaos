import { useSyncExternalStore } from 'react'
import type { Target } from './api/types'
import * as manage from './manage/place'

export type Route =
  | { page: 'home' | 'new' | 'issues' | 'graph' | 'newIssue' | 'triggers' | 'newTrigger' | 'notices' | 'history' | 'usage' | 'settings' }
  | { page: 'session' | 'trigger'; id: string }
  /** 和哪个 agent 开（不给就按默认的选） */
  | { page: 'new'; agent: string }
  /** `sendBack`：一进来就写打回的理由 */
  | { page: 'issue'; id: number; sendBack?: true }
  | { page: 'manage'; at: manage.Place }

const PLAIN = {
  home: '/',
  new: '/new',
  issues: '/issues',
  graph: '/issues/graph',
  newIssue: '/issues/new',
  triggers: '/triggers',
  newTrigger: '/triggers/new',
  notices: '/notices',
  settings: '/settings',
  history: '/history',
  usage: '/usage',
} as const

export function parse(path: string): Route {
  for (const page of Object.keys(PLAIN) as (keyof typeof PLAIN)[]) if (PLAIN[page] === path) return { page }
  if (path.startsWith('/manage/')) return { page: 'manage', at: manage.parse(path.slice('/manage/'.length)) }
  const [, agent] = /^\/new\/([^/]+)$/.exec(path) ?? []
  if (agent !== undefined) return { page: 'new', agent: decodeURIComponent(agent) }
  const [, kind, id] = /^\/(s|triggers)\/([0-9a-f-]{36})$/.exec(path) ?? []
  if (id !== undefined) return { page: kind === 's' ? 'session' : 'trigger', id }
  const [, issue, sendBack] = /^\/issues\/(\d{1,15})(\/send-back)?$/.exec(path) ?? []
  if (issue === undefined) return { page: 'home' }
  return { page: 'issue', id: Number(issue), ...(sendBack !== undefined && { sendBack: true }) }
}

export function url(route: Route): string {
  switch (route.page) {
    case 'session':
      return `/s/${route.id}`
    case 'issue':
      return `/issues/${route.id}${route.sendBack === true ? '/send-back' : ''}`
    case 'trigger':
      return `/triggers/${route.id}`
    case 'new':
      return 'agent' in route ? `/new/${encodeURIComponent(route.agent)}` : PLAIN.new
    case 'manage':
      return `/manage/${manage.path(route.at)}`
    default:
      return PLAIN[route.page]
  }
}

/** 这个页面是通知指向的哪一个；没有通知会指向它就是 null。 */
export function targetOf(route: Route): Target | null {
  switch (route.page) {
    case 'session':
    case 'trigger':
      return { kind: route.page, id: route.id }
    case 'issue':
      return { kind: 'issue', id: route.id }
    case 'notices':
      return { kind: 'inbox' }
    default:
      return null
  }
}

/** 点开通知去哪。 */
export function routeOf(target: Target, sendBack: boolean): Route {
  switch (target.kind) {
    case 'session':
    case 'trigger':
      return { page: target.kind, id: target.id }
    case 'issue':
      return { page: 'issue', id: target.id, ...(sendBack && { sendBack: true }) }
    case 'inbox':
      return { page: 'notices' }
  }
}

const moved = new EventTarget()

export function go(route: Route, how: 'push' | 'replace' = 'push') {
  if (how === 'push') history.pushState(null, '', url(route))
  else history.replaceState(null, '', url(route))
  moved.dispatchEvent(new window.Event('moved'))
}

export function useRoute(): Route {
  const path = useSyncExternalStore(
    (changed) => {
      moved.addEventListener('moved', changed)
      addEventListener('popstate', changed)
      return () => {
        moved.removeEventListener('moved', changed)
        removeEventListener('popstate', changed)
      }
    },
    () => location.pathname,
  )
  return parse(path)
}
