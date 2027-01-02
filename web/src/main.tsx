import { CircleAlert, RefreshCw } from 'lucide-react'
import { type FormEvent, StrictMode, useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import * as api from './api/client'
import { followNotifications } from './arrivals'
import { Board } from './board'
import { sync } from './device'
import { useFeed } from './feed'
import { HistoryPage } from './history'
import { Manage } from './manage'
import { New } from './new'
import { Notices, useSeen } from './notices'
import { useRoute } from './route'
import { Session } from './session'
import { SessionList } from './session-list'
import { Settings } from './settings'
import { sectionOf, Shell } from './shell'
import './styles.css'
import { Triggers } from './triggers'
import { AgentsContext, Alert, buttonCls, Card, Field, INPUT, Notice, Panes, Spinner, useAction } from './ui'
import { Usage } from './usage'

function App() {
  const [signedIn, setSignedIn] = useState(true) // 先当作登录着，接口说没有再问密码
  return signedIn ? <Main signedOut={() => setSignedIn(false)} /> : <Login done={() => setSignedIn(true)} />
}

function Login({ done }: { done: () => void }) {
  const [password, setPassword] = useState('')
  const { busy, error, run } = useAction()
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (password === '') return
    void run(async () => {
      await api.login(password)
      done()
    })
  }
  return (
    <div className="flex h-full items-center justify-center p-6">
      <Card className="w-full max-w-sm">
        <div className="card__header items-center text-center">
          <img src="/icon-192.png" alt="" width={64} height={64} className="rounded-2xl" />
          <div className="card__title mt-2 text-xl">Muliao</div>
        </div>
        <div className="card__content">
          <form onSubmit={submit} className="flex flex-col gap-4">
            <Field label="密码">
              <input type="password" autoComplete="current-password" autoFocus value={password} onChange={(e) => setPassword(e.target.value)} className={INPUT} />
            </Field>
            {error !== null && <Alert>{error}</Alert>}
            <button type="submit" disabled={busy || password === ''} className={`${buttonCls()} button--full-width`}>
              {busy && <Spinner />}
              登录
            </button>
          </form>
        </div>
      </Card>
    </div>
  )
}

function Main({ signedOut }: { signedOut: () => void }) {
  const route = useRoute()
  const session = route.page === 'session' ? route.id : null
  const { overview, changes, conversation, connected, error: trouble } = useFeed(session, signedOut)
  useSeen(route, overview)
  const ready = overview !== null
  useEffect(() => {
    if (ready) void sync().catch((e: unknown) => console.error('could not keep the push subscription up to date', e))
  }, [ready])
  if (overview === null) {
    return (
      <div className="flex h-full items-center justify-center gap-2 text-sm text-muted">
        <Spinner size="md" />
        {trouble !== null ? `${trouble}，正在重试` : !connected && '连不上服务端，正在重试'}
      </div>
    )
  }
  const banners = (
    <>
      {!connected && (
        <Notice tone="warning" Icon={RefreshCw} className="m-2">
          连接断开，正在重连…
        </Notice>
      )}
      {connected && trouble !== null && (
        <Notice tone="danger" Icon={CircleAlert} className="m-2">
          会话列表没有更新：{trouble}
        </Notice>
      )}
    </>
  )
  const section = sectionOf(route)
  return (
    <AgentsContext.Provider value={overview.agents}>
      <Shell route={route} badge={overview.badge} banners={banners}>
        {section === 'sessions' && (
          // 会话列表左边多一竖列 agent（4.5rem），宽一些
          <Panes label="会话" list={<SessionList overview={overview} changes={changes} shown={session} />} open={route.page !== 'home'} empty="选择一个会话" listWidth="xl:w-[28.5rem]">
            {route.page === 'new' && <New key={'agent' in route ? route.agent : ''} agents={overview.agents} agent={'agent' in route ? route.agent : undefined} />}
            {route.page === 'session' && <Session key={route.id} id={route.id} conversation={conversation} overview={overview} />}
          </Panes>
        )}
        {section === 'issues' && <Board route={route} overview={overview} changes={changes} />}
        {section === 'triggers' && <Triggers route={route} overview={overview} changes={changes} />}
        {section === 'notices' && <Notices overview={overview} changes={changes} />}
        {section === 'settings' && <Settings signedOut={signedOut} changes={changes} />}
        {section === 'history' && <HistoryPage changes={changes} />}
        {section === 'usage' && <Usage changes={changes} />}
        {route.page === 'manage' && <Manage at={route.at} overview={overview} changes={changes} />}
      </Shell>
    </AgentsContext.Provider>
  )
}

followNotifications()

const root = document.getElementById('app')
if (root === null) throw new Error('index.html has no #app')
createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
