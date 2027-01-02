import { type FormEvent, useState } from 'react'
import * as api from '../api/client'
import { History } from '../history'
import { ModelPicker } from '../model-picker'
import type { AgentAction, AgentChoices, AgentDetail, AgentEdit, AgentSummary } from '../api/types'
import { useFetched } from '../feed'
import { go } from '../route'
import { Archive, ArchiveRestore, FolderOpen, MessageSquarePlus, Plus, Star, Trash2 } from 'lucide-react'
import { Page } from '../shell'
import { Alert, buttonCls, Card, Chip, Code, EmptyHint, Field, GroupSection, Link, Missing, Panes, SearchBox, Select, Tabs, useAction } from '../ui'
import { lines } from './access'
import { MemoryBox } from './memory'
import { Row, Submit, Tag, To } from './parts'
import type { Place } from './place'
import { Preview, Rules, Usable } from './rules'

export function Agents({ at, changes }: { at: Extract<Place, { kind: 'agents' | 'newAgent' | 'agent' }>; changes: number }) {
  const shown = at.kind === 'agent' ? at.id : null
  return (
    <Panes label="agent" list={<AgentList changes={changes} shown={shown} />} open={at.kind !== 'agents'} empty="选择一个 agent">
      {at.kind === 'newAgent' && <New changes={changes} />}
      {at.kind === 'agent' && <Detail key={at.id} id={at.id} changes={changes} />}
    </Panes>
  )
}

/** 列表：不分组的平铺在前，每个分组一段（默认展开），归档的放最后一段（默认折叠）；有搜索词时平铺搜索结果。 */
function AgentList({ changes, shown }: { changes: number; shown: string | null }) {
  const { value, error } = useFetched('agents', changes, api.agents)
  const [query, setQuery] = useState('')
  const q = query.trim().toLowerCase()
  const all = value ?? []
  const found = all.filter((a) => a.name.toLowerCase().includes(q) || a.description.toLowerCase().includes(q))
  const live = all.filter((a) => !a.archived)
  const teams = [...new Set(live.flatMap((a) => (a.team === null ? [] : [a.team])))].sort()
  const cards = (agents: AgentSummary[]) => (
    <div className="flex flex-col gap-2">
      {agents.map((a) => (
        <Row
          key={a.id}
          at={{ kind: 'agent', id: a.id }}
          active={a.id === shown}
          title={a.name}
          about={a.description}
          chips={
            <>
              {a.default && <Tag>默认</Tag>}
              {a.archived && <Tag tone="warning">已归档</Tag>}
              <Chip look="secondary">{modelLabel(a.model)}</Chip>
            </>
          }
        />
      ))}
    </div>
  )
  return (
    <Page title="Agents" actions={<To at={{ kind: 'newAgent' }} className={buttonCls('primary', 'sm')}><Plus className="size-4" aria-hidden />新建</To>}>
      {value === null ? (
        <Missing error={error} />
      ) : (
        <div className="flex flex-col gap-4">
          {error !== null && <Alert title="重新加载失败，显示的是之前的内容">{error}</Alert>}
          <SearchBox label="搜索 agent" value={query} placeholder="搜索名称或描述" onChange={setQuery} />
          {all.length === 0 && <EmptyHint>还没有 agent</EmptyHint>}
          {q !== '' ? (
            found.length === 0 ? <EmptyHint>没有匹配的 agent</EmptyHint> : cards(found)
          ) : (
            <>
              {cards(live.filter((a) => a.team === null))}
              {teams.map((t) => {
                const members = live.filter((a) => a.team === t)
                return (
                  <GroupSection key={t} name={t} count={members.length}>
                    {cards(members)}
                  </GroupSection>
                )
              })}
              {all.some((a) => a.archived) && (
                <GroupSection name="已归档" count={all.filter((a) => a.archived).length} defaultOpen={all.some((a) => a.archived && a.id === shown)}>
                  {cards(all.filter((a) => a.archived))}
                </GroupSection>
              )}
            </>
          )}
        </div>
      )}
    </Page>
  )
}

/** 模型 `<服务商>:<模型名>` 显示成「服务商 · 模型名」。 */
const modelLabel = (m: string) => m.replace(':', ' · ')

type Tab = 'config' | 'grants' | 'memory' | 'history'
const TABS: [Tab, string][] = [
  ['config', '配置'],
  ['grants', '资源'],
  ['memory', '记忆'],
  ['history', '历史'],
]

/** 一个 agent：配置、最终能用的工具与资源、记忆、工作历史；工作目录另开一页。 */
function Detail({ id, changes }: { id: string; changes: number }) {
  const { value, error } = useFetched(`agent:${id}`, changes, () => api.agent(id))
  const [tab, setTab] = useState<Tab>('config')
  // 打开过的标签页一直挂着（切走再回来，正在改的表单还在）
  const [visited, setVisited] = useState<Set<Tab>>(new Set(['config']))
  if (value === null)
    return (
      <Page title={id} back={{ page: 'manage', at: { kind: 'agents' } }}>
        <Missing error={error} />
      </Page>
    )
  const { summary } = value
  return (
    <Page
      title={summary.name}
      back={{ page: 'manage', at: { kind: 'agents' } }}
      actions={
        <>
          <To at={{ kind: 'folder', agent: id, path: '' }} className={buttonCls('secondary', 'sm')}>
            <FolderOpen className="size-4" aria-hidden />
            文件
          </To>
          {!summary.archived && (
            <Link to={{ page: 'new', agent: id }} className={buttonCls('secondary', 'sm')}>
              <MessageSquarePlus className="size-4" aria-hidden />
              对话
            </Link>
          )}
        </>
      }
    >
      {error !== null && <Alert title="重新加载失败，显示的是之前的内容">{error}</Alert>}
      <Tabs<Tab>
        label="agent 详情"
        value={tab}
        tabs={TABS}
        onChange={(t) => {
          setTab(t)
          setVisited(new Set([...visited, t]))
        }}
      />
      {TABS.map(([t]) =>
        visited.has(t) ? (
          <div key={t} role="tabpanel" className={tab === t ? 'flex flex-col gap-3' : 'hidden'}>
            {t === 'config' && <Config detail={value} changes={changes} />}
            {t === 'grants' && (
              <>
                <p className="text-sm text-muted">它运行时能用的工具与资源，以及凭哪条规则。改分发在「配置」，改内容在 AI 资产。</p>
                <Usable access={value.access} />
              </>
            )}
            {t === 'memory' && (
              <>
                <MemoryBox at={`memory/@${id}`} changes={changes} />
                <p className="text-sm text-muted">agent 每次运行都会看到它能用的全部记忆，也会自行修改。全局与共享记忆在 AI 资产 · 记忆 里改。</p>
              </>
            )}
            {t === 'history' && <History agent={id} changes={changes} />}
          </div>
        ) : null,
      )}
    </Page>
  )
}

function Config({ detail, changes }: { detail: AgentDetail; changes: number }) {
  const { summary, client, workspace } = detail
  const id = summary.id
  // 保存或取消后从最新的值重新开始
  const [reset, setReset] = useState(0)
  const action = useAction()
  const act = (what: AgentAction) => void action.run(() => api.actOnAgent(id, what))
  const archive = () => {
    const on = !summary.archived
    if (on && !confirm(`归档 agent「${summary.name}」？\n归档后不能对话、委派、指派 issue，它的触发器不触发；会话、记忆等数据都保留，取消归档即恢复。`)) return
    act({ kind: 'archive', archived: on })
  }
  const remove = () => {
    if (!confirm(`删除 agent「${summary.name}」？\n它的会话、触发器、记忆和别人没在用的资源一起删掉，不能恢复。工作目录里的文件不动。`)) return
    void action.run(async () => {
      await api.actOnAgent(id, { kind: 'delete' })
      go({ page: 'manage', at: { kind: 'agents' } }, 'replace')
    })
  }
  return (
    <>
      <Card>
        <div className="card__content flex flex-col gap-2 text-sm">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-muted">编号</span>
            <Code className="select-all">{id}</Code>
          </div>
          <div className="text-xs break-all text-muted">
            工作目录 <span className="font-mono">{workspace}</span>
            {client !== null ? `（客户端 ${client}）` : <span className="text-danger">（客户端已经移除，先换一个工作目录）</span>}
          </div>
          {!summary.archived && (
            <div className="flex flex-wrap items-center gap-2">
              <span className="text-muted">{summary.default ? '系统默认 agent：新会话默认选中它' : '不是默认 agent'}</span>
              <button type="button" disabled={action.busy} onClick={() => act({ kind: 'default', default: !summary.default })} className={buttonCls('ghost', 'sm')}>
                <Star className="size-4" aria-hidden />
                {summary.default ? '取消默认' : '设为默认'}
              </button>
            </div>
          )}
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-muted">{summary.archived ? '已归档：不能对话、委派、指派，触发器不触发' : '未归档'}</span>
            <button type="button" disabled={action.busy} onClick={archive} className={buttonCls('ghost', 'sm')}>
              {summary.archived ? <ArchiveRestore className="size-4" aria-hidden /> : <Archive className="size-4" aria-hidden />}
              {summary.archived ? '取消归档' : '归档'}
            </button>
          </div>
        </div>
      </Card>
      <Card>
        <div className="card__content flex flex-col gap-3">
          <Edit key={reset} before={detail} changes={changes} done={() => setReset(reset + 1)} />
        </div>
      </Card>
      {action.error !== null && <Alert>{action.error}</Alert>}
      <div>
        <button type="button" disabled={action.busy} onClick={remove} className={buttonCls('danger-soft')}>
          <Trash2 className="size-4" aria-hidden />
          删除 agent
        </button>
      </div>
    </>
  )
}

// ---- 表单 ----

type Draft = {
  name: string
  description: string
  model: string
  team: string
  client: string
  workspace: string
  roles: string[]
  allow: string
  deny: string
}

function New({ changes }: { changes: number }) {
  const { value: choices, error } = useFetched('choices', changes, api.agentChoices)
  if (choices === null) return <Missing error={error} />
  if (choices.clients.length === 0) {
    return (
      <Page title="新建 agent" back={{ page: 'manage', at: { kind: 'agents' } }}>
        <EmptyHint>
          agent 要有一台干活的机器，
          <To at={{ kind: 'clients' }} className="text-accent">
            先加一个客户端
          </To>
        </EmptyHint>
      </Page>
    )
  }
  const was = { name: '', description: '', model: '', team: '', client: choices.clients[0] ?? '', workspace: '', roles: [], allow: '', deny: '' }
  const create = async (draft: Draft) => {
    const { model, team, workspace, ...rest } = draft
    const maybe = (text: string) => (text.trim() === '' ? null : text.trim())
    const body = { ...rest, model: maybe(model), team: maybe(team), workspace: maybe(workspace), allow: lines(draft.allow), deny: lines(draft.deny) }
    const { id } = await api.createAgent(body)
    go({ page: 'manage', at: { kind: 'agent', id } }, 'replace')
  }
  return (
    <Page title="新建 agent" back={{ page: 'manage', at: { kind: 'agents' } }}>
      <Card>
        <div className="card__content">
          <Form label="创建" agent={null} was={was} choices={choices} submit={create} cancel={() => go({ page: 'manage', at: { kind: 'agents' } })} />
        </div>
      </Card>
    </Page>
  )
}

function Edit({ before: latest, changes, done }: { before: AgentDetail; changes: number; done: () => void }) {
  const [before] = useState(latest) // 打开表单时的样子：版本和内容要是同一份
  const { value: choices, error } = useFetched('choices', changes, api.agentChoices)
  if (choices === null) return <Missing error={error} />
  const { summary, model, client, workspace, roles, allow, deny } = before
  const was = {
    name: summary.name,
    description: summary.description,
    model: model ?? '',
    team: summary.team ?? '',
    client: client ?? '',
    workspace,
    roles,
    allow: allow.join('\n'),
    deny: deny.join('\n'),
  }
  // 只交改过的，不盖掉别处同时改的别的字段
  const save = async (now: Draft, was: Draft) => {
    const change: AgentEdit = {
      ...(now.name !== was.name && { name: now.name }),
      ...(now.description !== was.description && { description: now.description }),
      ...(now.model !== was.model && { model: now.model.trim() }),
      ...(now.team !== was.team && { team: now.team.trim() }),
      ...(now.client !== was.client && { client: now.client }),
      ...(now.workspace !== was.workspace && { workspace: now.workspace.trim() }),
      ...(now.roles.join() !== was.roles.join() && { roles: now.roles }),
      ...(now.allow !== was.allow && { allow: lines(now.allow) }),
      ...(now.deny !== was.deny && { deny: lines(now.deny) }),
    }
    if (Object.keys(change).length > 0) await api.actOnAgent(summary.id, { kind: 'edit', version: before.version, change })
    done()
  }
  return <Form label="保存" agent={summary.id} was={was} choices={choices} submit={save} cancel={done} />
}

function Form(props: { label: string; agent: string | null; was: Draft; choices: AgentChoices; submit: (now: Draft, was: Draft) => Promise<void>; cancel: () => void }) {
  const { label, agent, choices, submit, cancel } = props
  const [was] = useState(props.was) // 打开表单时的样子，后来的刷新不动它
  const [now, setNow] = useState(was)
  const { busy, error, run } = useAction()
  const set = (change: Partial<Draft>) => setNow({ ...now, ...change })
  const text = (key: 'name' | 'team' | 'workspace') => ({
    value: now[key],
    onChange: (e: { target: { value: string } }) => set({ [key]: e.target.value }),
    className: 'input input--secondary input--full-width',
  })
  const send = (e: FormEvent) => {
    e.preventDefault()
    void run(() => submit(now, was))
  }
  // 现在的客户端可能已经移除了
  const clients = choices.clients.includes(now.client) ? choices.clients : [now.client, ...choices.clients]
  const toggle = (role: string) => set({ roles: now.roles.includes(role) ? now.roles.filter((r) => r !== role) : [...now.roles, role] })
  return (
    <form onSubmit={send} className="flex flex-col gap-4">
        <Field label="名字">
          <input {...text('name')} />
        </Field>
        <Field label="描述" hint="它是干什么的。别的 agent 按它决定把活交给谁">
          <textarea rows={3} value={now.description} onChange={(e) => set({ description: e.target.value })} className="textarea textarea--secondary textarea--full-width" />
        </Field>
        <div className="grid gap-4 sm:grid-cols-2">
          <ModelPicker value={now.model} onChange={(model) => set({ model })} unset={`默认的（${choices.default_model}）`} />
          <Field label="分组" hint="可以不填">
            <input {...text('team')} />
          </Field>
          <Field label="客户端" hint="在哪台机器上干活">
            <Select value={now.client} options={clients.map((name) => [name, name === '' ? '（已移除）' : name])} onChange={(client) => set({ client })} />
          </Field>
          <Field label="工作目录" hint={agent === null ? '绝对路径或 ~/ 开头。空着就新建一个' : '换了之后，原来的文件不会搬过去。要它空闲时才能换'}>
            <input {...text('workspace')} autoCapitalize="off" spellCheck={false} />
          </Field>
        </div>
        <fieldset className="flex flex-col gap-1 text-sm">
          <legend className="mb-1 font-medium">角色</legend>
          <div className="flex flex-wrap gap-x-4 gap-y-2">
            <label className="flex items-center gap-2 text-muted">
              <input type="checkbox" checked disabled /> base
            </label>
            {choices.roles.map((role) => (
              <label key={role} className="flex items-center gap-2">
                <input type="checkbox" checked={now.roles.includes(role)} onChange={() => toggle(role)} /> {role}
              </label>
            ))}
          </div>
        </fieldset>
        <Rules label="额外允许" hint="一行一条，动作:种类:名字，名字可以用通配，如 use:secret:RELAY_*" value={now.allow} items={choices.items} onChange={(allow) => set({ allow })} />
        <Rules label="禁止" hint="优先于一切允许" value={now.deny} items={choices.items} onChange={(deny) => set({ deny })} />
        <Preview draft={{ agent, roles: now.roles, allow: lines(now.allow), deny: lines(now.deny) }} load={api.previewAgent} />
        <Submit label={label} ready={!busy && now.name.trim() !== '' && now.description.trim() !== ''} error={error} cancel={cancel} />
    </form>
  )
}
