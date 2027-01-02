import { type FormEvent, useEffect, useState } from 'react'
import * as api from '../api/client'
import { Page } from '../shell'
import type { Agent, Algorithm, Passkey, PasskeyBox, SecretAbout, SecretAction, SecretLock, SecretUsage, SecretValue } from '../api/types'
import { identify } from '../keypair'
import * as passkey from '../passkey'
import { go } from '../route'
import { Secretly } from '../secret-value'
import { Unable } from '../api/client'
import { Card, Field, Select, time, useAction } from '../ui'
import { Button, Give, Owner, Section, Sheet, Submit, Users } from './parts'

const USAGE: [SecretUsage, string][] = [
  ['shell', '任意命令'],
  ['scripts', '只给 skill 脚本和 MCP server'],
  ['sign', '只能签名，私钥谁也拿不到'],
]

type Lock = SecretLock['kind']
const LOCK: [Lock, string][] = [
  ['server', '服务端加密：agent 随时能用'],
  ['passkey', 'passkey 加密：每次用都要你解开'],
  ['plain', '明文：不保密的配置'],
]

const CONTENT: [Algorithm | 'text', string][] = [
  ['text', '一段文字（口令、token……）'],
  ['ed25519', 'ed25519 私钥（SSH、Solana）'],
  ['secp256k1', 'secp256k1 私钥（以太坊）'],
]

const ALL = { page: 'manage', at: { kind: 'secrets' } } as const

/** 保密的值只能设，不能看。 */
export function Secret({ secret, agents }: { secret: SecretAbout; agents: Agent[] }) {
  const { name, description, usage, owner, users, lock, rows, lent } = secret
  const [open, setOpen] = useState<'value' | 'about' | 'lend' | null>(null)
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
          {lock.kind === 'passkey' && usage !== 'sign' && (
            <Button disabled={busy} onClick={() => setOpen('lend')}>
              准许用一段时间
            </Button>
          )}
          <Button look="danger-soft" disabled={busy} onClick={remove}>
            删除
          </Button>
        </>
      }
    >
      {open === 'value' && <Value secret={secret} done={() => setOpen(null)} />}
      {open === 'about' && <About secret={secret} done={() => setOpen(null)} />}
      {open === 'lend' && lock.kind === 'passkey' && <Lend name={name} sealed={lock.sealed} agents={agents} done={() => setOpen(null)} />}
      <p className="text-sm break-words whitespace-pre-wrap">{description}</p>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm [&_dt]:text-muted">
        <dt>给谁用</dt>
        <dd>{USAGE.find(([value]) => value === usage)?.[1]}</dd>
        <dt>值</dt>
        <dd className="min-w-0 break-words">
          {lock.kind === 'plain' ? <span className="font-mono">{lock.value}</span> : LOCK.find(([kind]) => kind === lock.kind)?.[1]}
          {lock.kind === 'passkey' && `（绑在 ${lock.sealed.rp}）`}
        </dd>
        {rows.map(({ label, value }) => (
          <div key={label} className="contents">
            <dt>{label}</dt>
            <dd className="min-w-0 font-mono break-all">{value}</dd>
          </div>
        ))}
      </dl>
      <Give agents={agents} owner={owner} busy={busy} give={(owner) => void act({ kind: 'give', owner })} />
      {lent.length > 0 && (
        <Section title="现在不用问你就能用的">
          <ul className="flex flex-col gap-2">
            {lent.map(({ id, agent, until }) => (
              <li key={id} className="flex items-center gap-2 text-sm">
                {agent.name}
                <span className="text-xs text-muted">到 {time(until)}</span>
                <span className="ml-auto">
                  <Button disabled={busy} onClick={() => void act({ kind: 'take_back', id })}>
                    收回
                  </Button>
                </span>
              </li>
            ))}
          </ul>
        </Section>
      )}
      <Section title="谁能用">
        <Users users={users} />
      </Section>
    </Sheet>
  )
}

/** 一个新的值：是什么、怎么存、给谁用。 */
type Draft = { text: string; lock: Lock; content: Algorithm | 'text'; usage: SecretUsage }

/** 在提交的那次点击里直接调：可能要用 passkey。 */
async function valueOf(name: string, { text, lock, content, usage }: Draft, known: Passkey[]): Promise<SecretValue> {
  const algorithm = content === 'text' ? null : content
  switch (lock) {
    case 'plain':
      return { kind: 'plain', text }
    case 'server':
      return { kind: 'server', text, algorithm }
    case 'passkey': {
      const identity = algorithm === null ? null : identify(algorithm, text)
      return { kind: 'passkey', sealed: await passkey.seal(known, passkey.purpose(name, usage, algorithm), text), identity }
    }
  }
}

function useKnown(): Passkey[] | null {
  const [known, setKnown] = useState<Passkey[] | null>(null)
  useEffect(() => void api.passkeys().then(setKnown, () => setKnown(null)), [])
  return known
}

/** `known` 还没拿到时不能用 passkey：会以为一把都没有，又建一把。 */
function ValueFields({ now, known, onChange }: { now: Draft; known: Passkey[] | null; onChange: (change: Partial<Draft>) => void }) {
  const pair = now.content !== 'text'
  const locks = LOCK.filter(([lock]) => (lock !== 'passkey' || (known !== null && passkey.available()) || now.lock === 'passkey') && (lock !== 'plain' || !pair))
  return (
    <>
      <Field label="内容">
        <Select value={now.content} options={CONTENT} onChange={(content) => onChange({ content, ...(content === 'text' ? now.usage === 'sign' && { usage: 'shell' } : { usage: 'sign', ...(now.lock === 'plain' && { lock: 'server' }) }) })} />
      </Field>
      <Secretly value={now.text} onChange={(text) => onChange({ text })} {...(now.lock === 'plain' && { hint: '原样保存，以后在这里看得到' })} />
      <Field label="怎么存" {...(!passkey.available() && { hint: 'passkey 只有在正式的域名下才能用' })}>
        <Select value={now.lock} options={locks} onChange={(lock) => onChange({ lock })} />
      </Field>
      <Scope usage={now.usage} pair={pair} onChange={(usage) => onChange({ usage })} />
    </>
  )
}

function Scope({ usage, pair, onChange }: { usage: SecretUsage; pair: boolean; onChange: (usage: SecretUsage) => void }) {
  return (
    <Field label="给谁用" hint="只给脚本的，agent 不能注入自己写的命令">
      <Select value={usage} options={USAGE.filter(([u]) => u !== 'sign' || pair)} onChange={onChange} />
    </Field>
  )
}

function Value({ secret, done }: { secret: SecretAbout; done: () => void }) {
  const [now, setNow] = useState<Draft>({ text: '', lock: secret.lock.kind, content: secret.identity?.algorithm ?? 'text', usage: secret.usage })
  const known = useKnown()
  const { busy, error, run } = useAction()
  const save = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      await api.actOnSecret(secret.name, { kind: 'set', usage: now.usage, value: await valueOf(secret.name, now, known ?? []) })
      done()
    })
  }
  return (
    <form onSubmit={save} className="flex flex-col gap-3 rounded-2xl border border-separator p-3">
      <ValueFields now={now} known={known} onChange={(change) => setNow({ ...now, ...change })} />
      <Submit label="保存" ready={!busy && now.text !== '' && (now.lock !== 'passkey' || known !== null)} error={error} cancel={done} />
    </form>
  )
}

const HOURS: [string, string][] = [
  ['60', '1 小时'],
  ['480', '8 小时'],
  ['1440', '24 小时'],
]

/** 触发器、MCP server 用的时候没法当场问用户，要先准许一段时间。 */
function Lend({ name, sealed, agents, done }: { name: string; sealed: PasskeyBox; agents: Agent[]; done: () => void }) {
  const [agent, setAgent] = useState(agents[0]?.id ?? '')
  const [minutes, setMinutes] = useState('480')
  const { busy, error, run } = useAction()
  const lend = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      const [value = ''] = await passkey.unseal([{ sealed, abouts: [name] }])
      await api.actOnSecret(name, { kind: 'lend', agent, sealed, value, minutes: Number(minutes) })
      done()
    })
  }
  return (
    <form onSubmit={lend} className="flex flex-col gap-3 rounded-2xl border border-separator p-3">
      <Field label="给哪个 agent" hint="触发器和 MCP server 没法当场请你解开，要先准许。服务端重启就作废">
        <Select value={agent} options={agents.map((a) => [a.id, a.name])} onChange={setAgent} />
      </Field>
      <Field label="多久">
        <Select value={minutes} options={HOURS} onChange={setMinutes} />
      </Field>
      <Submit label="用 passkey 解开" ready={!busy && agent !== ''} error={error} cancel={done} />
    </form>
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
      <Describe value={now.description} onChange={(description) => setNow({ ...now, description })} />
      {secret.usage !== 'sign' && <Scope usage={now.usage} pair={false} onChange={(usage) => setNow({ ...now, usage })} />}
      <Submit label="保存" ready={!busy} error={error} cancel={done} />
    </form>
  )
}

function Describe({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  return (
    <Field label="说明" hint="是什么、在哪里用。agent 看得到">
      <textarea rows={2} value={value} onChange={(e) => onChange(e.target.value)} className="textarea textarea--secondary textarea--full-width" />
    </Field>
  )
}

export function NewSecret({ agents }: { agents: Agent[] }) {
  const [now, setNow] = useState<Draft & { name: string; description: string; owner: string | null }>({ name: '', description: '', text: '', lock: 'server', content: 'text', usage: 'shell', owner: null })
  const known = useKnown()
  const { busy, error, run } = useAction()
  const set = (change: Partial<typeof now>) => setNow({ ...now, ...change })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      const { name, description, usage, owner } = now
      // 先看名字：不然 passkey 确认过了服务端才拒绝
      if (!/^[A-Z][A-Z0-9_]{0,127}$/.test(name)) throw new Unable('名字要大写字母开头，只用大写字母、数字和下划线')
      await api.createSecret({ name, description, usage, owner, value: await valueOf(name, now, known ?? []) })
      go({ page: 'manage', at: { kind: 'secret', name: now.name } }, 'replace')
    })
  }
  return (
    <Page title="新建 secret" back={{ page: 'manage', at: { kind: 'secrets' } }}>
      <Card>
      <form onSubmit={submit} className="card__content flex flex-col gap-4">
        <Field label="名字" hint="也是环境变量名：大写字母、数字和下划线">
          <input value={now.name} onChange={(e) => set({ name: e.target.value })} autoCapitalize="characters" autoComplete="off" spellCheck={false} className="input input--secondary input--full-width font-mono" />
        </Field>
        <Describe value={now.description} onChange={(description) => set({ description })} />
        <ValueFields now={now} known={known} onChange={set} />
        <Owner agents={agents} value={now.owner} onChange={(owner) => set({ owner })} />
        <Submit label="新建" ready={!busy && now.name !== '' && now.text !== ''} error={error} cancel={() => go(ALL)} />
      </form>
      </Card>
    </Page>
  )
}
