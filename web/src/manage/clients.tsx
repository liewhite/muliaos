import { type FormEvent, useEffect, useState } from 'react'
import * as api from '../api/client'
import type { ClientMachine } from '../api/types'
import { useFetched } from '../feed'
import { Trash2 } from 'lucide-react'
import { Page } from '../shell'
import { Alert, buttonCls, Card, Chip, CODE_BLOCK, CollapsibleCard, EmptyHint, Field, IconBtn, Missing, time, useAction } from '../ui'
import { Button, To } from './parts'

/** 掉线不写库，没有推送，所以隔一会儿看一次。 */
const LOOK = 10_000

export function Clients({ changes }: { changes: number }) {
  const [looks, look] = useState(0)
  useEffect(() => {
    const timer = setInterval(() => look((n) => n + 1), LOOK)
    return () => clearInterval(timer)
  }, [])
  const { value, error } = useFetched('clients', changes + looks, api.clients)
  return (
    <Page title="客户端">
      <p className="text-sm text-muted">agent 在这些机器上跑命令、读写文件。每台机器装一个客户端，用自己的令牌连过来。</p>
      <CollapsibleCard title="新增客户端">
        <New />
      </CollapsibleCard>
      {value === null ? <Missing error={error} /> : error !== null && <Alert title="重新加载失败，显示的是之前的内容">{error}</Alert>}
      <div className="flex flex-col gap-2">
        {value?.map((client) => (
          <Row key={client.id} client={client} />
        ))}
      </div>
      {value?.length === 0 && <EmptyHint>还没有客户端</EmptyHint>}
    </Page>
  )
}

function Row({ client }: { client: ClientMachine }) {
  const { id, name, online, system, connected_at, agents } = client
  const { busy, error, run } = useAction()
  const remove = () => {
    const users = agents.length === 0 ? '' : `\n${agents.map((a) => a.name).join('、')} 的工作目录在这里，要给它们另换一个才能再干活。`
    if (confirm(`移除客户端「${name}」？它的令牌马上失效，不能恢复。那台机器上的文件不动。${users}`)) void run(() => api.removeClient(id))
  }
  return (
    <Card className="gap-2">
      <div className="flex items-center gap-2">
        <span aria-hidden className={`size-2 shrink-0 rounded-full ${online ? 'bg-success' : 'bg-muted'}`} />
        <span className="min-w-0 truncate font-medium">{name}</span>
        <Chip tone={online ? 'success' : 'default'}>{online ? '在线' : connected_at === null ? '还没连上过' : '离线'}</Chip>
        <span className="ml-auto">
          <IconBtn Icon={Trash2} label={`移除 ${name}`} iconCls="size-4" disabled={busy} onClick={remove} />
        </span>
      </div>
      <div className="text-xs text-muted">
        {system !== null && `${system} · `}
        {connected_at !== null && `${time(connected_at)} 连上`}
      </div>
      {agents.length > 0 && (
        <div className="flex flex-wrap items-center gap-1.5 text-xs">
          <span className="text-muted">工作目录在这里的</span>
          {agents.map((a) => (
            <To key={a.agent} at={{ kind: 'agent', id: a.agent ?? '' }} className="contents">
              <Chip tone="accent">{a.name}</Chip>
            </To>
          ))}
        </div>
      )}
      {error !== null && <Alert>{error}</Alert>}
    </Card>
  )
}

function New() {
  const [name, setName] = useState('')
  const [made, make] = useState<{ name: string; token: string } | null>(null)
  const { busy, error, run } = useAction()
  const create = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      const { token } = await api.createClient({ name })
      make({ name, token })
      setName('')
    })
  }
  if (made !== null) {
    const server = `${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}`
    return (
      <div className="flex flex-col gap-2 text-sm">
        <p>
          已新增 {made.name}。<strong>令牌只显示这一次</strong>，写进那台机器上客户端的配置文件：
        </p>
        <pre className={`${CODE_BLOCK} select-all`}>{`server = "${server}"\ntoken = "${made.token}"\nstate_dir = "/绝对路径/放执行记录"`}</pre>
        <div>
          <Button look="secondary" onClick={() => make(null)}>
            我已经存好了
          </Button>
        </div>
      </div>
    )
  }
  return (
    <form onSubmit={create} className="flex flex-col gap-4">
      <Field label="名字" hint="这台机器叫什么，如 macbook">
        <input value={name} onChange={(e) => setName(e.target.value)} className="input input--secondary input--full-width" />
      </Field>
      {error !== null && <Alert>{error}</Alert>}
      <div>
        <button type="submit" disabled={busy || name.trim() === ''} className={buttonCls()}>
          新增
        </button>
      </div>
    </form>
  )
}
