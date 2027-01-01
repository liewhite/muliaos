import { useSyncExternalStore } from 'react'
import * as manage from './manage/place'

export type Route =
  | { page: 'home' | 'new' | 'issues' | 'graph' | 'newIssue' | 'triggers' | 'newTrigger' }
  | { page: 'session' | 'trigger'; id: string }
  | { page: 'issue'; id: number }
  | { page: 'manage'; at: manage.Place }

const PLAIN = {
  home: '/',
  new: '/new',
  issues: '/issues',
  graph: '/issues/graph',
  newIssue: '/issues/new',
  triggers: '/triggers',
  newTrigger: '/triggers/new',
} as const

export function parse(path: string): Route {
  for (const page of Object.keys(PLAIN) as (keyof typeof PLAIN)[]) if (PLAIN[page] === path) return { page }
  if (path.startsWith('/manage/')) return { page: 'manage', at: manage.parse(path.slice('/manage/'.length)) }
  const [, kind, id] = /^\/(s|triggers)\/([0-9a-f-]{36})$/.exec(path) ?? []
  if (id !== undefined) return { page: kind === 's' ? 'session' : 'trigger', id }
  const issue = /^\/issues\/(\d{1,15})$/.exec(path)?.[1]
  return issue === undefined ? { page: 'home' } : { page: 'issue', id: Number(issue) }
}

export function url(route: Route): string {
  switch (route.page) {
    case 'session':
      return `/s/${route.id}`
    case 'issue':
      return `/issues/${route.id}`
    case 'trigger':
      return `/triggers/${route.id}`
    case 'manage':
      return `/manage/${manage.path(route.at)}`
    default:
      return PLAIN[route.page]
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
