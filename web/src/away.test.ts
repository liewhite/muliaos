import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { AWAY, watchAway } from './away'

beforeEach(() => void vi.useFakeTimers())
afterEach(() => void vi.useRealTimers())

function setUp() {
  const page = Object.assign(new EventTarget(), { visibilityState: 'visible' as DocumentVisibilityState })
  const did: string[] = []
  const stop = watchAway(page as unknown as Document, () => did.push('leave'), () => did.push('back'))
  const turn = (state: DocumentVisibilityState) => {
    page.visibilityState = state
    page.dispatchEvent(new Event('visibilitychange'))
  }
  return { did, turn, stop }
}

test('a short absence changes nothing', () => {
  const { did, turn } = setUp()
  turn('hidden')
  vi.advanceTimersByTime(AWAY - 1)
  turn('visible')
  vi.advanceTimersByTime(AWAY)
  expect(did).toEqual([])
})

test('a long one disconnects, and coming back reconnects', () => {
  const { did, turn } = setUp()
  turn('hidden')
  vi.advanceTimersByTime(AWAY)
  expect(did).toEqual(['leave'])
  turn('visible')
  expect(did).toEqual(['leave', 'leave', 'back'])
})

test('timers frozen in the background do not matter', () => {
  const { did, turn } = setUp()
  turn('hidden')
  vi.setSystemTime(Date.now() + AWAY)
  turn('visible')
  expect(did).toEqual(['leave', 'back'])
})
