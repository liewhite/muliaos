import { useEffect, useRef, useState } from 'react'
import * as api from './api/client'
import { ApiError } from './api/client'
import type { Event, Overview } from './api/types'
import { apply, type Conversation } from './conversation'

const RETRY = 3000

export type Feed = {
  /** 还没取到是 null */
  overview: Overview | null
  conversation: Conversation
  connected: boolean
  /** 会话列表为什么取不到，在自动重试 */
  error: string | null
}

/** 一条连接，推来会话列表的变化和在看的会话。`signedOut`：登录失效了。 */
export function useFeed(session: string | null, signedOut: () => void): Feed {
  const [overview, setOverview] = useState<Overview | null>(null)
  const [watched, setWatched] = useState<{ session: string | null; conversation: Conversation }>({
    session,
    conversation: { kind: 'loading' },
  })
  const [connected, setConnected] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const out = useRef(signedOut)
  out.current = signedOut

  useEffect(() => {
    let closed = false
    let source: EventSource
    let reconnecting: number | undefined
    let refreshing: number | undefined
    const refresh = latest(async () => {
      try {
        const now = await api.overview()
        if (closed) return
        setOverview(now)
        setError(null)
      } catch (e) {
        if (closed) return
        if (e instanceof ApiError && e.status === 401) {
          out.current()
          return
        }
        setError(api.reason(e))
        clearTimeout(refreshing)
        refreshing = window.setTimeout(() => void refresh(), RETRY)
      }
    })
    const connect = () => {
      source = api.events(session)
      source.onopen = () => setConnected(true)
      source.onerror = () => {
        setConnected(false)
        // 断线浏览器会自己重连；被拒绝（登录失效、代理出错）就不会了
        if (source.readyState === EventSource.CLOSED) {
          void refresh()
          reconnecting = window.setTimeout(connect, RETRY)
        }
      }
      source.onmessage = ({ data }: MessageEvent<string>) => {
        const event = JSON.parse(data) as Event
        if (event.kind === 'overview') {
          void refresh()
          return
        }
        setWatched((was) => ({
          session,
          conversation: apply(was.session === session ? was.conversation : { kind: 'loading' }, event),
        }))
      }
    }
    connect()
    return () => {
      closed = true
      source.close()
      clearTimeout(reconnecting)
      clearTimeout(refreshing)
    }
  }, [session])

  const conversation: Conversation = watched.session === session ? watched.conversation : { kind: 'loading' }
  return { overview, conversation, connected, error }
}

/** 正在做时又来了几次，做完后只再做一次。 */
function latest(work: () => Promise<void>): () => Promise<void> {
  let running = false
  let again = false
  return async () => {
    if (running) {
      again = true
      return
    }
    running = true
    do {
      again = false
      await work()
    } while (again)
    running = false
  }
}
