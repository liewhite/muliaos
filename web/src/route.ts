import { useSyncExternalStore } from 'react'

export type Route = { page: 'home' } | { page: 'new' } | { page: 'session'; id: string }

export function parse(path: string): Route {
  if (path === '/new') return { page: 'new' }
  const id = /^\/s\/([0-9a-f-]{36})$/.exec(path)?.[1]
  return id === undefined ? { page: 'home' } : { page: 'session', id }
}

export function url(route: Route): string {
  switch (route.page) {
    case 'home':
      return '/'
    case 'new':
      return '/new'
    case 'session':
      return `/s/${route.id}`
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
