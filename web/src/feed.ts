import { useEffect, useRef, useState } from 'react'
import * as api from './api/client'
import { ApiError } from './api/client'
import type { Event, Overview } from './api/types'
import { watchAway } from './away'
import { apply, type Conversation } from './conversation'

const RETRY = 3000

export type Feed = {
  /** 还没取到是 null */
  overview: Overview | null
  /** 服务端存的东西每变一次就加一：页面上显示着的重新取 */
  changes: number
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
  const [changes, setChanges] = useState(0)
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
          setChanges((n) => n + 1)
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
    const disconnect = () => {
      source.close()
      clearTimeout(reconnecting)
      clearTimeout(refreshing)
    }
    // 重连时服务端会先说一次「变了」，列表和页面就都重新取
    const unwatch = watchAway(document, disconnect, connect)
    return () => {
      closed = true
      unwatch()
      disconnect()
    }
  }, [session])

  const conversation: Conversation = watched.session === session ? watched.conversation : { kind: 'loading' }
  return { overview, changes, conversation, connected, error }
}

export type Fetched<T> = { value: T | null; error: string | null }

/** 取来显示着，`changes` 变了就重新取。`key` 说的是取哪一个，换了就从头来。 */
export function useFetched<T>(key: string, changes: number, load: () => Promise<T>): Fetched<T> {
  const [shown, setShown] = useState<Fetched<T> & { key: string }>({ key, value: null, error: null })
  const now = useRef({ key, asked: 0, shown: 0 })
  useEffect(() => {
    if (now.current.key !== key) now.current = { key, asked: 0, shown: 0 }
    const mine = now.current
    let retrying: number | undefined
    let over = false
    const get = async () => {
      const turn = ++mine.asked
      // 后来又取过也照样显示这次的，不然变得比取得快时永远不更新；但晚到的旧结果不能盖掉新的
      const late = () => now.current !== mine || turn < mine.shown
      try {
        const value = await load()
        if (late()) return
        mine.shown = turn
        setShown({ key, value, error: null })
      } catch (e) {
        if (late()) return
        mine.shown = turn
        setShown((was) => ({ key, value: gone(e) || was.key !== key ? null : was.value, error: api.reason(e) }))
        if (!over && !gone(e)) retrying = window.setTimeout(() => void get(), RETRY)
      }
    }
    void get()
    return () => {
      over = true
      clearTimeout(retrying)
    }
    // load 每次渲染都是新的，取哪一个由 key 说了算
  }, [key, changes])
  return shown.key === key ? shown : { value: null, error: null }
}

const gone = (e: unknown) => e instanceof ApiError && e.status === 404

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
