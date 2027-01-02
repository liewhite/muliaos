import { BellRing, LogOut, SunMoon } from 'lucide-react'
import { type ReactNode, useEffect, useState } from 'react'
import * as api from './api/client'
import { setBadge, type Standing, standing, subscribe, unsubscribe } from './device'
import { Page } from './shell'
import { Alert, buttonCls, Card, Segmented, Spinner, useAction } from './ui'

export function Settings({ signedOut }: { signedOut: () => void }) {
  const { busy, error, run } = useAction()
  const leave = () => {
    if (!confirm('退出登录？\n这台设备的推送也一起取消。')) return
    void run(async () => {
      // 服务端随登录一起忘掉这台设备；先取消，登录失效后页面就走了
      await unsubscribe()
      await api.logout()
      setBadge(0)
      signedOut()
    })
  }
  return (
    <Page title="设置">
      <Theme />
      <Push />
      {error !== null && <Alert>{error}</Alert>}
      <div>
        <button type="button" disabled={busy} onClick={leave} className={buttonCls('danger-soft')}>
          <LogOut className="size-4" aria-hidden />
          退出登录
        </button>
      </div>
    </Page>
  )
}

function Section({ Icon, title, description, footer }: { Icon: typeof SunMoon; title: string; description: ReactNode; footer?: ReactNode }) {
  return (
    <Card>
      <div className="card__header">
        <div className="card__title flex items-center gap-2">
          <Icon className="size-4" aria-hidden />
          {title}
        </div>
        <div className="card__description">{description}</div>
      </div>
      {footer}
    </Card>
  )
}

type Choice = 'system' | 'light' | 'dark'
const THEME = 'muliao.theme'

/** 深浅色：存在本设备，各设备各设各的。首屏前由 public/theme.js 按它定下。 */
function Theme() {
  const [choice, setChoice] = useState<Choice>(() => {
    const had = localStorage.getItem(THEME)?.toLowerCase()
    return had === 'light' || had === 'dark' ? had : 'system'
  })
  const pick = (c: Choice) => {
    if (c === 'system') localStorage.removeItem(THEME)
    else localStorage.setItem(THEME, c)
    setChoice(c)
    ;(window as unknown as { muliaoTheme?: () => void }).muliaoTheme?.()
  }
  return (
    <Section
      Icon={SunMoon}
      title="主题"
      description="只对本设备生效。"
      footer={
        <div className="card__content">
          <Segmented<Choice>
            label="主题"
            value={choice}
            onChange={pick}
            options={[
              ['system', '跟随系统'],
              ['light', '浅色'],
              ['dark', '深色'],
            ]}
          />
        </div>
      }
    />
  )
}

const SAYS: Record<Standing, string> = {
  insecure: '经 HTTPS 打开才能收推送。',
  unsupported: '此浏览器不支持推送通知。',
  install: 'iOS 需要先用 Safari「分享 → 添加到主屏幕」，再从主屏幕图标打开本应用，才能开启推送。',
  denied: '通知权限已被拒绝，请在系统设置中为本应用开启通知。',
  off: '尚未开启推送。',
  on: '推送已开启。',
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
    <Section
      Icon={BellRing}
      title="推送通知"
      description={now === null ? '正在读取推送状态…' : SAYS[now]}
      footer={
        <>
          {(error !== null || sent) && (
            <div className="card__content">
              {error !== null && <Alert>{error}</Alert>}
              {sent && <p className="text-xs text-muted">测试通知已发出：开了推送的设备都会收到，通知页里也有一条。</p>}
            </div>
          )}
          {(now === 'off' || now === 'on') && (
            <div className="card__footer flex gap-2">
              <button type="button" disabled={busy} onClick={turnOn} className={buttonCls('primary', 'sm')}>
                {busy && <Spinner />}
                {now === 'off' ? '开启推送' : '重新订阅本设备'}
              </button>
              {now === 'on' && (
                <button type="button" disabled={busy} onClick={test} className={buttonCls('secondary', 'sm')}>
                  发送测试通知
                </button>
              )}
            </div>
          )}
        </>
      }
    />
  )
}
