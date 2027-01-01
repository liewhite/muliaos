import * as api from './api/client'
import { Unable } from './api/client'

/** 这台设备收不收得到推送。 */
export type Standing =
  | 'insecure'
  | 'unsupported'
  /** iOS 要先添加到主屏幕 */
  | 'install'
  | 'denied'
  | 'off'
  | 'on'

export async function standing(): Promise<Standing> {
  if (!isSecureContext) return 'insecure'
  if (!('serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window)) {
    return /iPad|iPhone|iPod/.test(navigator.userAgent) ? 'install' : 'unsupported'
  }
  if (Notification.permission === 'denied') return 'denied'
  return Notification.permission === 'granted' && (await subscription()) !== null ? 'on' : 'off'
}

/** 不用 `serviceWorker.ready`：没注册成的话它永远等不到。 */
async function subscription(): Promise<PushSubscription | null> {
  return (await (await navigator.serviceWorker?.getRegistration())?.pushManager?.getSubscription()) ?? null
}

/** 开启，或丢掉旧的重新订阅。要在点击里调：浏览器只在这时肯问用户。 */
export async function subscribe() {
  if ((await Notification.requestPermission()) !== 'granted') throw new Unable('没有允许通知，到系统或浏览器的设置里打开')
  const key = await serverKey()
  if (key === null) throw new Unable('服务端没有配置 [push]，不能推送')
  await renew(key)
}

async function renew(key: string) {
  await register()
  const { pushManager } = await navigator.serviceWorker.ready
  await (await pushManager.getSubscription())?.unsubscribe()
  const made = await pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key }).catch((e: unknown) => {
    throw new Unable(`浏览器没有订阅成：${e instanceof Error ? e.message : String(e)}`)
  })
  await report(made)
}

/** 告诉服务端往这里推。 */
async function report(made: PushSubscription) {
  const { endpoint, keys } = made.toJSON()
  if (endpoint === undefined || keys?.['p256dh'] === undefined || keys['auth'] === undefined) throw new Unable('浏览器给的订阅缺少密钥')
  await api.registerDevice({ endpoint, p256dh: keys['p256dh'], auth: keys['auth'] })
}

const serverKey = async () => (await api.pushKey()).key

/** 登录之后：订阅过的重新报一次（换了登录、浏览器换了地址），平台的密钥换过就重新订阅。 */
export async function sync() {
  if (!('serviceWorker' in navigator)) return
  await register()
  const made = await subscription()
  if (made === null) return
  const key = await serverKey()
  if (key === null) return
  await (base64url(made.options.applicationServerKey) === key ? report(made) : renew(key))
}

const register = () => navigator.serviceWorker.register('/sw.js')

function base64url(bytes: ArrayBuffer | null): string {
  const text = String.fromCharCode(...new Uint8Array(bytes ?? new ArrayBuffer()))
  return btoa(text).replaceAll('+', '-').replaceAll('/', '_').replaceAll('=', '')
}

/** 退出登录时。服务端那边随登录一起删，这边没取消成也不会再收到。 */
export async function unsubscribe() {
  await subscription()
    .then((made) => made?.unsubscribe())
    .catch((e: unknown) => console.error('could not unsubscribe', e))
}

/** 应用图标上的数。 */
export function setBadge(count: number) {
  // 没装到主屏幕、没给通知权限时不让设，不要紧
  if ('setAppBadge' in navigator) void navigator.setAppBadge(count).catch(() => {})
}
