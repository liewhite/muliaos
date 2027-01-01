import { type ReactNode, useEffect, useState } from 'react'
import * as api from './api/client'
import { setBadge, type Standing, standing, subscribe, unsubscribe } from './device'
import { Alert, Spinner, useAction } from './ui'

export function Settings({ signedOut }: { signedOut: () => void }) {
  const { busy, error, run } = useAction()
  const leave = () =>
    void run(async () => {
      // 服务端随登录一起忘掉这台设备；先取消，登录失效后页面就走了
      await unsubscribe()
      await api.logout()
      setBadge(0)
      signedOut()
    })
  return (
    <main className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto flex max-w-3xl flex-col gap-4 px-4 py-5">
        <h1 className="text-lg font-medium">设置</h1>
        <Push />
        {/* 脚本「始终允许」的列表放在这里 */}
        <Section title="登录">
          {error !== null && <Alert>{error}</Alert>}
          <button type="button" disabled={busy} onClick={leave} className="button button--danger-soft button--sm self-start">
            退出登录
          </button>
          <p className="text-xs text-muted">这台设备的推送也一起取消。</p>
        </Section>
      </div>
    </main>
  )
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-3 rounded-2xl bg-surface px-4 py-3 shadow-sm">
      <h2 className="text-sm font-medium">{title}</h2>
      {children}
    </section>
  )
}

const SAYS: Record<Standing, string> = {
  insecure: '经 HTTPS 打开才能收推送。',
  unsupported: '这个浏览器收不了推送。',
  install: '先点「分享」里的「添加到主屏幕」，再从主屏幕打开，才能收推送。',
  denied: '通知被禁止了，到系统或浏览器的设置里允许。',
  off: '这台设备还没开推送。',
  on: '这台设备在收推送。',
}

function Push() {
  const [now, setNow] = useState<Standing | null>(null)
  const [sent, setSent] = useState(false)
  const { busy, error, run } = useAction()
  const look = async () => setNow(await standing())
  useEffect(() => void look(), [])
  const turnOn = () =>
    void run(async () => {
      try {
        await subscribe()
      } finally {
        await look()
      }
    })
  const test = () =>
    void run(async () => {
      setSent(false)
      await api.testPush()
      setSent(true)
    })
  return (
    <Section title="推送">
      <p className="text-sm text-muted">{now === null ? <Spinner /> : SAYS[now]}</p>
      {error !== null && <Alert>{error}</Alert>}
      <div className="flex flex-wrap gap-2">
        {(now === 'off' || now === 'on') && (
          <button type="button" disabled={busy} onClick={turnOn} className={`button button--sm ${now === 'off' ? 'button--primary' : 'button--secondary'}`}>
            {now === 'off' ? '开启推送' : '重新订阅'}
          </button>
        )}
        <button type="button" disabled={busy} onClick={test} className="button button--secondary button--sm">
          发测试通知
        </button>
      </div>
      {sent && <p className="text-xs text-muted">发出了：开了推送的设备都会收到，通知页里也有一条。</p>}
    </Section>
  )
}
