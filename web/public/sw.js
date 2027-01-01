// 收推送、处理点击。不做离线缓存：页面总从服务端拿最新的。推来的内容由服务端 notices/push.rs 的 Payload 定。

self.addEventListener('install', () => self.skipWaiting())
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()))

self.addEventListener('push', (event) => event.waitUntil(show(event.data.json())))

self.addEventListener('notificationclick', (event) => {
  event.notification.close()
  const { target } = event.notification.data
  event.waitUntil(event.action === 'approve' ? approve(target) : open(target, event.action === 'send_back'))
})

async function show({ title, body, target, review, badge }) {
  // 每条都要显示，正看着也一样：iOS 收了推送不显示，会把订阅收回
  await self.registration.showNotification(title, {
    body,
    icon: '/icon-192.png',
    // 同一个页面的，新的换掉旧的，但照样响
    tag: JSON.stringify(target),
    renotify: true,
    data: { target },
    // iOS 不显示按钮，点开就是那个 issue
    actions: review
      ? [
          { action: 'approve', title: '通过' },
          { action: 'send_back', title: '打回' },
        ]
      : [],
  })
  // 正看着的页面自己会按最新的数改，推送可能晚到
  const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true })
  if (!windows.some((w) => w.visibilityState === 'visible')) await setBadge(badge)
}

async function setBadge(count) {
  if ('setAppBadge' in self.navigator) await self.navigator.setAppBadge(count).catch(() => {})
}

// 要打开什么先存下，再叫页面来取（src/arrivals.ts）。iOS 主屏应用冷启动只打开首页，挂起时收不到消息，开着时也可能列不出它的窗口，
// 所以不靠 openWindow 的地址，也不靠消息送到。
async function open(target, sendBack) {
  const pending = await self.caches.open('muliao-arrival')
  await pending.put('/arrival', new Response(JSON.stringify({ target, sendBack, at: Date.now() })))
  const channel = new self.BroadcastChannel('muliao-arrival')
  channel.postMessage(null)
  channel.close()
  const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true })
  const shown = windows.find((w) => w.focused) ?? windows.find((w) => w.visibilityState === 'visible') ?? windows[0]
  // 有的平台不许聚焦，点通知时系统本来就会把应用切到前台
  await (shown === undefined ? self.clients.openWindow('/') : shown.focus()).catch(() => {})
}

async function approve(target) {
  const post = (path, body) =>
    fetch(`/api/${path}`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) })
  const done = await post(`issues/${target.id}`, { kind: 'approve' }).catch(() => null)
  // 没成（登录过期、已经处理过、断网）就打开它，在页面上看原因
  if (!done?.ok) return open(target, false)
  const read = await post('notices/read', { kind: 'opened', target }).catch(() => null)
  if (read?.ok) await setBadge(await read.json())
}
