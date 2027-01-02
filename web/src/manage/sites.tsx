import { useRef, useState } from 'react'
import * as api from '../api/client'
import type { SiteLasts } from '../api/types'
import { useFetched } from '../feed'
import { Copy, ExternalLink, RefreshCw, Share2 } from 'lucide-react'
import { Page } from '../shell'
import { Alert, buttonCls, Card, CardGrid, CenteredSpinner, Dialog, DialogBody, DialogHeader, DialogHeading, EmptyHint, GroupSection, IconBtn, Link, Missing, relative, useAction } from '../ui'
import type { Place } from './place'

/** 和服务端给页面的 CSP sandbox（web/raw.rs 的 site）一致：浏览器取两者的交集。 */
const SANDBOX = 'allow-scripts allow-forms allow-popups allow-modals allow-downloads'

const LASTS: [SiteLasts, string][] = [
  ['hour', '1 小时'],
  ['day', '1 天'],
  ['month', '1 个月'],
  ['forever', '永久'],
]

/** 「页面」：agent 在工作目录 site/<名>/ 下写的网页。列表是按 agent 分组的卡片网格；点开在 iframe 里全屏显示。
 * 页面在客户端机器上，列一次要去每台机器看一遍，所以只在打开和点刷新时取。 */
export function Sites({ at }: { at: Extract<Place, { kind: 'sites' | 'site' }> }) {
  if (at.kind === 'site') return <Site key={`${at.agent}/${at.name}`} agent={at.agent} name={at.name} />
  return <SiteList />
}

function SiteList() {
  const [turn, setTurn] = useState(0)
  const { value, error } = useFetched('sites', turn, api.sites)
  return (
    <Page title="页面" wide actions={<IconBtn Icon={RefreshCw} label="刷新" iconCls="size-4" onClick={() => setTurn(turn + 1)} />}>
      <div className="mx-auto flex w-full max-w-7xl flex-col gap-4 px-4 py-3">
        {error !== null && <Alert title={value === null ? '加载失败' : '重新加载失败，显示的是之前的内容'}>{error}</Alert>}
        {value === null ? (
          error === null && <CenteredSpinner />
        ) : value.every((g) => g.sites.length === 0 && g.error === null) ? (
          <EmptyHint>还没有页面：agent 在工作目录写 site/&lt;页面名&gt;/index.html 即出现在这里</EmptyHint>
        ) : (
          value
            .filter((g) => g.sites.length > 0 || g.error !== null)
            .map(({ agent, sites, error }) => (
              <GroupSection key={agent.agent} name={agent.name} count={sites.length}>
                {error !== null && <p className="pb-2 text-xs text-warning">{error}</p>}
                <CardGrid>
                  {sites.map(({ name, modified }) => (
                    <Link key={name} to={{ page: 'manage', at: { kind: 'site', agent: agent.agent ?? '', name } }} className="rounded-3xl outline-none focus-visible:ring-2 focus-visible:ring-accent">
                      <Card className="h-full gap-1 transition-shadow hover:shadow-md">
                        <div className="truncate font-medium">{name}</div>
                        <code className="truncate font-mono text-xs text-muted">site/{name}</code>
                        {modified !== null && <div className="text-xs text-muted">更新于 {relative(modified)}</div>}
                      </Card>
                    </Link>
                  ))}
                </CardGrid>
              </GroupSection>
            ))
        )}
      </div>
    </Page>
  )
}

function Site({ agent, name }: { agent: string; name: string }) {
  const { value, error } = useFetched(`site:${agent}/${name}`, 0, () => api.siteLink({ agent, site: name, lasts: 'day' }))
  const [turn, setTurn] = useState(0)
  const [sharing, share] = useState(false)
  return (
    <Page
      title={name}
      back={{ page: 'manage', at: { kind: 'sites' } }}
      wide
      actions={
        <>
          <IconBtn Icon={RefreshCw} label="刷新" iconCls="size-4" onClick={() => setTurn(turn + 1)} />
          <IconBtn Icon={Share2} label="分享" iconCls="size-4" onClick={() => share(true)} />
          {value !== null && (
            <a href={value.url} target="_blank" rel="noreferrer" aria-label="新窗口打开" title="新窗口打开" className={buttonCls('ghost', 'sm', true)}>
              <ExternalLink className="size-4" aria-hidden />
            </a>
          )}
        </>
      }
    >
      {sharing && <Share agent={agent} name={name} close={() => share(false)} />}
      {value === null ? (
        <Missing error={error} />
      ) : (
        <iframe key={turn} src={value.url} title={name} sandbox={SANDBOX} referrerPolicy="no-referrer" className="block h-full w-full border-0 bg-white" />
      )}
    </Page>
  )
}

/** 分享弹窗：选有效期生成不要登录的链接。 */
function Share({ agent, name, close }: { agent: string; name: string; close: () => void }) {
  const [lasts, setLasts] = useState<SiteLasts | null>(null)
  const [url, setUrl] = useState<string | null>(null)
  const [copied, setCopied] = useState(false)
  const box = useRef<HTMLInputElement>(null)
  const { busy, error, run } = useAction()
  const make = (l: SiteLasts) =>
    void run(async () => {
      setLasts(l)
      const link = await api.siteLink({ agent, site: name, lasts: l })
      setUrl(location.origin + link.url)
      setCopied(false)
    })
  const copy = async () => {
    // 不是 HTTPS 时浏览器不给剪贴板，选中了让用户自己复制
    box.current?.select()
    await navigator.clipboard?.writeText(url ?? '').then(() => setCopied(true), () => undefined)
  }
  return (
    <Dialog onClose={close} label="分享页面" size="md">
      <DialogHeader>
        <DialogHeading>分享 {name}</DialogHeading>
      </DialogHeader>
      <DialogBody className="flex flex-col gap-3">
        <p className="text-sm text-muted">拿到链接的人不用登录就能打开，到期后失效；到期前不能单独作废。</p>
        <div className="flex flex-wrap gap-2">
          {LASTS.map(([l, label]) => (
            <button key={l} type="button" disabled={busy} data-selected={lasts === l} onClick={() => make(l)} className={buttonCls('secondary', 'sm')}>
              {label}
            </button>
          ))}
        </div>
        {url !== null && (
          <div className="flex flex-col gap-2">
            <input ref={box} readOnly aria-label="链接" value={url} onFocus={(e) => e.target.select()} className="input input--secondary input--full-width font-mono text-xs" />
            <div className="flex justify-end">
              <button type="button" onClick={() => void copy()} className={buttonCls('primary', 'sm')}>
                <Copy className="size-4" aria-hidden />
                {copied ? '已复制' : '复制链接'}
              </button>
            </div>
          </div>
        )}
        {error !== null && <Alert>{error}</Alert>}
      </DialogBody>
    </Dialog>
  )
}
