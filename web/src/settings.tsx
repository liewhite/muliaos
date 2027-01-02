import { BellRing, LogOut, ShieldCheck, SunMoon, Trash2 } from 'lucide-react'
import { type ReactNode, useEffect, useState } from 'react'
import * as api from './api/client'
import { setBadge, type Standing, standing, subscribe, unsubscribe } from './device'
import { useFetched } from './feed'
import { Page } from './shell'
import { Alert, buttonCls, Card, Chip, IconBtn, Missing, Segmented, Spinner, time, useAction } from './ui'

export function Settings({ signedOut, changes }: { signedOut: () => void; changes: number }) {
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
      <Grants changes={changes} />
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

/** skill 脚本的「始终允许」：在审批处点「始终允许」记下的，逐条可收回（收回后同样的执行重新要批准）。 */
function Grants({ changes }: { changes: number }) {
  const { value, error } = useFetched('grants', changes, api.grants)
  const action = useAction()
  const revoke = (id: number) => {
    if (confirm('收回这条始终允许？\n以后同样的执行重新要你批准。')) void action.run(() => api.actOnResource({ kind: 'revoke_grant', id }))
  }
  return (
    <Section
      Icon={ShieldCheck}
      title="始终允许的脚本"
      description="同一个 agent 以同样的参数和 secret 运行同一个脚本、且 skill 里除 SKILL.md 外的文件没变时，不再问你。"
      footer={
        <div className="card__content flex flex-col gap-2">
          {action.error !== null && <Alert>{action.error}</Alert>}
          {value === null ? (
            <Missing error={error} />
          ) : value.length === 0 ? (
            <p className="text-sm text-muted">没有</p>
          ) : (
            <ul className="flex flex-col divide-y divide-separator">
              {value.map((g) => (
                <li key={g.id} className="flex items-start gap-2 py-2">
                  <div className="flex min-w-0 flex-1 flex-col gap-0.5 text-sm">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <Chip tone="accent">{g.agent.name}</Chip>
                      <span className="font-mono break-all">
                        {g.skill}/{g.script}
                      </span>
                      {!g.current && <Chip tone="warning">skill 已改，不再生效</Chip>}
                    </div>
                    <span className="font-mono text-xs break-all">
                      {g.args.length === 0 ? '（无参数）' : g.args.map((a) => JSON.stringify(a)).join(' ')}
                      {g.secrets.length > 0 && ` · secrets: ${g.secrets.join(', ')}`}
                    </span>
                    <span className="text-xs text-muted">{time(g.at)} 允许</span>
                  </div>
                  <IconBtn Icon={Trash2} label="收回" iconCls="size-4" disabled={action.busy} onClick={() => revoke(g.id)} />
                </li>
              ))}
            </ul>
          )}
        </div>
      }
    />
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
