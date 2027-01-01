// 把服务端推来的事件接成一个会话现在的样子。纯函数。

import type { Event, Grown, Item, Live, Running, State } from './api/types'

export type Part = { call: string | null; text: string }

/** 正在做、还没存下的。 */
export type Now = { kind: 'replying'; parts: Part[]; retrying: string | null } | { kind: 'compacting'; retrying: string | null }

export type Conversation =
  | { kind: 'loading' }
  | { kind: 'gone' }
  | { kind: 'broken'; error: string }
  | { kind: 'open'; agent: string; state: State; queued: string[]; items: Item[]; now: Now | null; outputs: Running[] }

export function apply(c: Conversation, event: Exclude<Event, { kind: 'overview' }>): Conversation {
  if (event.kind === 'gone' || event.kind === 'broken') return event
  if (event.kind === 'saved') {
    const { agent, state, queued, items } = event.saved
    const was = c.kind === 'open' ? c : null
    const first = items[0]?.id ?? Infinity
    return {
      kind: 'open',
      agent,
      state,
      queued,
      // 来的是从某一条起的全部，那之后的旧的都作废
      items: [...(was?.items.filter((i) => i.id < first) ?? []), ...items],
      now: live(was?.now ?? null, event.live),
      outputs: was?.outputs ?? [],
    }
  }
  if (c.kind !== 'open') return c // 第一个总是 saved
  switch (event.kind) {
    case 'live':
      return { ...c, now: live(c.now, event.live) }
    case 'outputs':
      return { ...c, outputs: event.outputs }
  }
}

function live(was: Now | null, now: Live | null): Now | null {
  if (now === null) return null
  const { doing, retrying } = now
  if (doing.kind === 'compacting') return { kind: 'compacting', retrying }
  const before = was?.kind === 'replying' && !doing.restarted ? was.parts : []
  return { kind: 'replying', parts: doing.grown.reduce(grow, before), retrying }
}

/** 中间没推过的段（思考）留着空位，序号才对得上。 */
function grow(parts: Part[], { index, call, append, text }: Grown): Part[] {
  const grown = Array.from({ length: Math.max(parts.length, index + 1) }, (_, i) => parts[i] ?? { call: null, text: '' })
  grown[index] = { call, text: append ? (grown[index]?.text ?? '') + text : text }
  return grown
}
