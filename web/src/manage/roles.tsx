import { type FormEvent, useState } from 'react'
import * as api from '../api/client'
import type { AccessItem, RoleDetail, RoleEdit } from '../api/types'
import { useFetched } from '../feed'
import { go } from '../route'
import { Alert, Field, Missing, Nothing, Panes, useAction } from '../ui'
import { lines } from './access'
import { Button, Row, Section, Sheet, Submit, Tag, To } from './parts'
import type { Place } from './place'
import { Preview, Rules, Usable } from './rules'

const ALL: Place = { kind: 'roles' }

export function Roles({ at, changes }: { at: Extract<Place, { kind: 'roles' | 'newRole' | 'role' }>; changes: number }) {
  const { value, error } = useFetched('roles', changes, api.roles)
  const shown = at.kind === 'role' ? at.name : null
  const role = value?.find((r) => r.name === shown)
  const list = (
    <>
      <div className="flex items-center justify-end px-4 py-3">
        <To at={{ kind: 'newRole' }} className="button button--primary button--sm">
          新建
        </To>
      </div>
      {error !== null && <Alert>角色没有更新：{error}</Alert>}
      <ul className="min-h-0 flex-1 overflow-y-auto px-2 pb-4">
        {value?.map((r) => (
          <li key={r.name}>
            <Row at={{ kind: 'role', name: r.name }} active={r.name === shown} title={r.name} tag={r.builtin ? '内置' : `${r.users.length} 个在用`} about={r.description} />
          </li>
        ))}
      </ul>
    </>
  )
  return (
    <Panes label="角色" list={list} open={at.kind !== 'roles'}>
      {at.kind === 'roles' && <Nothing>角色是一组规则，给 agent 就有了这些权限</Nothing>}
      {at.kind === 'newRole' && <Form before={null} done={(name) => go({ page: 'manage', at: name === null ? ALL : { kind: 'role', name } }, 'replace')} />}
      {at.kind === 'role' &&
        (role !== undefined ? <Detail key={role.name} role={role} /> : value === null ? <Missing error={error} /> : <Nothing>没有这个角色，可能已经删除了</Nothing>)}
    </Panes>
  )
}

function Detail({ role }: { role: RoleDetail }) {
  const { name, description, allow, deny, builtin, users, access } = role
  const [editing, edit] = useState(false)
  const { busy, error, run } = useAction()
  if (editing) return <Form before={role} done={() => edit(false)} />
  const remove = () => {
    if (!confirm(`删除角色「${name}」？`)) return
    void run(async () => {
      await api.actOnRole(name, { kind: 'delete' })
      go({ page: 'manage', at: ALL }, 'replace')
    })
  }
  return (
    <Sheet
      back={ALL}
      title={name}
      tags={builtin && <Tag>内置</Tag>}
      error={error}
      actions={
        <>
          <Button look="secondary" disabled={busy} onClick={() => edit(true)}>
            编辑
          </Button>
          {!builtin && (
            <Button look="danger-soft" disabled={busy} onClick={remove}>
              删除
            </Button>
          )}
        </>
      }
    >
      <p className="text-sm break-words whitespace-pre-wrap">{description}</p>
      <Section title="允许">{allow.length === 0 ? <p className="text-sm text-muted">没有另外列出的</p> : <pre className="overflow-x-auto text-sm">{allow.join('\n')}</pre>}</Section>
      {deny.length > 0 && (
        <Section title="禁止">
          <pre className="overflow-x-auto text-sm">{deny.join('\n')}</pre>
        </Section>
      )}
      <Section title="它给了什么">
        <Usable access={access} />
      </Section>
      <Section title="谁有这个角色">
        {name === 'base' ? (
          <p className="text-sm">全部 agent</p>
        ) : users.length === 0 ? (
          <p className="text-sm text-muted">还没有</p>
        ) : (
          <ul className="flex flex-wrap gap-2">
            {users.map((u) => (
              <li key={u.agent}>
                <To at={{ kind: 'agent', id: u.agent ?? '' }} className="text-sm underline">
                  {u.name}
                </To>
              </li>
            ))}
          </ul>
        )}
      </Section>
    </Sheet>
  )
}

function Form({ before: latest, done }: { before: RoleDetail | null; done: (name: string | null) => void }) {
  const [before] = useState(latest) // 打开表单时的样子：版本和内容要是同一份
  const choices = useFetched('choices', 0, api.agentChoices)
  const items: AccessItem[] = choices.value?.items ?? []
  const [was] = useState({ name: before?.name ?? '', description: before?.description ?? '', allow: before?.allow.join('\n') ?? '', deny: before?.deny.join('\n') ?? '' })
  const [now, setNow] = useState(was)
  const { busy, error, run } = useAction()
  const set = (change: Partial<typeof was>) => setNow({ ...now, ...change })
  const whole = { ...now, allow: lines(now.allow), deny: lines(now.deny) }
  const submit = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      if (before === null) await api.createRole(whole)
      else {
        const change: RoleEdit = {
          ...(now.description !== was.description && { description: now.description }),
          ...(now.allow !== was.allow && { allow: whole.allow }),
          ...(now.deny !== was.deny && { deny: whole.deny }),
        }
        if (Object.keys(change).length > 0) await api.actOnRole(before.name, { kind: 'edit', version: before.version, change })
      }
      done(now.name)
    })
  }
  return (
    <div className="h-full overflow-y-auto">
      <form onSubmit={submit} className="mx-auto flex max-w-2xl flex-col gap-4 px-4 py-6">
        <h1 className="text-lg font-medium">{before === null ? '新建角色' : `编辑 ${before.name}`}</h1>
        {before === null && (
          <Field label="名字" hint="字母、数字、- 和 _。建好后不能改">
            <input value={now.name} onChange={(e) => set({ name: e.target.value })} autoCapitalize="off" spellCheck={false} className="input input--primary w-full" />
          </Field>
        )}
        <Field label="描述" hint="给谁用、管什么">
          <textarea rows={2} value={now.description} onChange={(e) => set({ description: e.target.value })} className="textarea textarea--primary w-full" />
        </Field>
        <Rules label="允许" hint="一行一条，动作:种类:名字，名字可以用通配，如 use:skill:deploy-*" value={now.allow} items={items} onChange={(allow) => set({ allow })} />
        <Rules label="禁止" hint="优先于一切允许" value={now.deny} items={items} onChange={(deny) => set({ deny })} />
        <Preview draft={whole} load={api.previewRole} />
        <Submit label={before === null ? '新建' : '保存'} ready={!busy && now.name.trim() !== ''} error={error} cancel={() => done(before === null ? null : before.name)} />
      </form>
    </div>
  )
}
