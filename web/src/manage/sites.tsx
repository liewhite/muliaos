import { useRef, useState } from 'react'
import * as api from '../api/client'
import type { SiteLasts } from '../api/types'
import { useFetched } from '../feed'
import { Alert, Missing, Nothing, Panes, Select, time, useAction } from '../ui'
import { Button, Row, To } from './parts'
import type { Place } from './place'

/** 和服务端给页面的 CSP sandbox（web/raw.rs 的 site）一致：浏览器取两者的交集。 */
const SANDBOX = 'allow-scripts allow-forms allow-popups allow-modals allow-downloads'

const LASTS: [SiteLasts, string][] = [
  ['hour', '1 小时'],
  ['day', '1 天'],
  ['month', '1 个月'],
  ['forever', '永久'],
]

/** 页面在客户端机器上，列一次要去每台机器看一遍，所以只在打开和点刷新时取。 */
export function Sites({ at }: { at: Extract<Place, { kind: 'sites' | 'site' }> }) {
  const [turn, setTurn] = useState(0)
  const { value, error } = useFetched('sites', turn, api.sites)
  const list = (
    <>
      <div className="flex items-center justify-between px-4 py-3">
        <h1 className="text-sm font-medium">agent 写的网页</h1>
        <Button onClick={() => setTurn(turn + 1)}>刷新</Button>
      </div>
      {error !== null && <Alert>{error}</Alert>}
      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-4">
        {value === null && error === null && <Missing error={null} />}
        {value?.length === 0 && <p className="p-4 text-center text-sm text-muted">还没有页面。agent 在工作目录写 site/页面名/index.html 就会出现在这里</p>}
        {value?.map(({ agent, sites, error }) => (
          <section key={agent.agent}>
            <h2 className="px-2.5 pt-3 pb-1 text-xs text-muted">{agent.name}</h2>
            {error !== null && <p className="px-2.5 text-xs text-warning">{error}</p>}
            {sites.map(({ name, modified }) => (
              <Row
                key={name}
                at={{ kind: 'site', agent: agent.agent ?? '', name }}
                active={at.kind === 'site' && at.agent === agent.agent && at.name === name}
                title={name}
                about={modified === null ? '' : `${time(modified)} 更新`}
              />
            ))}
          </section>
        ))}
      </div>
    </>
  )
  return (
    <Panes label="页面" list={list} open={at.kind !== 'sites'}>
      {at.kind === 'sites' ? <Nothing>选一个页面打开</Nothing> : <Site key={`${at.agent}/${at.name}`} agent={at.agent} name={at.name} />}
    </Panes>
  )
}

function Site({ agent, name }: { agent: string; name: string }) {
  const { value, error } = useFetched(`site:${agent}/${name}`, 0, () => api.siteLink({ agent, site: name, lasts: 'day' }))
  const [turn, setTurn] = useState(0)
  const [sharing, share] = useState(false)
  return (
    <div className="flex h-full flex-col">
      <header className="flex items-center gap-2 border-b border-separator px-4 py-2">
        <To at={{ kind: 'sites' }} className="button button--ghost button--sm shrink-0 md:hidden">
          ‹ 返回
        </To>
        <h1 className="min-w-0 flex-1 truncate font-medium">{name}</h1>
        <Button onClick={() => setTurn(turn + 1)}>刷新</Button>
        <Button look="secondary" onClick={() => share(!sharing)}>
          分享
        </Button>
      </header>
      {sharing && <Share agent={agent} name={name} />}
      {value === null ? (
        <Missing error={error} />
      ) : (
        <iframe key={turn} src={value.url} title={name} sandbox={SANDBOX} referrerPolicy="no-referrer" className="min-h-0 w-full flex-1 bg-white" />
      )}
    </div>
  )
}

function Share({ agent, name }: { agent: string; name: string }) {
  const [lasts, setLasts] = useState<SiteLasts>('day')
  const [url, setUrl] = useState<string | null>(null)
  const [copied, setCopied] = useState(false)
  const box = useRef<HTMLInputElement>(null)
  const { busy, error, run } = useAction()
  const make = () =>
    void run(async () => {
      const link = await api.siteLink({ agent, site: name, lasts })
      setUrl(location.origin + link.url)
      setCopied(false)
    })
  const copy = async () => {
    // 不是 HTTPS 时浏览器不给剪贴板，选中了让用户自己复制
    box.current?.select()
    await navigator.clipboard?.writeText(url ?? '').then(() => setCopied(true), () => undefined)
  }
  return (
    <div className="flex flex-col gap-2 border-b border-separator px-4 py-3 text-sm">
      <p className="text-xs text-muted">有链接的人不用登录就能看，到期前不能单独收回。</p>
      <div className="flex items-center gap-2">
        <div className="w-32">
          <Select value={lasts} options={LASTS} onChange={setLasts} />
        </div>
        <Button look="primary" disabled={busy} onClick={make}>
          生成链接
        </Button>
      </div>
      {error !== null && <Alert>{error}</Alert>}
      {url !== null && (
        <div className="flex items-center gap-2">
          <input ref={box} readOnly aria-label="链接" value={url} onFocus={(e) => e.target.select()} className="input input--secondary min-w-0 flex-1" />
          <Button look="secondary" onClick={() => void copy()}>
            {copied ? '已复制' : '复制'}
          </Button>
        </div>
      )}
    </div>
  )
}
