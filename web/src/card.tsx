import { useState } from 'react'
import * as api from './api/client'
import type { Card, CardReply, Question, Todo } from './api/types'
import { Alert, Link, time, useAction } from './ui'

/** 等用户处理的一张卡。`item`、`position`：是哪条回复里的第几个调用。 */
export function AskCard({ session, item, position, card }: { session: string; item: number; position: number; card: Card }) {
  const { busy, error, run } = useAction()
  const reply = (reply: CardReply) => void run(() => api.answer(session, { item, position, reply }))
  return (
    <div className="flex flex-col gap-4 self-stretch rounded-2xl border border-accent bg-surface p-4">
      {card.kind === 'questions' && <Questions questions={card.questions} busy={busy} reply={reply} />}
      {card.kind === 'approval' && <Approval title={card.title} what={card.what} busy={busy} reply={reply} />}
      {error !== null && <Alert>{error}</Alert>}
    </div>
  )
}

/** 给用户看的一句话。 */
export function gistOf(card: Card): string {
  switch (card.kind) {
    case 'questions':
      return card.questions.map((q) => q.question).join(' ')
    case 'approval':
      return card.title
  }
}

/** 全部等用户处理的，点开去那个会话。 */
export function Todos({ todos, className = '' }: { todos: Todo[]; className?: string }) {
  if (todos.length === 0) return null
  return (
    <section aria-label="待你处理" className={`shrink-0 ${className}`}>
      <h2 className="px-2.5 pb-1 text-xs font-medium text-accent">待你处理 {todos.length}</h2>
      {todos.map((todo) => (
        <Link
          key={`${todo.item}-${todo.position}`}
          to={{ page: 'session', id: todo.session }}
          className="flex flex-col rounded-xl px-2.5 py-1.5 text-sm hover:bg-surface-hover"
        >
          <span className="truncate">{gistOf(todo.card)}</span>
          <span className="text-xs text-muted">
            {todo.agent_name} · {time(todo.at)}
          </span>
        </Link>
      ))}
    </section>
  )
}

type Given = { chosen: string[]; other: string }
type Replying = { busy: boolean; reply: (reply: CardReply) => void }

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
                className={`rounded-xl border px-3 py-2 text-left text-sm ${mine.chosen.includes(label) ? 'border-accent bg-accent/10' : 'border-separator'}`}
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
              className="input input--primary w-full"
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
      <pre className="max-h-72 overflow-auto rounded-lg bg-background p-2.5 font-mono text-xs break-words whitespace-pre-wrap">{what}</pre>
      <input aria-label="不同意的理由" placeholder="不同意的话，可以说为什么" value={why} onChange={(e) => setWhy(e.target.value)} className="input input--primary w-full" />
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
