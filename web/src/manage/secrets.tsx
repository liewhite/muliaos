import { type FormEvent, useState } from 'react'
import * as api from '../api/client'
import type { Agent, SecretAbout, SecretAction, SecretUsage } from '../api/types'
import { go } from '../route'
import { Field, Select, useAction } from '../ui'
import { Button, Give, Owner, Section, Sheet, Submit, Users } from './parts'

const USAGE: [SecretUsage, string][] = [
  ['shell', '任意命令'],
  ['scripts', '只给 skill 脚本'],
]

const ALL = { page: 'manage', at: { kind: 'secrets' } } as const

/** 值只能设，不能看。别的保存方式（passkey、明文）怎么显示，按 `secret` 的种类在这里分开。 */
export function Secret({ secret, agents }: { secret: SecretAbout; agents: Agent[] }) {
  const { name, description, usage, owner, users } = secret
  const [open, setOpen] = useState<'value' | 'about' | null>(null)
  const { busy, error, run } = useAction()
  const act = (action: SecretAction) => run(() => api.actOnSecret(name, action))
  const remove = () => {
    if (!confirm(`删除 secret「${name}」？用它的命令会开始失败，不能恢复。`)) return
    void run(async () => {
      await api.actOnSecret(name, { kind: 'delete' })
      go(ALL, 'replace')
    })
  }
  return (
    <Sheet
      back={ALL.at}
      title={name}
      error={error}
      actions={
        <>
          <Button look="secondary" disabled={busy} onClick={() => setOpen('value')}>
            换值
          </Button>
          <Button disabled={busy} onClick={() => setOpen('about')}>
            改说明
          </Button>
          <Button look="danger-soft" disabled={busy} onClick={remove}>
            删除
          </Button>
        </>
      }
    >
      {open === 'value' && <Value name={name} done={() => setOpen(null)} />}
      {open === 'about' && <About secret={secret} done={() => setOpen(null)} />}
      <p className="text-sm break-words whitespace-pre-wrap">{description}</p>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm [&_dt]:text-muted">
        <dt>给谁用</dt>
        <dd>{USAGE.find(([value]) => value === usage)?.[1]}</dd>
        <dt>值</dt>
        <dd>加密保存，不显示</dd>
      </dl>
      <Give agents={agents} owner={owner} busy={busy} give={(owner) => void act({ kind: 'give', owner })} />
      <Section title="谁能用">
        <Users users={users} />
      </Section>
    </Sheet>
  )
}

function Value({ name, done }: { name: string; done: () => void }) {
  const [value, setValue] = useState('')
  const { busy, error, run } = useAction()
  const save = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      await api.actOnSecret(name, { kind: 'set', value })
      done()
    })
  }
  return (
    <form onSubmit={save} className="flex flex-col gap-3 rounded-2xl border border-separator p-3">
      <Secretly value={value} onChange={setValue} />
      <Submit label="保存" ready={!busy && value !== ''} error={error} cancel={done} />
    </form>
  )
}

/** 可以有几行（如私钥），原样保存。 */
function Secretly({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  return (
    <Field label="值" hint="原样保存，可以有几行。存好之后不能再看">
      <textarea rows={3} value={value} onChange={(e) => onChange(e.target.value)} autoComplete="off" autoCapitalize="off" spellCheck={false} className="textarea textarea--primary w-full font-mono" />
    </Field>
  )
}

function About({ secret, done }: { secret: SecretAbout; done: () => void }) {
  const [was] = useState({ description: secret.description, usage: secret.usage })
  const [now, setNow] = useState(was)
  const { busy, error, run } = useAction()
  const save = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      await api.actOnSecret(secret.name, {
        kind: 'edit',
        ...(now.description !== was.description && { description: now.description }),
        ...(now.usage !== was.usage && { usage: now.usage }),
      })
      done()
    })
  }
  return (
    <form onSubmit={save} className="flex flex-col gap-3 rounded-2xl border border-separator p-3">
      <Describe {...now} onChange={(change) => setNow({ ...now, ...change })} />
      <Submit label="保存" ready={!busy} error={error} cancel={done} />
    </form>
  )
}

type Described = { description: string; usage: SecretUsage }

function Describe({ description, usage, onChange }: Described & { onChange: (change: Partial<Described>) => void }) {
  return (
    <>
      <Field label="说明" hint="是什么、在哪里用。agent 看得到">
        <textarea rows={2} value={description} onChange={(e) => onChange({ description: e.target.value })} className="textarea textarea--primary w-full" />
      </Field>
      <Field label="给谁用" hint="只给脚本的，agent 不能注入自己写的命令">
        <Select value={usage} options={USAGE} onChange={(usage) => onChange({ usage })} />
      </Field>
    </>
  )
}

export function NewSecret({ agents }: { agents: Agent[] }) {
  const [now, setNow] = useState<Described & { name: string; value: string; owner: string | null }>({ name: '', description: '', usage: 'shell', value: '', owner: null })
  const { busy, error, run } = useAction()
  const set = (change: Partial<typeof now>) => setNow({ ...now, ...change })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      await api.createSecret(now)
      go({ page: 'manage', at: { kind: 'secret', name: now.name } }, 'replace')
    })
  }
  return (
    <div className="h-full overflow-y-auto">
      <form onSubmit={submit} className="mx-auto flex max-w-2xl flex-col gap-4 px-4 py-6">
        <h1 className="text-lg font-medium">新建 secret</h1>
        <Field label="名字" hint="也是环境变量名：大写字母、数字和下划线">
          <input value={now.name} onChange={(e) => set({ name: e.target.value })} autoCapitalize="characters" autoComplete="off" spellCheck={false} className="input input--primary w-full font-mono" />
        </Field>
        <Secretly value={now.value} onChange={(value) => set({ value })} />
        <Describe description={now.description} usage={now.usage} onChange={set} />
        <Owner agents={agents} value={now.owner} onChange={(owner) => set({ owner })} />
        <Submit label="新建" ready={!busy && now.name !== '' && now.value !== ''} error={error} cancel={() => go(ALL)} />
      </form>
    </div>
  )
}
