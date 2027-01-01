import type { Issue } from './api/types'

export type Node = { issue: Issue; column: number; row: number }
export type Graph = { nodes: Node[]; edges: [Node, Node][]; columns: number; rows: number }

/** 有依赖关系的，上游在左。一组互相牵连的全都结束了就不画。 */
export function layout(issues: Issue[]): Graph {
  const all = new Map(issues.map((issue) => [issue.id, issue]))
  const near = new Map<number, number[]>()
  const link = (from: number, to: number) => near.set(from, [...(near.get(from) ?? []), to])
  for (const { id, upstream } of issues) {
    for (const up of upstream) {
      if (!all.has(up)) continue
      link(id, up)
      link(up, id)
    }
  }

  const column = new Map<number, number>()
  const depth = (id: number): number => {
    const known = column.get(id)
    if (known !== undefined) return known
    const ups = all.get(id)?.upstream.filter((up) => all.has(up)) ?? []
    const found = ups.length === 0 ? 0 : 1 + Math.max(...ups.map(depth))
    column.set(id, found)
    return found
  }

  const nodes = new Map<number, Node>()
  let rows = 0
  const seen = new Set<number>()
  for (const start of [...near.keys()].sort((a, b) => a - b)) {
    if (seen.has(start)) continue
    const group = [start]
    seen.add(start)
    for (const id of group) {
      for (const next of near.get(id) ?? []) {
        if (seen.has(next)) continue
        seen.add(next)
        group.push(next)
      }
    }
    const members = group.flatMap((id) => all.get(id) ?? []).sort((a, b) => a.id - b.id)
    if (members.every((issue) => issue.standing === 'closed')) continue
    // 每组占自己的几行，同一列里从上往下排
    const filled = new Map<number, number>()
    for (const issue of members) {
      const at = depth(issue.id)
      const row = filled.get(at) ?? 0
      filled.set(at, row + 1)
      nodes.set(issue.id, { issue, column: at, row: rows + row })
    }
    rows += Math.max(...filled.values())
  }

  const placed = [...nodes.values()]
  const edges = placed.flatMap((to) =>
    to.issue.upstream.flatMap((up): [Node, Node][] => {
      const from = nodes.get(up)
      return from === undefined ? [] : [[from, to]]
    }),
  )
  return { nodes: placed, edges, columns: Math.max(0, ...placed.map((n) => n.column + 1)), rows }
}
