import { expect, test } from 'vitest'
import type { Target } from './api/types'
import { parse, routeOf, targetOf, url } from './route'

const id = '6a0f536d-73b1-470b-8835-c8ea0d6df076'

test('opening a notification leads to the page that marks it read', () => {
  const targets: Target[] = [{ kind: 'session', id }, { kind: 'trigger', id }, { kind: 'issue', id: 12 }, { kind: 'inbox' }]
  for (const target of targets) expect(targetOf(parse(url(routeOf(target, false))))).toEqual(target)
  expect(parse('/issues/12/send-back')).toEqual(routeOf({ kind: 'issue', id: 12 }, true))
  expect(targetOf(parse('/'))).toBe(null)
})
