import { expect, test } from 'vitest'
import { groups } from './access'

test('what is usable is grouped by where it comes from', () => {
  const item = (kind: 'tool' | 'skill', name: string) => ({ kind, name })
  const rule = { role: 'ops', rule: 'use:skill:*' }
  const { usable, denied } = groups({
    usable: [
      { item: item('skill', 'a'), via: { kind: 'rule', ...rule }, reach: 'use' },
      { item: item('tool', 'x'), via: { kind: 'everyone' }, reach: 'use' },
      { item: item('skill', 'b'), via: { kind: 'owner' }, reach: 'both' },
      { item: item('skill', 'c'), via: { kind: 'rule', ...rule }, reach: 'use' },
    ],
    denied: [{ item: item('tool', 'y'), by: { role: null, rule: 'use:tool:y' } }],
  })
  expect(usable).toEqual([
    { kind: 'tool', count: 1, sources: [{ from: '人人都有', names: ['x'] }] },
    {
      kind: 'skill',
      count: 3,
      sources: [
        { from: '角色 ops 的 use:skill:*', names: ['a', 'c'] },
        { from: '主人', names: ['b（能改）'] },
      ],
    },
  ])
  expect(denied[0]?.sources).toEqual([{ from: '额外规则 use:tool:y', names: ['y'] }])
})
