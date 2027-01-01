/** 管理页面里的各处。加一类页面：这里加一种，`parse`、`path` 各加一行，`menu.tsx` 里加一项。 */
export type Place =
  | { [K in keyof typeof PLAIN]: { kind: K } }[keyof typeof PLAIN]
  | { kind: 'agent'; id: string }
  /** 工作目录里的一个目录，空的是它自己 */
  | { kind: 'folder'; agent: string; path: string }
  | { kind: 'file'; agent: string; path: string }
  | { kind: 'role'; name: string }
  | { kind: 'secret'; name: string }
  /** `at` 是 `memory/` 后面的部分 */
  | { kind: 'memory'; at: string }
  | { kind: 'skill'; name: string; file: string }
  | { kind: 'site'; agent: string; name: string }

export const MAIN = 'SKILL.md'

const PLAIN = {
  agents: 'agents',
  newAgent: 'new/agent',
  roles: 'roles',
  newRole: 'new/role',
  memories: 'memories',
  newMemory: 'new/memory',
  skills: 'skills',
  newSkill: 'new/skill',
  secrets: 'secrets',
  newSecret: 'new/secret',
  sites: 'sites',
  clients: 'clients',
  mcp: 'mcp',
} as const

/** `/manage/` 后面的部分；认不得的都当作 agent 列表。 */
export function parse(path: string): Place {
  for (const kind of Object.keys(PLAIN) as (keyof typeof PLAIN)[]) if (PLAIN[kind] === path) return { kind }
  let parts: string[]
  try {
    parts = path.split('/').map(decodeURIComponent)
  } catch {
    return { kind: 'agents' }
  }
  const [kind, name, more, ...rest] = parts
  if (name === undefined || name === '') return { kind: 'agents' }
  switch (kind) {
    case 'agents':
      if (more === 'files') return { kind: 'folder', agent: name, path: rest.join('/') }
      if (more === 'file') return { kind: 'file', agent: name, path: rest.join('/') }
      return { kind: 'agent', id: name }
    case 'roles':
      return { kind: 'role', name }
    case 'memories':
      return { kind: 'memory', at: name }
    case 'skills':
      return { kind: 'skill', name, file: more === undefined ? MAIN : [more, ...rest].join('/') }
    case 'secrets':
      return { kind: 'secret', name }
    case 'sites':
      return more === undefined ? { kind: 'sites' } : { kind: 'site', agent: name, name: more }
    default:
      return { kind: 'agents' }
  }
}

const join = (...parts: string[]) => parts.flatMap((part) => part.split('/')).filter((part) => part !== '').map(encodeURIComponent).join('/')

export function path(place: Place): string {
  switch (place.kind) {
    case 'agent':
      return join('agents', place.id)
    case 'folder':
      return join('agents', place.agent, 'files', place.path)
    case 'file':
      return join('agents', place.agent, 'file', place.path)
    case 'role':
      return join('roles', place.name)
    case 'memory':
      return join('memories', place.at)
    case 'skill':
      return join('skills', place.name, place.file === MAIN ? '' : place.file)
    case 'secret':
      return join('secrets', place.name)
    case 'site':
      return join('sites', place.agent, place.name)
    default:
      return PLAIN[place.kind]
  }
}
