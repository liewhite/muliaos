import type { Overview } from '../api/types'
import { McpServers } from '../mcp'
import { Agents } from './agents'
import { Clients } from './clients'
import { Files } from './files'
import { Library } from './library'
import type { Place } from './place'
import { Roles } from './roles'
import { Sites } from './sites'

export function Manage({ at, overview, changes }: { at: Place; overview: Overview; changes: number }) {
  switch (at.kind) {
    case 'agents':
    case 'newAgent':
    case 'agent':
      return <Agents at={at} changes={changes} />
    case 'folder':
    case 'file':
      return <Files at={at} overview={overview} />
    case 'roles':
    case 'newRole':
    case 'role':
      return <Roles at={at} changes={changes} />
    case 'memories':
    case 'newMemory':
    case 'memory':
    case 'skills':
    case 'newSkill':
    case 'skill':
    case 'secrets':
    case 'newSecret':
    case 'secret':
      return <Library at={at} agents={overview.agents} changes={changes} />
    case 'sites':
    case 'site':
      return <Sites at={at} />
    case 'mcp':
      return <McpServers agents={overview.agents} changes={changes} />
    case 'clients':
      return <Clients changes={changes} />
  }
}
