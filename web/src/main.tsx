import { type FormEvent, StrictMode, useState } from 'react'
import { createRoot } from 'react-dom/client'
import * as api from './api/client'
import type { Line } from './api/types'
import { useFeed } from './feed'
import { New } from './new'
import { useRoute } from './route'
import { Session } from './session'
import './styles.css'
import { Alert, Avatar, Link, Spinner, time, useAction } from './ui'

function App() {
  const [signedIn, setSignedIn] = useState(true) // 先当作登录着，接口说没有再问密码
  return signedIn ? <Main signedOut={() => setSignedIn(false)} /> : <Login done={() => setSignedIn(true)} />
}

function Login({ done }: { done: () => void }) {
  const [password, setPassword] = useState('')
  const { busy, error, run } = useAction()
  const submit = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      await api.login(password)
      done()
    })
  }
  return (
    <form onSubmit={submit} className="mx-auto flex h-full max-w-xs flex-col justify-center gap-3 p-4">
      <h1 className="text-center text-xl font-medium">Muliao</h1>
      <input
        type="password"
        autoComplete="current-password"
        autoFocus
        aria-label="密码"
        placeholder="密码"
        value={password}
        onChange={(e) => setPassword(e.target.value)}
        className="input input--primary w-full"
      />
      {error !== null && <Alert>{error}</Alert>}
      <button type="submit" disabled={busy || password === ''} className="button button--primary w-full">
        登录
      </button>
    </form>
  )
}

function Main({ signedOut }: { signedOut: () => void }) {
  const route = useRoute()
  const session = route.page === 'session' ? route.id : null
  const { overview, conversation, connected, error: trouble } = useFeed(session, signedOut)
  const { error, run } = useAction()
  const leave = () =>
    void run(async () => {
      await api.logout()
      signedOut()
    })
  if (overview === null) {
    return (
      <div className="flex h-full items-center justify-center gap-2 text-sm text-muted">
        <Spinner />
        {trouble !== null ? `${trouble}，正在重试` : !connected && '连不上服务端，正在重试'}
      </div>
    )
  }
  return (
    <div className="flex h-full flex-col">
      {!connected && <div className="bg-warning/15 py-1 text-center text-xs">连接断开，正在重连…</div>}
      {connected && trouble !== null && <div className="bg-warning/15 py-1 text-center text-xs">会话列表没有更新：{trouble}</div>}
      <div className="flex min-h-0 flex-1">
        <nav aria-label="会话" className={`w-full flex-col md:flex md:w-80 md:shrink-0 md:border-r md:border-separator ${route.page === 'home' ? 'flex' : 'hidden'}`}>
          <div className="flex items-center justify-between gap-2 px-4 py-3">
            <button type="button" onClick={leave} className="button button--ghost button--sm">
              退出登录
            </button>
            <Link to={{ page: 'new' }} className="button button--primary button--sm">
              新会话
            </Link>
          </div>
          {error !== null && <Alert>{error}</Alert>}
          <ul className="min-h-0 flex-1 overflow-y-auto px-2 pb-4">
            {overview.sessions.map((line) => (
              <li key={line.id}>
                <Row line={line} active={line.id === session} />
              </li>
            ))}
            {overview.sessions.length === 0 && <li className="p-4 text-center text-sm text-muted">还没有会话</li>}
          </ul>
        </nav>
        <main className={`min-w-0 flex-1 ${route.page === 'home' ? 'hidden md:block' : ''}`}>
          {route.page === 'home' && <div className="flex h-full items-center justify-center text-sm text-muted">选一个会话，或新建一个</div>}
          {route.page === 'new' && <New agents={overview.agents} />}
          {route.page === 'session' && <Session key={route.id} id={route.id} conversation={conversation} overview={overview} />}
        </main>
      </div>
    </div>
  )
}

function Row({ line, active }: { line: Line; active: boolean }) {
  return (
    <Link
      to={{ page: 'session', id: line.id }}
      className={`flex items-center gap-3 rounded-xl px-2.5 py-2 ${active ? 'bg-accent/10' : 'hover:bg-surface-hover'}`}
    >
      <Avatar name={line.agent_name} />
      <span className="min-w-0 flex-1">
        <span className="flex items-baseline gap-2">
          <span className="truncate text-sm font-medium">{line.title}</span>
          <span className="ml-auto shrink-0 text-xs text-muted">{time(line.at)}</span>
        </span>
        <span className="flex items-center gap-1.5 text-xs text-muted">
          <span className="truncate">{line.agent_name}</span>
          {line.state.kind === 'running' && <Spinner />}
          {line.state.kind === 'failed' && <span className="text-danger">失败</span>}
        </span>
      </span>
    </Link>
  )
}

const root = document.getElementById('app')
if (root === null) throw new Error('index.html has no #app')
createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
