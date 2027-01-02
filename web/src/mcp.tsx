import { type FormEvent, useState } from 'react'
import * as api from './api/client'
import type { Agent, McpEdit, McpFound, McpServer, McpTransport } from './api/types'
import { useFetched } from './feed'
import { LogIn, LogOut, Pencil, PlugZap, Trash2 } from 'lucide-react'
import { Alert, buttonCls, Card, CenteredSpinner, Chip, CollapsibleCard, EmptyHint, Field, Segmented, Select, Spinner, Switch, useAction } from './ui'

const PLATFORM = ''
const KIND = { stdio: 'stdio', http: 'HTTP' } as const

/** 「AI 资产」页的 MCP 页签：添加、启停、试连、编辑。 */
export function McpServers({ agents, changes }: { agents: Agent[]; changes: number }) {
  const { value, error } = useFetched('mcp', changes, api.mcpServers)
  const [generation, setGeneration] = useState(0)
  return (
    <div className="flex flex-col gap-3">
      <CollapsibleCard title="添加 MCP server">
        <p className="text-sm text-muted">也可以直接在对话里把 MCP 信息告诉 agent，让它自己建。改动在 agent 下一次运行时生效，停用马上生效。</p>
        <Form key={generation} agents={agents} before={null} done={() => setGeneration(generation + 1)} />
      </CollapsibleCard>
      {error !== null && <Alert title={value === null ? '加载失败' : '重新加载失败，显示的是之前的内容'}>{error}</Alert>}
      {value === null ? (
        error === null && <CenteredSpinner />
      ) : (
        <div className="flex flex-col gap-2">
          {value.length === 0 && <EmptyHint>没有 MCP server</EmptyHint>}
          {value.map((server) => (
            <ServerCard key={server.name} server={server} agents={agents} />
          ))}
        </div>
      )}
    </div>
  )
}

function ServerCard({ server, agents }: { server: McpServer; agents: Agent[] }) {
  const { name, owner, enabled, transport, logged_in } = server
  const { busy, error, run } = useAction()
  const [trying, setTrying] = useState(false)
  const [editing, setEditing] = useState(false)
  // 跳到对方的授权页，同意后回到这一页
  const login = () => void run(async () => window.location.assign((await api.loginMcp(name)).url))
  const logout = () => {
    if (confirm(`退出「${name}」的登录？用它的 agent 都会连不上，直到再登录。`)) void run(() => api.actOnMcp(name, { kind: 'logout' }))
  }
  const remove = () => {
    if (confirm(`删除 MCP server「${name}」？不能恢复。`)) void run(() => api.actOnMcp(name, { kind: 'delete' }))
  }
  return (
    <Card>
      <div className="card__header">
        <div className="flex items-start gap-2">
          <div className="min-w-0 flex-1">
            <h3 className={`card__title font-mono text-base break-all ${enabled ? '' : 'text-muted'}`}>{name}</h3>
            <p className="card__description font-mono text-xs break-all">{transport.kind === 'http' ? transport.url : [transport.command, ...transport.args].join(' ')}</p>
          </div>
          <Switch label={`启用 ${name}`} checked={enabled} disabled={busy} onChange={(on) => void run(() => api.actOnMcp(name, { kind: 'edit', enabled: on }))} />
        </div>
      </div>
      <div className="card__content flex flex-col gap-2">
        <div className="flex flex-wrap items-center gap-1.5 text-xs">
          <Chip look="secondary">{KIND[transport.kind]}</Chip>
          {owner === null ? <Chip look="secondary">平台</Chip> : <Chip tone="accent">{owner.name}</Chip>}
          {!enabled && <Chip tone="warning">停用</Chip>}
          {logged_in && <Chip tone="accent">已登录</Chip>}
        </div>
        {error !== null && <Alert>{error}</Alert>}
        {editing && (
          <div className="border-t border-separator pt-3">
            <Form agents={agents} before={server} done={() => setEditing(false)} />
          </div>
        )}
        {/* 配置改了，之前试出来的就不算数 */}
        {trying && <Try key={JSON.stringify(server)} server={server} agents={agents} />}
      </div>
      <div className="card__footer flex flex-wrap gap-2">
        <button type="button" aria-expanded={trying} onClick={() => setTrying(!trying)} className={buttonCls('ghost', 'sm')}>
          <PlugZap className="size-4" aria-hidden />
          试连
        </button>
        {transport.kind === 'http' && (
          <button type="button" disabled={busy} onClick={login} className={buttonCls('ghost', 'sm')}>
            <LogIn className="size-4" aria-hidden />
            {logged_in ? '重新登录' : '登录'}
          </button>
        )}
        {logged_in && (
          <button type="button" disabled={busy} onClick={logout} className={buttonCls('ghost', 'sm')}>
            <LogOut className="size-4" aria-hidden />
            退出登录
          </button>
        )}
        <button type="button" onClick={() => setEditing(!editing)} className={buttonCls('ghost', 'sm')}>
          <Pencil className="size-4" aria-hidden />
          {editing ? '取消' : '编辑'}
        </button>
        <button type="button" disabled={busy} onClick={remove} className={buttonCls('ghost', 'sm')}>
          <Trash2 className="size-4" aria-hidden />
          删除
        </button>
      </div>
    </Card>
  )
}

/** 以一个 agent 的身份连一次，看它有哪些工具。 */
function Try({ server, agents }: { server: McpServer; agents: Agent[] }) {
  const [agent, setAgent] = useState(server.owner?.agent ?? agents[0]?.id ?? '')
  const [found, setFound] = useState<McpFound | null>(null)
  const { busy, error, run } = useAction()
  const connect = () => {
    setFound(null)
    void run(async () => setFound(await api.tryMcp(server.name, { agent })))
  }
  return (
    <div className="flex flex-col gap-2 border-t border-separator pt-3">
      <Field label="用哪个 agent 试" hint="用它能用的 secret；本地进程跑在它的工作目录里">
        <Select value={agent} options={agents.map((a) => [a.id, a.name])} onChange={setAgent} />
      </Field>
      <button type="button" disabled={busy || agent === ''} onClick={connect} className={`${buttonCls('secondary', 'sm')} self-start`}>
        {busy && <Spinner />}
        {busy ? '正在连…' : '连一下'}
      </button>
      {error !== null && <Alert>{error}</Alert>}
      {found !== null && (
        <>
          {found.problems.length > 0 && <Alert>{found.problems.join('\n')}</Alert>}
          <p className="text-sm">连上了，{found.tools.length} 个工具</p>
          <ul className="flex flex-col gap-1.5 text-xs">
            {found.tools.map((tool) => (
              <li key={tool.name} className="break-words">
                <code className="font-medium">{tool.name}</code>
                <span className="line-clamp-3 text-muted">{tool.description}</span>
              </li>
            ))}
          </ul>
        </>
      )}
    </div>
  )
}

// ---- 表单 ----

type Draft = {
  name: string
  owner: string
  kind: McpTransport['kind']
  command: string
  /** 一行一个 */
  args: string
  env: string
  url: string
  headers: string
}

function initial(before: McpServer | null): Draft {
  const transport = before?.transport
  const [stdio, http] = [transport?.kind === 'stdio' ? transport : null, transport?.kind === 'http' ? transport : null]
  return {
    name: before?.name ?? '',
    owner: before?.owner?.agent ?? PLATFORM,
    kind: transport?.kind ?? 'stdio',
    command: stdio?.command ?? '',
    args: stdio?.args.join('\n') ?? '',
    env: lines(stdio?.env ?? {}),
    url: http?.url ?? '',
    headers: lines(http?.headers ?? {}),
  }
}

const lines = (pairs: Record<string, string>) =>
  Object.entries(pairs)
    .map(([name, value]) => `${name}=${value}`)
    .join('\n')

/** 每行一个 `名字=值`；有一行不是就是 null。 */
function pairs(text: string): Record<string, string> | null {
  const rows = text.split('\n').filter((row) => row.trim() !== '')
  if (rows.some((row) => row.indexOf('=') < 1)) return null
  return Object.fromEntries(rows.map((row) => [row.slice(0, row.indexOf('=')).trim(), row.slice(row.indexOf('=') + 1)]))
}

/** 没填好就是 null。 */
function wiring({ kind, command, args, env, url, headers }: Draft): McpTransport | null {
  const named = pairs(kind === 'stdio' ? env : headers)
  if (named === null || (kind === 'stdio' ? command : url).trim() === '') return null
  return kind === 'stdio' ? { kind, command: command.trim(), args: args.split('\n').filter((arg) => arg !== ''), env: named } : { kind, url: url.trim(), headers: named }
}

const SECRET = '每行一个 名字=值。值里用 ${vault:名字} 引用 secret'

function Form({ agents, before, done }: { agents: Agent[]; before: McpServer | null; done: () => void }) {
  const [was] = useState(() => initial(before))
  const [now, setNow] = useState(was)
  const { busy, error, run } = useAction()
  const set = (change: Partial<Draft>) => setNow({ ...now, ...change })
  const transport = wiring(now)
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (transport === null) return
    void run(async () => {
      const { name, owner } = now
      if (before === null) await api.createMcp({ name, owner: owner === PLATFORM ? null : owner, enabled: true, transport })
      else {
        const rewired = JSON.stringify(transport) !== JSON.stringify(wiring(was))
        const changed: McpEdit = { ...(owner !== was.owner && { owner }), ...(rewired && { transport }) }
        if (Object.keys(changed).length > 0) await api.actOnMcp(name, { kind: 'edit', ...changed })
      }
      done()
    })
  }
  const owners: [string, string][] = [[PLATFORM, '平台'], ...agents.map((a): [string, string] => [a.id, a.name])]
  // 归档了的 agent 不在列表里
  const owner = before?.owner
  if (owner?.agent != null && !agents.some((a) => a.id === owner.agent)) owners.push([owner.agent, owner.name])
  const text = (key: keyof Draft) => ({ value: now[key], onChange: (e: { target: { value: string } }) => set({ [key]: e.target.value }) })
  return (
    <form onSubmit={submit} className="flex flex-col gap-4">
        {before === null && (
          <Field label="名称" hint="小写字母、数字和 -，以后不能改；工具名会以「名称_」为前缀">
            <input {...text('name')} autoCapitalize="none" className="input input--secondary input--full-width font-mono" />
          </Field>
        )}
        <Field label="归属（owner）" hint="归平台的要收录进某个角色（如 base）才有 agent 能用">
          <Select value={now.owner} options={owners} onChange={(owner) => set({ owner })} />
        </Field>
        <div className="flex flex-col gap-1">
          <span className="text-sm font-medium">传输</span>
          <Segmented<McpTransport['kind']>
            label="传输"
            value={now.kind}
            onChange={(kind) => set({ kind })}
            options={[
              ['stdio', 'stdio（本地命令）'],
              ['http', 'HTTP'],
            ]}
          />
        </div>
        {now.kind === 'stdio' ? (
          <>
            <Field label="命令">
              <input {...text('command')} placeholder="npx" autoCapitalize="none" className="input input--secondary input--full-width font-mono" />
            </Field>
            <Field label="参数" hint="一行一个">
              <textarea rows={4} {...text('args')} className="textarea textarea--secondary textarea--full-width font-mono" />
            </Field>
            <Field label="环境变量" hint={SECRET}>
              <textarea rows={3} {...text('env')} placeholder="TOKEN=${vault:TOKEN}" className="textarea textarea--secondary textarea--full-width font-mono" />
            </Field>
          </>
        ) : (
          <>
            <Field label="地址">
              <input {...text('url')} type="url" placeholder="https://example.com/mcp" className="input input--secondary input--full-width font-mono" />
            </Field>
            <Field label="请求头" hint={SECRET}>
              <textarea rows={3} {...text('headers')} placeholder="Authorization=Bearer ${vault:TOKEN}" className="textarea textarea--secondary textarea--full-width font-mono" />
            </Field>
          </>
        )}
        {error !== null && <Alert>{error}</Alert>}
        <div>
          <button type="submit" disabled={busy || transport === null || now.name === ''} className={buttonCls()}>
            {busy && <Spinner />}
            保存
          </button>
        </div>
    </form>
  )
}
