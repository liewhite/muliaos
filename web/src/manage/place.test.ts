import { expect, test } from 'vitest'
import { parse, path, type Place } from './place'

test('every place survives its address', () => {
  const places: Place[] = [
    { kind: 'agents' },
    { kind: 'roles' },
    { kind: 'agent', id: 'x' },
    { kind: 'folder', agent: 'x', path: '' },
    { kind: 'folder', agent: 'x', path: 'a b/图#?%' },
    { kind: 'file', agent: 'x', path: 'files/a.txt' },
    { kind: 'secret', name: 'new' },
    { kind: 'skill', name: 'a', file: 'SKILL.md' },
    { kind: 'skill', name: 'a', file: 'scripts/run.sh' },
    { kind: 'site', agent: 'x', name: '看板' },
  ]
  for (const place of places) expect(parse(path(place))).toEqual(place)
  for (const bad of ['', 'nothing', 'agents/', '%', 'secrets/%E5']) expect(parse(bad)).toEqual({ kind: 'agents' })
})
