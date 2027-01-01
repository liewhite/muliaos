import { expect, test } from 'vitest'
import type { Issue, Standing } from './api/types'
import { layout } from './graph'

const issue = (id: number, upstream: number[], standing: Standing = 'working'): Issue => ({
  id,
  upstream,
  standing,
  title: `${id}`,
  status: 'in_progress',
  priority: 'none',
  owner: null,
  assignee: null,
  session: null,
  at: 0,
})

test('上游在左，每组占自己的几行', () => {
  const { nodes, edges, columns, rows } = layout([issue(1, []), issue(2, [1]), issue(3, [1]), issue(4, [2, 3, 1]), issue(5, []), issue(6, [7]), issue(7, [])])
  const at = Object.fromEntries(nodes.map((n) => [n.issue.id, [n.column, n.row]]))
  expect(at).toEqual({ 1: [0, 0], 2: [1, 0], 3: [1, 1], 4: [2, 0], 6: [1, 2], 7: [0, 2] })
  expect(edges).toHaveLength(6)
  expect([columns, rows]).toEqual([3, 3])
})

test('全部结束的不画，没列出来的上游不算', () => {
  expect(layout([issue(1, [], 'closed'), issue(2, [1], 'closed'), issue(3, [99])]).nodes).toEqual([])
  expect(layout([issue(1, [], 'closed'), issue(2, [1])]).nodes).toHaveLength(2)
})
