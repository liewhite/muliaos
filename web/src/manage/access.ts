import type { Access, AccessItem, AccessKind, Reach, RuleSource, Via } from '../api/types'

export const KIND: Record<AccessKind, string> = { tool: '工具', skill: 'skill', secret: 'secret', memory: '记忆', mcp: 'MCP' }

/** 接在名字后面：只能用的不说。 */
export const REACH: Record<Reach, string> = { use: '', write: '（只能改）', both: '（能改）' }

const source = ({ role, rule }: RuleSource) => (role === null ? `额外规则 ${rule}` : `角色 ${role} 的 ${rule}`)

/** 凭什么能用。 */
export function via(via: Via): string {
  switch (via.kind) {
    case 'owner':
      return '主人'
    case 'everyone':
      return '人人都有'
    case 'admin':
      return '角色 admin'
    case 'rule':
      return source(via)
  }
}

export type Group = { kind: AccessKind; count: number; sources: { from: string; names: string[] }[] }

/** 按种类、再按来处归在一起；`denied` 是被禁止的。能改的名字后面注明。 */
export function groups(access: Access): { usable: Group[]; denied: Group[] } {
  const usable = access.usable.map(({ item, reach, via: how }) => ({ item, name: item.name + REACH[reach], from: via(how) }))
  const denied = access.denied.map(({ item, by }) => ({ item, name: item.name, from: source(by) }))
  return { usable: group(usable), denied: group(denied) }
}

function group(all: { item: AccessItem; name: string; from: string }[]): Group[] {
  return (Object.keys(KIND) as AccessKind[]).flatMap((kind) => {
    const mine = all.filter(({ item }) => item.kind === kind)
    const froms = [...new Set(mine.map(({ from }) => from))]
    const sources = froms.map((from) => ({ from, names: mine.filter((one) => one.from === from).map(({ name }) => name) }))
    return mine.length === 0 ? [] : [{ kind, count: mine.length, sources }]
  })
}

/** 一行一条。 */
export const lines = (text: string) => text.split('\n').map((line) => line.trim()).filter((line) => line !== '')

/** 能写的规则，给选。工具没有「改」。 */
export function suggestions(items: AccessItem[]): string[] {
  return items.flatMap(({ kind, name }) => (kind === 'tool' ? [`use:tool:${name}`] : [`use:${kind}:${name}`, `write:${kind}:${name}`]))
}
