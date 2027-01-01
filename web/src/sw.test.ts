import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import { expect, test } from 'vitest'

type Shown = { title: string; options: { data: unknown; actions: { action: string }[]; tag: string } }
type Handler = (event: object) => void

/** 在假的浏览器里跑 public/sw.js。`windows`：开着的页面是不是看得见。 */
function worker({ windows = [] as DocumentVisibilityState[], approve = 204 } = {}) {
  const handlers = new Map<string, Handler>()
  const seen = { shown: [] as Shown[], badge: [] as number[], opened: [] as string[], focused: 0, stored: [] as unknown[], asked: [] as unknown[] }
  const focus = async () => void seen.focused++
  const self = {
    addEventListener: (name: string, handler: Handler) => handlers.set(name, handler),
    registration: { showNotification: async (title: string, options: Shown['options']) => void seen.shown.push({ title, options }) },
    clients: {
      matchAll: async () => windows.map((visibilityState) => ({ visibilityState, focused: false, focus })),
      openWindow: async (url: string) => void seen.opened.push(url),
    },
    caches: { open: async () => ({ put: async (_: string, r: Response) => void seen.stored.push(await r.json()) }) },
    navigator: { setAppBadge: async (n: number) => void seen.badge.push(n) },
    BroadcastChannel: class {
      postMessage() {}
      close() {}
    },
  }
  const fetch = async (url: string, { body }: { body: string }) => {
    seen.asked.push([url, JSON.parse(body)])
    return url.includes('issues') ? new Response(null, { status: approve }) : new Response('2')
  }
  runInNewContext(readFileSync('public/sw.js', 'utf8'), { self, fetch, Response })
  const fire = async (name: string, event: object) => {
    let done: unknown
    handlers.get(name)?.({ ...event, waitUntil: (work: unknown) => (done = work) })
    await done
  }
  return { seen, fire }
}

const issue = { kind: 'issue', id: 3 }
const review = { title: '待你审核', body: '看看', target: issue, review: true, badge: 4 }
const push = (payload: object) => ({ data: { json: () => payload } })
const click = (action: string) => ({ action, notification: { close() {}, data: { target: issue } } })

test('a review can be settled from the banner, anything else only opened', async () => {
  const { seen, fire } = worker()
  await fire('push', push(review))
  await fire('push', push({ ...review, review: false }))
  expect(seen.shown.map((s) => s.options.actions.map((a) => a.action))).toEqual([['approve', 'send_back'], []])
  expect(seen.badge).toEqual([4, 4])
})

test('a visible page keeps its own badge', async () => {
  const { seen, fire } = worker({ windows: ['hidden', 'visible'] })
  await fire('push', push(review))
  expect([seen.shown.length, seen.badge]).toEqual([1, []])
})

test('a click leaves word where to go, then brings up the app', async () => {
  const cold = worker()
  await cold.fire('notificationclick', click(''))
  expect(cold.seen.opened).toEqual(['/'])
  expect(cold.seen.stored).toMatchObject([{ target: issue, sendBack: false }])

  const open = worker({ windows: ['hidden'] })
  await open.fire('notificationclick', click('send_back'))
  expect([open.seen.opened, open.seen.focused]).toEqual([[], 1])
  expect(open.seen.stored).toMatchObject([{ target: issue, sendBack: true }])
})

test('approving stays in the background unless it fails', async () => {
  const good = worker()
  await good.fire('notificationclick', click('approve'))
  expect(good.seen.asked).toEqual([
    ['/api/issues/3', { kind: 'approve' }],
    ['/api/notices/read', { kind: 'opened', target: issue }],
  ])
  expect([good.seen.badge, good.seen.stored]).toEqual([[2], []])

  const late = worker({ approve: 400 })
  await late.fire('notificationclick', click('approve'))
  expect([late.seen.stored.length, late.seen.opened]).toEqual([1, ['/']])
})
