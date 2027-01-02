import { type FormEvent, useEffect, useState } from 'react'
import * as api from './api/client'
import { sign } from './keypair'
import * as passkey from './passkey'
import { Secretly } from './secret-value'
import { base64 } from '@scure/base'
import type { Card, CardReply, Handed, Passkey, Question, Todo, Wanted } from './api/types'
import { ChevronRight, CircleHelp, ClipboardCheck, Inbox, KeyRound, type LucideIcon, ShieldQuestion, SquareKanban } from 'lucide-react'
import { Markdown } from './markdown'
import { Alert, buttonCls, CODE_BLOCK, Link, relative, Select, useAction } from './ui'

/** 待办的类别：图标与颜色。 */
const KINDS: Record<Card['kind'], { Icon: LucideIcon; border: string; tint: string; what: string }> = {
  approval: { Icon: ShieldQuestion, border: 'border-warning/40', tint: 'text-warning', what: '要你批准' },
  questions: { Icon: CircleHelp, border: 'border-accent', tint: 'text-accent', what: '在问你' },
  secret: { Icon: KeyRound, border: 'border-warning/40', tint: 'text-warning', what: '要你填写 secret' },
  unlock: { Icon: KeyRound, border: 'border-warning/40', tint: 'text-warning', what: '要用你锁着的 secret' },
  sign: { Icon: KeyRound, border: 'border-warning/40', tint: 'text-warning', what: '要你签名' },
}

/** 等用户处理的一张卡。`item`、`position`：是哪条回复里的第几个调用；`mark`：答的是哪张卡。
 * `away`：不在这个会话里显示（通知页），头部带上是谁、去会话的链接。 */
export function AskCard({
  session,
  item,
  position,
  mark,
  card,
  away,
}: {
  session: string
  item: number
  position: number
  mark: string
  card: Card
  away?: { agent: string; at: number }
}) {
  const { busy, error, run } = useAction()
  const send = (reply: CardReply) => api.answer(session, { item, position, mark, reply })
  const answering: Answering = { busy, reply: (reply) => void run(() => send(reply)), make: (reply) => void run(async () => send(await reply())) }
  const kind = KINDS[card.kind]
  return (
    <div className={`flex scroll-mt-4 flex-col gap-2 self-stretch rounded-xl border ${kind.border} bg-surface p-3 shadow-sm`}>
      <div className="flex flex-wrap items-center gap-1.5 text-sm">
        <kind.Icon className={`size-4 shrink-0 ${kind.tint}`} aria-hidden />
        {away !== undefined && <span className="font-medium">{away.agent}</span>}
        <span>{kind.what}</span>
        {away !== undefined && <span className="text-muted">{relative(away.at)}</span>}
        {away !== undefined && (
          <Link to={{ page: 'session', id: session }} className="ml-auto flex items-center gap-0.5 text-xs text-accent hover:underline">
            去会话
            <ChevronRight className="size-3.5" aria-hidden />
          </Link>
        )}
      </div>
      <Body card={card} toSign={(at) => api.toSign(session, { item, position, mark }, at)} {...answering} />
      {error !== null && <Alert>{error}</Alert>}
    </div>
  )
}

function Body({ card, toSign, ...answering }: { card: Card; toSign: (at: number) => Promise<string> } & Answering) {
  switch (card.kind) {
    case 'questions':
      return <Questions questions={card.questions} {...answering} />
    case 'approval':
      return <Approval title={card.title} what={card.what} {...answering} />
    case 'secret':
      return <Fill card={card} {...answering} />
    case 'unlock':
      return <Unlock card={card} {...answering} />
    case 'sign':
      return <Sign card={card} toSign={toSign} {...answering} />
  }
}

/** 给用户看的一句话。 */
export function gistOf(card: Card): string {
  switch (card.kind) {
    case 'questions':
      return card.questions.map((q) => q.question).join(' ')
    case 'approval':
    case 'unlock':
      return card.title
    case 'secret':
      return `填写 secret ${card.name}：${card.description}`
    case 'sign':
      return `${card.title}（${card.key}）`
  }
}

/** 全部等用户处理的：会话里的卡和交给他的 issue，按现状列，处理掉就没了。卡就地处理，审核就地通过。 */
export function Todos({ todos, handed }: { todos: Todo[]; handed: Handed[] }) {
  const count = todos.length + handed.length
  if (count === 0) return null
  return (
    <section aria-label="待你处理" className="flex flex-col gap-2">
      <div className="flex items-center gap-1.5 pt-1 text-sm font-medium">
        <Inbox className="size-4" aria-hidden />
        待你处理（{count}）
      </div>
      {todos.map((todo) => (
        <AskCard key={todo.mark} session={todo.session} item={todo.item} position={todo.position} mark={todo.mark} card={todo.card} away={{ agent: todo.agent_name, at: todo.at }} />
      ))}
      {handed.map((issue) => (
        <HandedCard key={issue.id} issue={issue} />
      ))}
    </section>
  )
}

const WANTED: Record<Wanted, { Icon: LucideIcon; border: string; tint: string; what: string }> = {
  review: { Icon: ClipboardCheck, border: 'border-accent', tint: 'text-accent', what: '请你审核' },
  handle: { Icon: SquareKanban, border: 'border-warning/40', tint: 'text-warning', what: '等你处理' },
}

/** 交给用户的一个 issue：交接的话、去 issue 的链接；审核的就地通过，打回去 issue 页写理由。 */
function HandedCard({ issue: { id, title, wanted, by, said, at } }: { issue: Handed }) {
  const { busy, error, run } = useAction()
  const kind = WANTED[wanted]
  return (
    <div className={`flex flex-col gap-2 rounded-xl border ${kind.border} bg-surface p-3 shadow-sm`}>
      <div className="flex flex-wrap items-center gap-1.5 text-sm">
        <kind.Icon className={`size-4 shrink-0 ${kind.tint}`} aria-hidden />
        {by !== null && <span className="font-medium">{by}</span>}
        <span>{kind.what}</span>
        <span className="text-muted">{relative(at)}</span>
        <Link to={{ page: 'issue', id }} className="ml-auto flex items-center gap-0.5 text-xs text-accent hover:underline">
          去 issue
          <ChevronRight className="size-3.5" aria-hidden />
        </Link>
      </div>
      <div className="text-sm font-medium">
        #{id} {title}
      </div>
      {said !== null && (
        <div className="max-h-40 overflow-hidden text-sm text-muted">
          <Markdown text={said} />
        </div>
      )}
      {error !== null && <Alert>{error}</Alert>}
      {wanted === 'review' && (
        <div className="flex gap-2">
          <button type="button" disabled={busy} onClick={() => void run(() => api.actOnIssue(id, { kind: 'approve' }))} className={buttonCls('primary', 'sm')}>
            通过
          </button>
          <Link to={{ page: 'issue', id, sendBack: true }} className={buttonCls('danger-soft', 'sm')}>
            打回
          </Link>
        </div>
      )}
    </div>
  )
}

type Given = { chosen: string[]; other: string }
type Replying = { busy: boolean; reply: (reply: CardReply) => void }
/** `make`：答复要先在这个页面里做出来，比如用 passkey。 */
type Answering = Replying & { make: (reply: () => Promise<CardReply>) => void }
type Of<K extends Card['kind']> = Extract<Card, { kind: K }>

function Questions({ questions, busy, reply }: { questions: Question[] } & Replying) {
  const [given, give] = useState<Given[]>(() => questions.map(() => ({ chosen: [], other: '' })))
  const set = (i: number, now: Given) => give((all) => all.map((old, j) => (i === j ? now : old)))
  const answers = given.map(({ chosen, other }) => (other.trim() === '' ? chosen : [...chosen, other.trim()]))
  return (
    <>
      {questions.map((q, i) => {
        const mine = given[i] ?? { chosen: [], other: '' }
        const toggle = (label: string) => {
          const had = mine.chosen.includes(label)
          if (!q.multi_select) set(i, { chosen: had ? [] : [label], other: '' })
          else set(i, { ...mine, chosen: had ? mine.chosen.filter((c) => c !== label) : [...mine.chosen, label] })
        }
        return (
          <fieldset key={i} className="flex flex-col gap-2">
            <legend className="mb-2">
              <span className="mr-2 rounded-md bg-accent/10 px-1.5 py-0.5 text-xs text-accent">{q.header}</span>
              <span className="text-sm font-medium">{q.question}</span>
              {q.multi_select && <span className="ml-1 text-xs text-muted">可多选</span>}
            </legend>
            {q.options.map(({ label, description }) => (
              <button
                key={label}
                type="button"
                aria-pressed={mine.chosen.includes(label)}
                onClick={() => toggle(label)}
                className={`rounded-lg border px-3 py-2 text-left text-sm ${mine.chosen.includes(label) ? 'border-accent bg-accent/10' : 'border-separator hover:bg-default'}`}
              >
                <span className="block">{label}</span>
                {description !== '' && <span className="block text-xs text-muted">{description}</span>}
              </button>
            ))}
            <input
              aria-label={`${q.header}：其他`}
              placeholder="其他（自己写）"
              value={mine.other}
              onChange={(e) => set(i, { chosen: q.multi_select ? mine.chosen : [], other: e.target.value })}
              className="input input--secondary input--full-width"
            />
          </fieldset>
        )
      })}
      <div className="flex justify-end gap-2">
        <button type="button" disabled={busy} onClick={() => reply({ kind: 'declined', reason: '' })} className="button button--ghost button--sm">
          不答
        </button>
        <button
          type="button"
          disabled={busy || answers.some((a) => a.length === 0)}
          onClick={() => reply({ kind: 'chosen', answers })}
          className="button button--primary button--sm"
        >
          提交
        </button>
      </div>
    </>
  )
}

function Approval({ title, what, busy, reply }: { title: string; what: string } & Replying) {
  const [why, setWhy] = useState('')
  return (
    <>
      <div className="text-sm font-medium">{title}</div>
      <pre className={CODE_BLOCK}>{what}</pre>
      <input aria-label="不同意的理由" placeholder="不同意的话，可以说为什么" value={why} onChange={(e) => setWhy(e.target.value)} className="input input--secondary input--full-width" />
      <div className="flex flex-wrap justify-end gap-2">
        <button type="button" disabled={busy} onClick={() => reply({ kind: 'declined', reason: why })} className="button button--danger-soft button--sm">
          不同意
        </button>
        <button type="button" disabled={busy} onClick={() => reply({ kind: 'approved', always: true })} className="button button--secondary button--sm">
          以后都同意
        </button>
        <button type="button" disabled={busy} onClick={() => reply({ kind: 'approved', always: false })} className="button button--primary button--sm">
          同意
        </button>
      </div>
    </>
  )
}

const what = CODE_BLOCK

/** 填的值不经过聊天。 */
function Fill({ card: { name, description, usage, replaces }, busy, reply, make }: { card: Of<'secret'> } & Answering) {
  const [value, setValue] = useState('')
  const [locked, lock] = useState(replaces?.locked ?? false)
  const [known, setKnown] = useState<Passkey[] | null>(null)
  useEffect(() => void api.passkeys().then(setKnown, () => setKnown(null)), [])
  const submit = (e: FormEvent) => {
    e.preventDefault()
    make(async () => {
      if (!locked) return { kind: 'secret', value: { kind: 'server', text: value, algorithm: null } }
      return { kind: 'secret', value: { kind: 'passkey', sealed: await passkey.seal(known ?? [], name, value), identity: null } }
    })
  }
  return (
    <form onSubmit={submit} className="flex flex-col gap-3">
      <div className="text-sm font-medium">
        填写 <span className="font-mono">{name}</span>
        {replaces !== null && <span className="ml-2 font-normal text-danger">已经有这个，填了就换掉</span>}
      </div>
      <p className="text-sm break-words whitespace-pre-wrap">{description}</p>
      <p className="text-xs text-muted">{usage === 'scripts' ? '只有 skill 脚本和 MCP server 拿得到，agent 不能注入自己写的命令' : 'agent 执行任意命令时都能拿到它'}</p>
      {replaces?.usage === 'scripts' && usage === 'shell' && <p className="text-sm text-danger">原来只给 skill 脚本和 MCP server，这次要放宽到任意命令</p>}
      <Secretly value={value} onChange={setValue} />
      {replaces?.locked === true && !locked && <p className="text-sm text-danger">原来由你的 passkey 锁着。这样存的话，以后用它不再问你</p>}
      {((passkey.available() && known !== null) || locked) && (
        <label className="flex items-center gap-2 text-sm">
          <input type="checkbox" checked={locked} onChange={(e) => lock(e.target.checked)} />
          用 passkey 锁上：每次用都要我解开
        </label>
      )}
      <div className="flex justify-end gap-2">
        <button type="button" disabled={busy} onClick={() => reply({ kind: 'declined', reason: '' })} className="button button--ghost button--sm">
          不提供
        </button>
        <button type="submit" disabled={busy || value === '' || (locked && known === null)} className="button button--primary button--sm">
          存进 vault
        </button>
      </div>
    </form>
  )
}

const LONG: [string, string][] = [
  ['', '只这一次'],
  ['60', '1 小时内不再问'],
  ['480', '8 小时内不再问'],
  ['1440', '24 小时内不再问'],
]

function Unlock({ card: { title, what: deed, secrets }, busy, reply, make }: { card: Of<'unlock'> } & Answering) {
  const [minutes, setMinutes] = useState('')
  const [keys] = useState<passkey.Keys>(() => new Map())
  const unlock = async (): Promise<CardReply> => {
    const texts = await passkey.unseal(secrets.map(({ name, sealed }) => ({ sealed, abouts: [name] })), keys)
    const values = Object.fromEntries(secrets.map(({ name }, i) => [name, texts[i] ?? '']))
    return { kind: 'unlocked', values, minutes: minutes === '' ? null : Number(minutes) }
  }
  return (
    <>
      <div className="text-sm font-medium">{title}</div>
      <pre className={what}>{deed}</pre>
      <p className="text-sm">
        要用 <span className="font-mono">{secrets.map((s) => s.name).join('、')}</span>，由你的 passkey 锁着
      </p>
      <div className="flex flex-wrap items-center justify-end gap-2">
        <span className="mr-auto">
          <Select value={minutes} options={LONG} onChange={setMinutes} />
        </span>
        <Refuse busy={busy} reply={reply} />
        <button type="button" disabled={busy} onClick={() => make(unlock)} className="button button--primary button--sm">
          用 passkey 解开
        </button>
      </div>
    </>
  )
}

/** 私钥只在这个页面里解开，用完就丢，交回去的只有签名。 */
function Sign({ card: { key, signer, title, rows, sealed }, toSign, busy, reply, make }: { card: Of<'sign'>; toSign: (at: number) => Promise<string> } & Answering) {
  const signed = async (): Promise<CardReply> => {
    const abouts = [passkey.purpose(key, 'sign', signer.algorithm), key]
    const [text = ''] = await passkey.unseal([{ sealed, abouts }])
    const at = Math.floor(Date.now() / 1000)
    const signature = sign(signer.algorithm, text, base64.decode(await toSign(at)))
    return { kind: 'signed', at, signature: base64.encode(signature) }
  }
  return (
    <>
      <div className="text-sm font-medium">
        {title}，用 <span className="font-mono">{key}</span>
      </div>
      <dl className="grid max-h-96 grid-cols-[auto_1fr] gap-x-4 gap-y-1 overflow-auto rounded-lg bg-surface-secondary p-2 text-xs [&_dt]:text-muted">
        {rows.map(({ label, value }, i) => (
          <div key={i} className="contents">
            <dt>{label}</dt>
            <dd className="min-w-0 font-mono break-all whitespace-pre-wrap">{value}</dd>
          </div>
        ))}
      </dl>
      <div className="flex justify-end gap-2">
        <Refuse busy={busy} reply={reply} />
        <button type="button" disabled={busy} onClick={() => make(signed)} className="button button--primary button--sm">
          用 passkey 签名
        </button>
      </div>
    </>
  )
}

function Refuse({ busy, reply }: Replying) {
  return (
    <button type="button" disabled={busy} onClick={() => reply({ kind: 'declined', reason: '' })} className="button button--danger-soft button--sm">
      不同意
    </button>
  )
}
