import { expect, test } from 'vitest'
import type { Event, Grown, Item, Live } from './api/types'
import { apply, type Conversation } from './conversation'

const notice = (id: number, text: string): Item => ({ id, at: 0, body: { kind: 'notice', text } })
const saved = (items: Item[], live: Live | null = null): Event & { kind: 'saved' } => ({
  kind: 'saved',
  saved: { agent: 'a', state: { kind: 'running' }, queued: [], items, next: 0, waits: [], threads: [], parent: null, issue: null, size: { context: null, compact_above: 1000, input: 0, output: 0, cache_read: 0 } },
  live,
})
const reply = (restarted: boolean, ...grown: Grown[]): Live => ({ doing: { kind: 'replying', restarted, grown }, retrying: null })
const open = (c: Conversation) => {
  if (c.kind !== 'open') throw new Error(c.kind)
  return c
}
const texts = (c: Conversation) => {
  const { now } = open(c)
  return now?.kind === 'replying' ? now.parts.map((p) => p.text) : null
}

test('items that come again replace the old ones', () => {
  const one = notice(1, '一')
  let c = apply({ kind: 'loading' }, saved([one, notice(2, '在跑')]))
  c = apply(c, saved([notice(2, '跑完'), notice(3, '三')]))
  expect(open(c).items.map((i) => i.id)).toEqual([1, 2, 3])
  expect(open(c).items[1]).toEqual(notice(2, '跑完'))
  expect(open(c).items[0]).toBe(one)
  expect(open(apply(c, saved([]))).items).toHaveLength(3)
})

test('a reply grows part by part until it is saved', () => {
  const text = (index: number, append: boolean, text: string) => ({ index, call: null, append, text })
  let c = apply({ kind: 'loading' }, saved([], reply(true, text(1, false, '一'))))
  c = apply(c, { kind: 'live', live: reply(false, text(1, true, '二'), text(2, false, '三')) })
  expect(texts(c)).toEqual(['', '一二', '三'])
  // 中间存下了别的，正在写的照旧
  expect(texts(apply(c, saved([notice(1, 'x')], reply(false))))).toEqual(['', '一二', '三'])
  expect(texts(apply(c, { kind: 'live', live: reply(true, text(0, false, '重来')) }))).toEqual(['重来'])
  expect(open(apply(c, saved([notice(1, '存好了')]))).now).toBeNull()
})
