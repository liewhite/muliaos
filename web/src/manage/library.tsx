import { ChevronRight, Plus, Trash2 } from 'lucide-react'
import { useState } from 'react'
import * as api from '../api/client'
import type { AccessUser, Agent, Resources, Who } from '../api/types'
import { useFetched } from '../feed'
import { McpServers } from '../mcp'
import { AgentPicker } from '../picker'
import { go } from '../route'
import { Page } from '../shell'
import { Alert, buttonCls, Card, CenteredSpinner, Chip, CollapsibleCard, EmptyHint, Field, IconBtn, INPUT, Missing, Tabs, useAction } from '../ui'
import { MemoryBox } from './memory'
import { Button, Section, Sheet, To, Users } from './parts'
import type { Place } from './place'
import { NewSecret, Secret } from './secrets'
import { NewSkill, Skill } from './skills'

type At = Extract<Place, { kind: 'memories' | 'newMemory' | 'memory' | 'skills' | 'newSkill' | 'skill' | 'secrets' | 'newSecret' | 'secret' | 'mcp' }>

type Tab = 'skills' | 'mcp' | 'secrets' | 'memories'
const TABS: [Tab, string][] = [
  ['skills', 'Skill'],
  ['mcp', 'MCP'],
  ['secrets', 'Secret'],
  ['memories', '记忆'],
]

const ALL = ''
const PLATFORM = 'platform'

/** 全部 AI 资源，按种类与归属筛选；一项的详情、新建各是一页。 */
export function Library({ at, agents, changes }: { at: At; agents: Agent[]; changes: number }) {
  switch (at.kind) {
    case 'newMemory':
    case 'memories':
    case 'skills':
    case 'secrets':
    case 'mcp':
      return <Assets tab={at.kind === 'newMemory' ? 'memories' : at.kind} agents={agents} changes={changes} />
    case 'newSkill':
      return <NewSkill agents={agents} />
    case 'newSecret':
      return <NewSecret agents={agents} />
    case 'skill':
      return <Skill key={at.name} name={at.name} file={at.file} agents={agents} changes={changes} />
    case 'memory':
    case 'secret':
      return <One at={at} agents={agents} changes={changes} />
  }
}

function One({ at, agents, changes }: { at: Extract<At, { kind: 'memory' | 'secret' }>; agents: Agent[]; changes: number }) {
  const { value, error } = useFetched('resources', changes, api.resources)
  const back = { page: 'manage' as const, at: { kind: at.kind === 'memory' ? ('memories' as const) : ('secrets' as const) } }
  if (value === null)
    return (
      <Page title="AI 资产" back={back}>
        <Missing error={error} />
      </Page>
    )
  const secret = at.kind === 'secret' ? value.secrets.find((s) => s.name === at.name) : undefined
  const memory = at.kind === 'memory' ? value.memories.find((m) => m.at === `memory/${at.at}`) : undefined
  if (secret !== undefined) return <Secret key={secret.name} secret={secret} agents={agents} />
  if (memory !== undefined) return <Memory key={memory.at} memory={memory} changes={changes} />
  return (
    <Page title="AI 资产" back={back}>
      <EmptyHint>没有这一份，可能已经删除了</EmptyHint>
    </Page>
  )
}

function Assets({ tab, agents, changes }: { tab: Tab; agents: Agent[]; changes: number }) {
  const { value, error } = useFetched('resources', changes, api.resources)
  const mcp = useFetched('mcp', changes, api.mcpServers)
  const [owner, setOwner] = useState(ALL)
  const mine = (who: Who | null) => owner === ALL || (owner === PLATFORM ? who === null : who?.agent === owner)
  const lists = {
    skills: value?.skills.filter((s) => mine(s.owner)) ?? [],
    secrets: value?.secrets.filter((s) => mine(s.owner)) ?? [],
    memories: value?.memories.filter((m) => mine(m.owner)) ?? [],
    mcp: mcp.value?.filter((m) => mine(m.owner)) ?? [],
  }
  return (
    <Page title="AI 资产">
      <p className="text-sm text-muted">
        每项 AI 资产都归平台或某个 agent。agent 对它能做什么按权限 <code className="font-mono">动作:种类:名字</code> 算：动作是 use（用）与 write（改），主人两者都有，其余来自它的角色（每个 agent 都有 base）与自己的规则；admin 能改全部。
      </p>
      {error !== null && <Alert title={value === null ? '加载失败' : '重新加载失败，显示的是之前的内容'}>{error}</Alert>}
      <div className="max-w-xs">
        <AgentPicker
          label="归属"
          value={owner}
          onChange={setOwner}
          agents={agents}
          keyOf={(a) => a.id}
          fixed={[
            { id: ALL, label: '全部' },
            { id: PLATFORM, label: '平台' },
          ]}
        />
      </div>
      <Tabs<Tab> label="资产种类" value={tab} tabs={TABS.map(([t, name]) => [t, `${name}（${lists[t].length}）`])} onChange={(t) => go({ page: 'manage', at: { kind: t } })} />
      {value === null ? (
        error === null && <CenteredSpinner />
      ) : tab === 'skills' ? (
        <div className="flex flex-col gap-3">
          <div>
            <To at={{ kind: 'newSkill' }} className={buttonCls('secondary', 'sm')}>
              <Plus className="size-4" aria-hidden />
              新建 skill
            </To>
          </div>
          <div className="flex flex-col gap-2">
            {lists.skills.length === 0 && <EmptyHint>没有 skill</EmptyHint>}
            {lists.skills.map((s) => (
              <Card key={s.name}>
                <div className="card__header">
                  <To at={{ kind: 'skill', name: s.name, file: 'SKILL.md' }} className="hover:underline">
                    <h3 className="card__title font-mono text-base">{s.name}</h3>
                  </To>
                  <p className="card__description">{s.description}</p>
                </div>
                <div className="card__content">
                  <Access owner={s.owner} users={s.users} />
                </div>
              </Card>
            ))}
          </div>
        </div>
      ) : tab === 'secrets' ? (
        <div className="flex flex-col gap-3">
          <div>
            <To at={{ kind: 'newSecret' }} className={buttonCls('secondary', 'sm')}>
              <Plus className="size-4" aria-hidden />
              新建 secret
            </To>
          </div>
          <div className="flex flex-col gap-2">
            {lists.secrets.length === 0 && <EmptyHint>没有 secret</EmptyHint>}
            {lists.secrets.map((s) => (
              <Card key={s.name}>
                <div className="card__header">
                  <To at={{ kind: 'secret', name: s.name }} className="hover:underline">
                    <h3 className="card__title font-mono text-base">{s.name}</h3>
                  </To>
                  <p className="card__description">{s.description}</p>
                </div>
                <div className="card__content">
                  <Access owner={s.owner} users={s.users} />
                </div>
              </Card>
            ))}
          </div>
        </div>
      ) : tab === 'memories' ? (
        <div className="flex flex-col gap-3">
          <p className="text-sm text-muted">
            agent 能用（use）的每一块记忆每次运行都全文放进指令，能改（write）的直接改它。私有记忆只属于它的 agent；共享记忆在角色里写 <code className="font-mono">*:memory:名字</code>{' '}
            分给一组 agent（成员能用也能改），只读写 <code className="font-mono">use:memory:名字</code>。全局记忆总是存在、人人可读。
          </p>
          <CollapsibleCard title="新建共享记忆">
            <NewMemory />
          </CollapsibleCard>
          <div className="flex flex-col gap-2">
            {lists.memories.length === 0 && <EmptyHint>没有记忆</EmptyHint>}
            {lists.memories.map((m) => (
              <MemoryRow key={m.at} memory={m} max={value.max_memory} changes={changes} />
            ))}
          </div>
        </div>
      ) : (
        <McpServers agents={agents} changes={changes} />
      )}
    </Page>
  )
}

/** 资源归谁、被谁用。 */
function Access({ owner, users }: { owner: Who | null; users: AccessUser[] }) {
  return (
    <div className="flex flex-wrap items-center gap-1.5 text-xs">
      {owner === null ? <Chip look="secondary">平台</Chip> : <Chip tone="accent">{owner.name}</Chip>}
      {users.length === 0 ? (
        <Chip tone="warning">没有 agent 在用</Chip>
      ) : users.every((u) => u.via.kind === 'everyone') ? (
        <span className="text-muted">全部 agent 都能用</span>
      ) : (
        <>
          <span className="text-muted">被这些 agent 使用</span>
          {users.map((u) => (
            <Chip key={u.agent.agent}>{u.agent.name}</Chip>
          ))}
        </>
      )}
    </div>
  )
}

/** 一块记忆：左边展开箭头，中间名字，展开了就地改。 */
function MemoryRow({ memory, max, changes }: { memory: Resources['memories'][number]; max: number; changes: number }) {
  const [open, setOpen] = useState(false)
  const { busy, error, run } = useAction()
  const title = memory.name ?? `${memory.owner?.name ?? ''}（私有）`
  const remove = () => {
    if (!confirm(`删除「${memory.name}」？\n用它的 agent 从下一次运行起就看不到这些内容了。`)) return
    void run(() => api.actOnResource({ kind: 'delete', at: memory.at }))
  }
  return (
    <Card>
      <div className="card__content flex flex-col gap-2">
        <div className="flex flex-row items-center gap-3">
          <IconBtn Icon={ChevronRight} label="编辑" className={open ? '[&_svg]:rotate-90' : ''} onClick={() => setOpen(!open)} />
          <div className="min-w-0 flex-1">
            <div className="font-mono font-medium">{title}</div>
            <div className={`truncate font-mono text-xs ${memory.length > max ? 'text-danger' : 'text-muted'}`}>
              {memory.at} · {memory.length} / {max} 字
            </div>
          </div>
          {!memory.permanent && memory.name !== null && <IconBtn Icon={Trash2} label={`删除 ${memory.name}`} disabled={busy} onClick={remove} />}
        </div>
        <Access owner={memory.owner} users={memory.users} />
        {error !== null && <Alert>{error}</Alert>}
        {open && <MemoryBox at={memory.at} changes={changes} />}
      </div>
    </Card>
  )
}

function Memory({ memory, changes }: { memory: Resources['memories'][number]; changes: number }) {
  const { at, name, owner, permanent, users } = memory
  const { busy, error, run } = useAction()
  const remove = () => {
    if (!confirm(`删除共享记忆「${name}」？不能恢复。`)) return
    void run(async () => {
      await api.actOnResource({ kind: 'delete', at })
      go({ page: 'manage', at: { kind: 'memories' } }, 'replace')
    })
  }
  return (
    <Sheet
      back={{ kind: 'memories' }}
      title={name ?? `${owner?.name} 的记忆`}
      error={error}
      {...(!permanent && {
        actions: (
          <Button look="danger-soft" disabled={busy} onClick={remove}>
            删除
          </Button>
        ),
      })}
    >
      <MemoryBox at={at} changes={changes} />
      {name !== null && (
        <Section title="谁能用">
          <Users users={users} />
        </Section>
      )}
    </Sheet>
  )
}

function NewMemory() {
  const [name, setName] = useState('')
  const { busy, error, run } = useAction()
  const create = () =>
    void run(async () => {
      await api.actOnResource({ kind: 'write', at: `memory/${name.trim()}`, text: '', version: null, owner: null })
      setName('')
    })
  return (
    <>
      <Field label="名字" hint="小写字母、数字、- 和 _">
        <input placeholder="trading" value={name} onChange={(e) => setName(e.target.value)} autoCapitalize="off" spellCheck={false} className={`${INPUT} font-mono`} />
      </Field>
      {error !== null && <Alert>{error}</Alert>}
      <div>
        <button type="button" disabled={busy || name.trim() === ''} onClick={create} className={buttonCls()}>
          新建
        </button>
      </div>
    </>
  )
}
