import { type FormEvent, useState } from 'react'
import * as api from '../api/client'
import type { AccessItem, RoleDetail, RoleEdit } from '../api/types'
import { useFetched } from '../feed'
import { Pencil, Trash2 } from 'lucide-react'
import { Page } from '../shell'
import { Alert, buttonCls, Card, Chip, CollapsibleCard, EmptyHint, Field, Missing, useAction } from '../ui'
import { groups, lines } from './access'
import { Submit, To } from './parts'
import type { Place } from './place'
import { Preview, Rules } from './rules'

/** 角色把工具与资源的权限打包分给 agent。内置角色（base、admin）不能删，只能改说明和规则；自建的可增删改。 */
export function Roles({ changes }: { at: Extract<Place, { kind: 'roles' | 'newRole' | 'role' }>; changes: number }) {
  const { value, error } = useFetched('roles', changes, api.roles)
  // 建好一个后换一份空表单
  const [generation, setGeneration] = useState(0)
  return (
    <Page title="角色">
      <p className="text-sm text-muted">
        角色把工具与 AI 资源（skill、MCP、secret、记忆）的权限打包分给 agent：写 动作:种类:名字（动作 use 用、write 改，可用通配符），禁止优先。base 每个 agent 都有，收录进 base
        的人人可用；其余角色在 agent 配置里勾选，从它的下一次运行起生效。新规则至少要匹配一个现有的工具或资源。
      </p>
      <CollapsibleCard title="新建角色">
        <Form key={generation} before={null} done={() => setGeneration(generation + 1)} />
      </CollapsibleCard>
      {error !== null && value !== null && <Alert title="重新加载失败，显示的是之前的内容">{error}</Alert>}
      {value === null ? (
        <Missing error={error} />
      ) : (
        <div className="flex flex-col gap-2">
          {value.length === 0 && <EmptyHint>没有角色</EmptyHint>}
          {value.map((r) => (
            <RoleCard key={r.name} role={r} />
          ))}
        </div>
      )}
    </Page>
  )
}

function Mono({ tone = 'default', look = 'secondary', children }: { tone?: 'default' | 'danger'; look?: 'soft' | 'secondary'; children: string }) {
  return (
    <Chip tone={tone} look={look} className="font-mono">
      {children}
    </Chip>
  )
}

function RoleCard({ role }: { role: RoleDetail }) {
  const { name, description, allow, deny, builtin, users, access } = role
  const [editing, setEditing] = useState(false)
  const { busy, error, run } = useAction()
  const matched = groups(access).usable.flatMap((g) => g.sources.flatMap((s) => s.names.map((n) => `${g.kind}:${n}`)))
  const remove = () => {
    if (!confirm(`删除角色「${name}」？\n删掉的角色也从各 agent 身上去掉，它们从下一次运行起失去这些权限。`)) return
    void run(() => api.actOnRole(name, { kind: 'delete' }))
  }
  return (
    <Card>
      <div className="card__header">
        <div className="card__title flex flex-wrap items-center gap-2">
          <span className="font-mono">{name}</span>
          {builtin && <Mono>内置</Mono>}
        </div>
        <p className="card__description">{description}</p>
      </div>
      <div className="card__content flex flex-col gap-3">
        <div className="flex flex-col gap-1 text-sm">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="text-muted">收录</span>
            {allow.length === 0 ? <span className="text-muted">—</span> : allow.map((a) => <Mono key={a}>{a}</Mono>)}
          </div>
          {matched.length > 0 && (
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="text-muted">匹配到（{matched.length}）</span>
              {matched.map((m) => (
                <Mono key={m} look="soft">
                  {m}
                </Mono>
              ))}
            </div>
          )}
          {deny.length > 0 && (
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="text-muted">禁止</span>
              {deny.map((d) => (
                <Mono key={d} tone="danger" look="soft">
                  {d}
                </Mono>
              ))}
            </div>
          )}
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="text-muted">分给</span>
            {name === 'base' ? (
              <span className="text-muted">每个 agent</span>
            ) : users.length === 0 ? (
              <span className="text-muted">还没有 agent（在 agent 配置里勾选）</span>
            ) : (
              users.map((u) => (
                <To key={u.agent} at={{ kind: 'agent', id: u.agent ?? '' }} className="contents">
                  <Chip tone="accent">{u.name}</Chip>
                </To>
              ))
            )}
          </div>
        </div>
        {editing && (
          <div className="flex flex-col gap-3 border-t border-separator pt-3">
            <Form before={role} done={() => setEditing(false)} />
          </div>
        )}
        {error !== null && <Alert>{error}</Alert>}
      </div>
      <div className="card__footer flex gap-2">
        <button type="button" onClick={() => setEditing(!editing)} className={buttonCls('ghost', 'sm')}>
          <Pencil className="size-4" aria-hidden />
          {editing ? '取消' : '编辑'}
        </button>
        {!builtin && (
          <button type="button" disabled={busy} onClick={remove} className={buttonCls('ghost', 'sm')}>
            <Trash2 className="size-4" aria-hidden />
            删除
          </button>
        )}
      </div>
    </Card>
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
    <form onSubmit={submit} className="flex flex-col gap-3">
        {before === null && (
          <Field label="名称" hint="小写字母、数字、- 和 _。建好后不能改">
            <input value={now.name} onChange={(e) => set({ name: e.target.value })} autoCapitalize="off" spellCheck={false} className="input input--secondary input--full-width font-mono" />
          </Field>
        )}
        <Field label="说明" hint="给谁用、管什么">
          <textarea rows={2} value={now.description} onChange={(e) => set({ description: e.target.value })} className="textarea textarea--secondary textarea--full-width" />
        </Field>
        <Rules label="收录（允许）" hint="一行一条，动作:种类:名字，可用通配符，如 use:skill:deploy-*、use:secret:RELAY_*" value={now.allow} items={items} onChange={(allow) => set({ allow })} />
        <Rules label="禁止" hint="优先于所有允许（包括别的角色给的）" value={now.deny} items={items} onChange={(deny) => set({ deny })} />
        <Preview draft={whole} load={api.previewRole} />
        <Submit label="保存" ready={!busy && now.name.trim() !== ''} error={error} cancel={() => done(before === null ? null : before.name)} />
    </form>
  )
}
