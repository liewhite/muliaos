import type { Target } from './api/types'
import { go, routeOf } from './route'

/** 点通知要打开什么：service worker（public/sw.js）存下，开着的页面来取。两边用的名字要一样。 */
const PLACE = 'muliao-arrival'
/** 点了这么久还没取走，就不再跳了 */
const STALE = 2 * 60_000

type Arrival = { target: Target; sendBack: boolean; at: number }

async function take() {
  // 后台的标签页也听得到，别让它抢走
  if (document.visibilityState !== 'visible') return
  const pending = await caches.open(PLACE)
  const found = await pending.match('/arrival')
  // 几个页面同时来取，只有删掉了的那个算
  if (found === undefined || !(await pending.delete('/arrival'))) return
  const { target, sendBack, at } = (await found.json()) as Arrival
  if (Date.now() - at < STALE) go(routeOf(target, sendBack))
}

/** 从现在起，点了通知就跳过去；打开应用之前点的也算。 */
export function followNotifications() {
  // 不是 HTTPS 或 localhost 就没有它们，也就没有推送
  if (!('serviceWorker' in navigator) || !('caches' in window)) return
  const look = () => void take().catch((e: unknown) => console.error('could not open what the notification points to', e))
  new BroadcastChannel(PLACE).addEventListener('message', look)
  document.addEventListener('visibilitychange', look)
  addEventListener('focus', look)
  look()
}
