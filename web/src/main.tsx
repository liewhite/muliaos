import { type FormEvent, StrictMode, useState } from 'react'
import { createRoot } from 'react-dom/client'
import * as api from './api/client'
import type { Line, Todo } from './api/types'
import { Board } from './board'
import { gistOf } from './card'
import { useFeed } from './feed'
import { New } from './new'
import { type Route, useRoute } from './route'
import { Session } from './session'
import './styles.css'
import { Triggers } from './triggers'
import { Alert, Avatar, Link, Nothing, Panes, Spinner, time, useAction } from './ui'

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
  const tab = TABS[route.page]
  const session = route.page === 'session' ? route.id : null
  const { overview, changes, conversation, connected, error: trouble } = useFeed(session, signedOut)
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
      <nav aria-label="页面" className="flex items-center gap-1 border-b border-separator px-3 py-2">
        <Tab to={{ page: 'home' }} active={tab === 'sessions'}>
          会话
        </Tab>
        <Tab to={{ page: 'issues' }} active={tab === 'board'}>
          看板
        </Tab>
        <Tab to={{ page: 'triggers' }} active={tab === 'triggers'}>
          触发器
        </Tab>
        <button type="button" onClick={leave} className="button button--ghost button--sm ml-auto">
          退出登录
        </button>
      </nav>
      {error !== null && <Alert>{error}</Alert>}
      {tab === 'sessions' && (
        <Panes label="会话" list={<Lines lines={overview.sessions} todos={overview.todos} shown={session} />} open={route.page !== 'home'}>
          {route.page === 'home' && <Nothing>选一个会话，或新建一个</Nothing>}
          {route.page === 'new' && <New agents={overview.agents} />}
          {route.page === 'session' && <Session key={route.id} id={route.id} conversation={conversation} overview={overview} />}
        </Panes>
      )}
      {tab === 'board' && <Board route={route} overview={overview} changes={changes} />}
      {tab === 'triggers' && <Triggers route={route} overview={overview} changes={changes} />}
    </div>
  )
}

const TABS: Record<Route['page'], 'sessions' | 'board' | 'triggers'> = {
  home: 'sessions',
  new: 'sessions',
  session: 'sessions',
  issues: 'board',
  graph: 'board',
  newIssue: 'board',
  issue: 'board',
  triggers: 'triggers',
  newTrigger: 'triggers',
  trigger: 'triggers',
}

function Tab({ to, active, children }: { to: Route; active: boolean; children: string }) {
  return (
    <Link to={to} current={active} className={`button button--sm ${active ? 'button--secondary' : 'button--ghost'}`}>
      {children}
    </Link>
  )
}

function Lines({ lines, todos, shown }: { lines: Line[]; todos: Todo[]; shown: string | null }) {
  return (
    <>
      <div className="flex justify-end px-4 py-3">
        <Link to={{ page: 'new' }} className="button button--primary button--sm">
          新会话
        </Link>
      </div>
      {todos.length > 0 && (
        <section aria-label="待你处理" className="max-h-60 shrink-0 overflow-y-auto border-b border-separator px-2 pb-2">
          <h2 className="px-2.5 pb-1 text-xs font-medium text-accent">待你处理 {todos.length}</h2>
          {todos.map((todo) => (
            <Link
              key={`${todo.item}-${todo.position}`}
              to={{ page: 'session', id: todo.session }}
              className="flex flex-col rounded-xl px-2.5 py-1.5 text-sm hover:bg-surface-hover"
            >
              <span className="truncate">{gistOf(todo.card)}</span>
              <span className="text-xs text-muted">
                {todo.agent_name} · {time(todo.at)}
              </span>
            </Link>
          ))}
        </section>
      )}
      <ul className="min-h-0 flex-1 overflow-y-auto px-2 pb-4">
        {lines.map((line) => (
          <li key={line.id}>
            <Row line={line} active={line.id === shown} />
          </li>
        ))}
        {lines.length === 0 && <li className="p-4 text-center text-sm text-muted">还没有会话</li>}
      </ul>
    </>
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
          {line.state.kind === 'waiting' && <span>等待中</span>}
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
