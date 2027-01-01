import { type ReactNode, useEffect, useState } from 'react'
import * as api from './api/client'
import type { Line } from './api/types'
import { useFetched } from './feed'
import { Alert, Spinner } from './ui'

/** 停手一会儿才算数，免得每个字都去查一次。 */
export function useSettled(text: string): string {
  const [settled, settle] = useState(text)
  useEffect(() => {
    const timer = setTimeout(() => settle(text), 250)
    return () => clearTimeout(timer)
  }, [text])
  return text === '' ? '' : settled
}

/** 会话列表上的搜索框。没在搜时显示 `children`。 */
export function Search({ changes, row, children }: { changes: number; row: (line: Line) => ReactNode; children: ReactNode }) {
  const [text, setText] = useState('')
  const q = useSettled(text.trim())
  return (
    <>
      <div className="px-4 pb-2">
        <input
          type="search"
          aria-label="搜索会话"
          placeholder="搜消息、回复、工具参数"
          value={text}
          onChange={(e) => setText(e.target.value)}
          className="input input--primary w-full"
        />
      </div>
      {q === '' ? children : <Results q={q} changes={changes} row={row} />}
    </>
  )
}

function Results({ q, changes, row }: { q: string; changes: number; row: (line: Line) => ReactNode }) {
  const { value, error } = useFetched(`search:${q}`, changes, () => api.findSessions(q))
  return (
    <ul className="min-h-0 flex-1 overflow-y-auto px-2 pb-4">
      {error !== null && (
        <li>
          <Alert>{error}</Alert>
        </li>
      )}
      {value === null && error === null && (
        <li className="p-4 text-center text-muted">
          <Spinner />
        </li>
      )}
      {value?.sessions.map(({ line, excerpt }) => (
        <li key={line.id} className="pb-1">
          {row(line)}
          <p className="line-clamp-2 pr-2.5 pl-14 text-xs break-words text-muted">{excerpt}</p>
        </li>
      ))}
      {value?.sessions.length === 0 && <li className="p-4 text-center text-sm text-muted">没有找到</li>}
      {value?.more === true && <li className="p-4 text-center text-xs text-muted">只列了最近提到的 {value.sessions.length} 个，多写几个字缩小范围</li>}
    </ul>
  )
}
