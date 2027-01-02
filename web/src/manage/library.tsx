import { type ReactNode, useState } from 'react'
import * as api from '../api/client'
import type { Agent, Resources } from '../api/types'
import { type Fetched, useFetched } from '../feed'
import { Alert, Missing, Nothing, Panes, useAction } from '../ui'
import { go } from '../route'
import { MemoryBox } from './memory'
import { Button, Row, Section, Sheet, Submit, To, Users } from './parts'
import type { Place } from './place'
import { NewSecret, Secret } from './secrets'
import { NewSkill, Skill } from './skills'

/** 各类资源。加一类：这里加一行，列表和右边的内容在 `Library` 里各加一段。 */
const KINDS = [
  { kind: 'memories', create: 'newMemory', name: '记忆' },
  { kind: 'skills', create: 'newSkill', name: 'skill' },
  { kind: 'secrets', create: 'newSecret', name: 'secret' },
] as const

type At = Extract<Place, { kind: 'memories' | 'newMemory' | 'memory' | 'skills' | 'newSkill' | 'skill' | 'secrets' | 'newSecret' | 'secret' }>

const LIST = {
  memories: 'memories',
  newMemory: 'memories',
  memory: 'memories',
  skills: 'skills',
  newSkill: 'skills',
  skill: 'skills',
  secrets: 'secrets',
  newSecret: 'secrets',
  secret: 'secrets',
} as const

export function Library({ at, agents, changes }: { at: At; agents: Agent[]; changes: number }) {
  const all = useFetched('resources', changes, api.resources)
  const now = LIST[at.kind]
  const create = KINDS.find((k) => k.kind === now)?.create ?? 'newMemory'
  const list = (
    <>
      <div className="flex items-center gap-1 px-4 py-3">
        {KINDS.map(({ kind, name }) => (
          <To key={kind} at={{ kind }} current={kind === now} className={`button button--sm ${kind === now ? 'button--secondary' : 'button--ghost'}`}>
            {name}
          </To>
        ))}
        <To at={{ kind: create }} className="button button--primary button--sm ml-auto">
          新建
        </To>
      </div>
      {all.error !== null && <Alert>资源没有更新：{all.error}</Alert>}
      <ul className="min-h-0 flex-1 overflow-y-auto px-2 pb-4">{all.value === null ? all.error === null && <Missing error={null} /> : <Rows at={at} all={all.value} />}</ul>
    </>
  )
  return (
    <Panes label="AI 资源" list={list} open={at.kind !== now}>
      <Shown at={at} all={all} agents={agents} changes={changes} />
    </Panes>
  )
}

function Rows({ at, all }: { at: At; all: Resources }): ReactNode {
  const empty = (text: string) => <li className="p-4 text-center text-sm text-muted">{text}</li>
  switch (LIST[at.kind]) {
    case 'memories':
      return all.memories.map((m) => (
        <li key={m.at}>
          <Row
            at={{ kind: 'memory', at: m.at.slice('memory/'.length) }}
            active={at.kind === 'memory' && m.at === `memory/${at.at}`}
            title={m.name ?? m.owner?.name ?? ''}
            tag={m.name === null ? '私有' : '共享'}
            about={`${m.length} / ${all.max_memory} 字`}
          />
        </li>
      ))
    case 'skills':
      if (all.skills.length === 0) return empty('还没有 skill。可以在这里建，也可以让 agent 建')
      return all.skills.map((s) => (
        <li key={s.name}>
          <Row at={{ kind: 'skill', name: s.name, file: 'SKILL.md' }} active={at.kind === 'skill' && at.name === s.name} title={s.name} tag={s.owner?.name ?? '平台'} about={s.description} />
        </li>
      ))
    case 'secrets':
      if (all.secrets.length === 0) return empty('还没有 secret')
      return all.secrets.map((s) => (
        <li key={s.name}>
          <Row at={{ kind: 'secret', name: s.name }} active={at.kind === 'secret' && at.name === s.name} title={s.name} tag={s.owner?.name ?? '平台'} about={s.description} />
        </li>
      ))
  }
}

function Shown({ at, all: { value, error }, agents, changes }: { at: At; all: Fetched<Resources>; agents: Agent[]; changes: number }) {
  switch (at.kind) {
    case 'memories':
      return <Nothing>记忆每次运行都整块给 agent 看：全局的人人可读，私有的只有它自己</Nothing>
    case 'skills':
      return <Nothing>skill 是可复用的做法和脚本，agent 用到时才读</Nothing>
    case 'secrets':
      return <Nothing>secret 注入命令的环境变量，agent 看不到值</Nothing>
    case 'newMemory':
      return <NewMemory />
    case 'newSkill':
      return <NewSkill agents={agents} />
    case 'newSecret':
      return <NewSecret agents={agents} />
    case 'skill':
      return <Skill key={at.name} name={at.name} file={at.file} agents={agents} changes={changes} />
    case 'memory':
    case 'secret': {
      if (value === null) return <Missing error={error} />
      const secret = at.kind === 'secret' ? value.secrets.find((s) => s.name === at.name) : undefined
      const memory = at.kind === 'memory' ? value.memories.find((m) => m.at === `memory/${at.at}`) : undefined
      if (secret !== undefined) return <Secret key={secret.name} secret={secret} agents={agents} />
      if (memory !== undefined) return <Memory key={memory.at} memory={memory} changes={changes} />
      return <Nothing>没有这一份，可能已经删除了</Nothing>
    }
  }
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
  const [text, setText] = useState('')
  const { busy, error, run } = useAction()
  const create = () =>
    void run(async () => {
      await api.actOnResource({ kind: 'write', at: `memory/${name}`, text, version: null, owner: null })
      go({ page: 'manage', at: { kind: 'memory', at: name } }, 'replace')
    })
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault()
        create()
      }}
      className="mx-auto flex h-full max-w-2xl flex-col gap-4 overflow-y-auto px-4 py-6"
    >
      <h1 className="text-lg font-medium">新建共享记忆</h1>
      <p className="text-sm text-muted">给几个 agent 一起看。建好后用规则 use:memory:名字 给谁能看，通常加在一个角色上。</p>
      <input aria-label="名字" placeholder="名字：小写字母、数字和 -" value={name} onChange={(e) => setName(e.target.value)} autoCapitalize="off" spellCheck={false} className="input input--secondary input--full-width" />
      <textarea aria-label="内容" placeholder="内容" rows={12} value={text} onChange={(e) => setText(e.target.value)} className="textarea textarea--secondary textarea--full-width" />
      <Submit label="新建" ready={!busy && name.trim() !== ''} error={error} cancel={() => go({ page: 'manage', at: { kind: 'memories' } })} />
    </form>
  )
}
