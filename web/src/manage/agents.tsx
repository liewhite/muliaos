import { type FormEvent, useState } from 'react'
import * as api from '../api/client'
import { History } from '../history'
import { ModelPicker } from '../model-picker'
import type { AgentAction, AgentChoices, AgentDetail, AgentEdit, AgentSummary } from '../api/types'
import { useFetched } from '../feed'
import { go } from '../route'
import { Alert, Field, Missing, Nothing, Panes, Select, useAction } from '../ui'
import { lines } from './access'
import { MemoryBox } from './memory'
import { Button, Row, Section, Sheet, Submit, Tag, To } from './parts'
import type { Place } from './place'
import { Preview, Rules, Usable } from './rules'

export function Agents({ at, changes }: { at: Extract<Place, { kind: 'agents' | 'newAgent' | 'agent' }>; changes: number }) {
  const { value, error } = useFetched('agents', changes, api.agents)
  const shown = at.kind === 'agent' ? at.id : null
  const list = (
    <>
      <div className="flex items-center justify-end px-4 py-3">
        <To at={{ kind: 'newAgent' }} className="button button--primary button--sm">
          新建
        </To>
      </div>
      {error !== null && <Alert>agent 没有更新：{error}</Alert>}
      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-4">
        {value === null && error === null && <Missing error={null} />}
        <List agents={value?.filter((a) => !a.archived) ?? []} shown={shown} />
        {value?.length === 0 && <p className="p-4 text-center text-sm text-muted">还没有 agent</p>}
        {value?.some((a) => a.archived) === true && (
          <details open={value.some((a) => a.archived && a.id === shown) || undefined}>
            <summary className="cursor-pointer px-2.5 py-2 text-xs text-muted">已归档</summary>
            <List agents={value.filter((a) => a.archived)} shown={shown} />
          </details>
        )}
      </div>
    </>
  )
  return (
    <Panes label="agent" list={list} open={at.kind !== 'agents'}>
      {at.kind === 'agents' && <Nothing>选一个 agent，或新建一个</Nothing>}
      {at.kind === 'newAgent' && <New changes={changes} />}
      {at.kind === 'agent' && <Detail key={at.id} id={at.id} changes={changes} />}
    </Panes>
  )
}

function List({ agents, shown }: { agents: AgentSummary[]; shown: string | null }) {
  return (
    <ul>
      {agents.map((a) => (
        <li key={a.id}>
          <Row at={{ kind: 'agent', id: a.id }} active={a.id === shown} title={a.name} tag={a.default ? '默认' : (a.team ?? undefined)} about={a.description} />
        </li>
      ))}
    </ul>
  )
}

function Detail({ id, changes }: { id: string; changes: number }) {
  const { value, error } = useFetched(`agent:${id}`, changes, () => api.agent(id))
  const [editing, edit] = useState(false)
  const action = useAction()
  if (value === null) return <Missing error={error} />
  if (editing) return <Edit before={value} changes={changes} done={() => edit(false)} />
  const { summary, model, client, workspace, roles, allow, deny, access } = value
  const act = (what: AgentAction) => void action.run(() => api.actOnAgent(id, what))
  const remove = () => {
    if (!confirm(`删除 agent「${summary.name}」？它的会话、触发器、记忆和别人没在用的资源一起删掉，不能恢复。工作目录里的文件不动。`)) return
    void action.run(async () => {
      await api.actOnAgent(id, { kind: 'delete' })
      go({ page: 'manage', at: { kind: 'agents' } }, 'replace')
    })
  }
  return (
    <Sheet
      back={{ kind: 'agents' }}
      title={summary.name}
      tags={
        <>
          {summary.default && <Tag>默认</Tag>}
          {summary.archived && <Tag>已归档</Tag>}
        </>
      }
      error={action.error ?? error}
      actions={
        <>
          <Button look="secondary" disabled={action.busy} onClick={() => edit(true)}>
            编辑
          </Button>
          <To at={{ kind: 'folder', agent: id, path: '' }} className="button button--secondary button--sm">
            工作目录
          </To>
          {!summary.archived && (
            <Button disabled={action.busy} onClick={() => act({ kind: 'default', default: !summary.default })}>
              {summary.default ? '不再默认' : '设为默认'}
            </Button>
          )}
          <Button disabled={action.busy} onClick={() => act({ kind: 'archive', archived: !summary.archived })}>
            {summary.archived ? '取消归档' : '归档'}
          </Button>
          <Button look="danger-soft" disabled={action.busy} onClick={remove}>
            删除
          </Button>
        </>
      }
    >
      <p className="text-sm break-words whitespace-pre-wrap">{summary.description}</p>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm [&_dd]:min-w-0 [&_dd]:break-words [&_dt]:text-muted">
        <dt>模型</dt>
        <dd>{model ?? '默认的'}</dd>
        {summary.team !== null && (
          <>
            <dt>分组</dt>
            <dd>{summary.team}</dd>
          </>
        )}
        <dt>客户端</dt>
        <dd>{client ?? <span className="text-danger">已经移除，先换一个工作目录</span>}</dd>
        <dt>工作目录</dt>
        <dd>
          <code>{workspace}</code>
        </dd>
        <dt>角色</dt>
        <dd>{['base', ...roles].join('、')}</dd>
        {allow.length > 0 && (
          <>
            <dt>额外允许</dt>
            <dd className="font-mono whitespace-pre-wrap">{allow.join('\n')}</dd>
          </>
        )}
        {deny.length > 0 && (
          <>
            <dt>禁止</dt>
            <dd className="font-mono whitespace-pre-wrap">{deny.join('\n')}</dd>
          </>
        )}
      </dl>
      <Section title="最终能用的">
        <Usable access={access} />
      </Section>
      <Section title="记忆">
        <MemoryBox at={`memory/@${id}`} changes={changes} />
      </Section>
      <Section title="工作历史">
        <History agent={id} changes={changes} />
      </Section>
    </Sheet>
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
      <Nothing>
        <span>
          agent 要有一台干活的机器，
          <To at={{ kind: 'clients' }} className="underline">
            先加一个客户端
          </To>
        </span>
      </Nothing>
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
  return <Form title="新建 agent" label="新建" agent={null} was={was} choices={choices} submit={create} cancel={() => go({ page: 'manage', at: { kind: 'agents' } })} />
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
  return <Form title={`编辑 ${summary.name}`} label="保存" agent={summary.id} was={was} choices={choices} submit={save} cancel={done} />
}

function Form(props: { title: string; label: string; agent: string | null; was: Draft; choices: AgentChoices; submit: (now: Draft, was: Draft) => Promise<void>; cancel: () => void }) {
  const { title, label, agent, choices, submit, cancel } = props
  const [was] = useState(props.was) // 打开表单时的样子，后来的刷新不动它
  const [now, setNow] = useState(was)
  const { busy, error, run } = useAction()
  const set = (change: Partial<Draft>) => setNow({ ...now, ...change })
  const text = (key: 'name' | 'team' | 'workspace') => ({
    value: now[key],
    onChange: (e: { target: { value: string } }) => set({ [key]: e.target.value }),
    className: 'input input--primary w-full',
  })
  const send = (e: FormEvent) => {
    e.preventDefault()
    void run(() => submit(now, was))
  }
  // 现在的客户端可能已经移除了
  const clients = choices.clients.includes(now.client) ? choices.clients : [now.client, ...choices.clients]
  const toggle = (role: string) => set({ roles: now.roles.includes(role) ? now.roles.filter((r) => r !== role) : [...now.roles, role] })
  return (
    <div className="h-full overflow-y-auto">
      <form onSubmit={send} className="mx-auto flex max-w-2xl flex-col gap-4 px-4 py-6">
        <h1 className="text-lg font-medium break-words">{title}</h1>
        <Field label="名字">
          <input {...text('name')} />
        </Field>
        <Field label="描述" hint="它是干什么的。别的 agent 按它决定把活交给谁">
          <textarea rows={3} value={now.description} onChange={(e) => set({ description: e.target.value })} className="textarea textarea--primary w-full" />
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
    </div>
  )
}
