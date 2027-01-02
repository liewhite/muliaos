import { type FormEvent, useState } from 'react'
import * as api from './api/client'
import type { Agent, McpEdit, McpFound, McpServer, McpTransport } from './api/types'
import { useFetched } from './feed'
import { Alert, Field, Missing, Select, Spinner, useAction } from './ui'

const PLATFORM = ''
const KIND = { stdio: '本地进程', http: 'HTTP' } as const

/** 「AI 资源」页的 MCP 页签：自己取数据，占满给它的地方。 */
export function McpServers({ agents, changes }: { agents: Agent[]; changes: number }) {
  const { value, error } = useFetched('mcp', changes, api.mcpServers)
  const [editing, edit] = useState<McpServer | 'new' | null>(null)
  if (editing !== null) return <Form agents={agents} before={editing === 'new' ? null : editing} done={() => edit(null)} />
  if (value === null) return <Missing error={error} />
  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto flex max-w-3xl flex-col gap-3 px-4 py-4">
        <div className="flex items-center gap-3">
          <p className="min-w-0 flex-1 text-xs text-muted">改动在 agent 下一次运行时生效，停用马上生效</p>
          <button type="button" onClick={() => edit('new')} className="button button--primary button--sm">
            新建
          </button>
        </div>
        {error !== null && <Alert>MCP server 没有更新：{error}</Alert>}
        {value.map((server) => (
          <Card key={server.name} server={server} agents={agents} edit={() => edit(server)} />
        ))}
        {value.length === 0 && <p className="p-4 text-center text-sm text-muted">还没有 MCP server</p>}
      </div>
    </div>
  )
}

function Card({ server, agents, edit }: { server: McpServer; agents: Agent[]; edit: () => void }) {
  const { name, owner, enabled, transport } = server
  const { busy, error, run } = useAction()
  const [trying, setTrying] = useState(false)
  const remove = () => {
    if (confirm(`删除 MCP server「${name}」？不能恢复。`)) void run(() => api.actOnMcp(name, { kind: 'delete' }))
  }
  return (
    <section aria-label={name} className="flex flex-col gap-2 rounded-2xl bg-surface p-4 shadow-sm">
      <div className="flex items-baseline gap-2">
        <h2 className={`min-w-0 text-sm font-medium break-all ${enabled ? '' : 'text-muted'}`}>{name}</h2>
        <span className="ml-auto shrink-0 text-xs text-muted">
          {KIND[transport.kind]} · {owner?.name ?? '平台'}
          {!enabled && ' · 停用'}
        </span>
      </div>
      <code className="text-xs break-all text-muted">{transport.kind === 'http' ? transport.url : [transport.command, ...transport.args].join(' ')}</code>
      <div className="flex flex-wrap gap-2">
        <button
          type="button"
          disabled={busy}
          onClick={() => void run(() => api.actOnMcp(name, { kind: 'edit', enabled: !enabled }))}
          className="button button--secondary button--sm"
        >
          {enabled ? '停用' : '启用'}
        </button>
        <button type="button" aria-expanded={trying} onClick={() => setTrying(!trying)} className="button button--ghost button--sm">
          试连
        </button>
        <button type="button" disabled={busy} onClick={edit} className="button button--ghost button--sm">
          编辑
        </button>
        <button type="button" disabled={busy} onClick={remove} className="button button--ghost button--sm">
          删除
        </button>
      </div>
      {error !== null && <Alert>{error}</Alert>}
      {/* 配置改了，之前试出来的就不算数 */}
      {trying && <Try key={JSON.stringify(server)} server={server} agents={agents} />}
    </section>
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
      <button type="button" disabled={busy || agent === ''} onClick={connect} className="button button--secondary button--sm self-start">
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
    <div className="h-full overflow-y-auto">
      <form onSubmit={submit} className="mx-auto flex max-w-2xl flex-col gap-4 px-4 py-6">
        <h1 className="text-lg font-medium break-all">{before === null ? '新建 MCP server' : `编辑 ${before.name}`}</h1>
        {before === null && (
          <Field label="名字" hint="小写字母、数字和 -，以后不能改">
            <input {...text('name')} autoCapitalize="none" className="input input--secondary input--full-width font-mono" />
          </Field>
        )}
        <Field label="归谁" hint="平台的要在 agent 的权限里加 use:mcp:名字 才能用">
          <Select value={now.owner} options={owners} onChange={(owner) => set({ owner })} />
        </Field>
        <Field label="怎么连">
          <Select
            value={now.kind}
            onChange={(kind) => set({ kind })}
            options={[
              ['stdio', '本地进程（在 agent 的工作目录里跑）'],
              ['http', 'HTTP（服务端直接连）'],
            ]}
          />
        </Field>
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
        <div className="flex justify-end gap-2">
          <button type="button" onClick={done} className="button button--ghost button--sm">
            取消
          </button>
          <button type="submit" disabled={busy || transport === null || now.name === ''} className="button button--primary button--sm">
            {before === null ? '新建' : '保存'}
          </button>
        </div>
      </form>
    </div>
  )
}
