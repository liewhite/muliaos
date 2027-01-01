import { type FormEvent, useState } from 'react'
import * as api from './api/client'
import type { Agent, How, Overview, Trigger } from './api/types'
import { useFetched } from './feed'
import { go, type Route, url } from './route'
import { Alert, Field, Link, Missing, Nothing, Panes, Select, time, useAction } from './ui'

const KIND = { schedule: '定时', once: '一次', stream: '事件流' } as const

export function Triggers({ route, overview, changes }: { route: Route; overview: Overview; changes: number }) {
  const { value, error } = useFetched('triggers', changes, api.triggers)
  const shown = route.page === 'trigger' ? route.id : null
  const trigger = value?.find((t) => t.id === shown)
  const list = (
    <>
      <div className="flex items-center justify-end px-4 py-3">
        <Link to={{ page: 'newTrigger' }} className="button button--primary button--sm">
          新建
        </Link>
      </div>
      {error !== null && <Alert>触发器没有更新：{error}</Alert>}
      <ul className="min-h-0 flex-1 overflow-y-auto px-2 pb-4">
        {value?.map((t) => (
          <li key={t.id}>
            <Row trigger={t} active={t.id === shown} />
          </li>
        ))}
        {value?.length === 0 && <li className="p-4 text-center text-sm text-muted">还没有触发器。可以在这里建，也可以让 agent 建</li>}
      </ul>
    </>
  )
  return (
    <Panes label="触发器" list={list} open={route.page !== 'triggers'}>
      {route.page === 'triggers' && <Nothing>选一个触发器，或新建一个</Nothing>}
      {route.page === 'newTrigger' && <Form agents={overview.agents} before={null} done={() => go({ page: 'triggers' }, 'replace')} />}
      {route.page === 'trigger' &&
        (trigger !== undefined ? (
          <Detail key={trigger.id} trigger={trigger} overview={overview} />
        ) : value === null ? (
          <Missing error={error} />
        ) : (
          <Nothing>没有这个触发器，可能已经删除了</Nothing>
        ))}
    </Panes>
  )
}

/** 一句话说现在怎么样。 */
function standing({ phase }: Trigger): string {
  switch (phase.kind) {
    case 'off':
      return '停用'
    case 'on':
      return phase.next === null ? '一直在听' : `下次 ${time(phase.next)}`
    case 'finished':
      return phase.missed === null ? '已经触发过' : '过去了，没有触发'
  }
}

function Row({ trigger, active }: { trigger: Trigger; active: boolean }) {
  return (
    <Link to={{ page: 'trigger', id: trigger.id }} className={`block rounded-xl px-2.5 py-2 ${active ? 'bg-accent/10' : 'hover:bg-surface-hover'}`}>
      <span className="flex items-baseline gap-2">
        <span className={`truncate text-sm font-medium ${trigger.phase.kind === 'on' ? '' : 'text-muted'}`}>{trigger.name}</span>
        {trigger.fault !== null && <span className="ml-auto shrink-0 text-xs text-danger">出错了</span>}
      </span>
      <span className="block truncate text-xs text-muted">
        {KIND[trigger.how.kind]} · {standing(trigger)} · {trigger.agent.name}
      </span>
    </Link>
  )
}

function Detail({ trigger, overview }: { trigger: Trigger; overview: Overview }) {
  const { id, name, agent, prompt, how, phase, skipped, last_session, last_fired, fault } = trigger
  const [editing, edit] = useState(false)
  const [quiet, setQuiet] = useState<string | null>(null)
  const { busy, error, run } = useAction()
  if (editing) return <Form agents={overview.agents} before={trigger} done={() => edit(false)} />
  const start = () =>
    void run(async () => {
      setQuiet(null)
      const did = await api.actOnTrigger(id, { kind: 'run' })
      // 检查可能要跑很久，这期间去了别的页面就不拉回来
      if (did.session !== null && location.pathname === url({ page: 'trigger', id })) go({ page: 'session', id: did.session })
      else if (did.session === null) setQuiet(did.quiet)
    })
  const remove = () => {
    if (!confirm(`删除触发器「${name}」？不能恢复。它开过的会话留着。`)) return
    void run(async () => {
      await api.actOnTrigger(id, { kind: 'delete' })
      go({ page: 'triggers' }, 'replace')
    })
  }
  const check = how.kind === 'stream' ? null : how.check
  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto flex max-w-3xl flex-col gap-4 px-4 py-5">
        <div className="flex items-center gap-2">
          <Link to={{ page: 'triggers' }} className="button button--ghost button--sm md:hidden">
            ‹ 返回
          </Link>
          <h1 className="min-w-0 text-lg font-medium break-words">{name}</h1>
        </div>
        <div className="flex flex-wrap gap-2">
          {phase.kind !== 'finished' && (
            <>
              <button type="button" disabled={busy} onClick={start} className="button button--primary button--sm">
                立即运行
              </button>
              <button
                type="button"
                disabled={busy}
                onClick={() => void run(() => api.actOnTrigger(id, { kind: 'edit', enabled: phase.kind === 'off' }))}
                className="button button--secondary button--sm"
              >
                {phase.kind === 'off' ? '启用' : '停用'}
              </button>
              <button type="button" disabled={busy} onClick={() => edit(true)} className="button button--ghost button--sm">
                编辑
              </button>
            </>
          )}
          <button type="button" disabled={busy} onClick={remove} className="button button--ghost button--sm">
            删除
          </button>
        </div>
        {error !== null && <Alert>{error}</Alert>}
        {quiet !== null && <p className="text-sm text-muted">没有触发：{quiet}</p>}
        {fault !== null && (
          <Alert>
            {time(fault.at)} 出错了：{fault.error}
          </Alert>
        )}
        {phase.kind === 'finished' && phase.missed !== null && (
          <Alert>
            {time(phase.at)} 没有触发：{phase.missed}
          </Alert>
        )}
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm [&_dt]:text-muted">
          <dt>现在</dt>
          <dd>{standing(trigger)}</dd>
          <dt>交给</dt>
          <dd>{agent.name}</dd>
          <dt>{KIND[how.kind]}</dt>
          <dd className="min-w-0">{how.kind === 'schedule' ? <code>{how.cron}</code> : how.kind === 'once' ? time(Date.parse(how.at)) : <Code>{how.command}</Code>}</dd>
          {how.kind === 'stream' && (
            <>
              <dt>攒事件</dt>
              <dd>{how.debounce_seconds} 秒</dd>
            </>
          )}
          {check !== null && (
            <>
              <dt>先检查</dt>
              <dd className="min-w-0">
                {check.fire_when === 'output' ? '有输出才触发' : '输出变了才触发'}，最多 {check.timeout_seconds} 秒
                <Code>{check.command}</Code>
              </dd>
            </>
          )}
          <dt>上次</dt>
          <dd>
            {last_fired === null ? '还没触发过' : time(last_fired)}{' '}
            {last_session !== null && (
              <Link to={{ page: 'session', id: last_session }} className="underline">
                看会话
              </Link>
            )}
          </dd>
          {skipped > 0 && (
            <>
              <dt>跳过</dt>
              <dd className="text-warning">上次的会话还没做完，连续跳过了 {skipped} 次</dd>
            </>
          )}
        </dl>
        <div className="rounded-2xl bg-surface px-4 py-3 text-sm break-words whitespace-pre-wrap shadow-sm">{prompt}</div>
      </div>
    </div>
  )
}

function Code({ children }: { children: string }) {
  return <pre className="overflow-x-auto rounded-lg bg-surface p-2 text-xs">{children}</pre>
}

// ---- 表单 ----

type Kind = How['kind']
type Draft = {
  name: string
  agent: string
  prompt: string
  kind: Kind
  cron: string
  at: string
  checking: boolean
  /** 检查的或常驻的命令，和它要的 secret */
  command: string
  secrets: string
  fire_when: 'output' | 'changed'
  timeout: string
  debounce: string
}

function initial(before: Trigger | null, agents: Agent[]): Draft {
  const how = before?.how
  const check = how === undefined || how.kind === 'stream' ? null : how.check
  const script = how?.kind === 'stream' ? how : check
  return {
    name: before?.name ?? '',
    agent: before?.agent.agent ?? agents[0]?.id ?? '',
    prompt: before?.prompt ?? '',
    kind: how?.kind ?? 'schedule',
    cron: how?.kind === 'schedule' ? how.cron : '0 9 * * *',
    at: how?.kind === 'once' ? local(new Date(how.at)) : '',
    checking: check !== null,
    command: script?.command ?? '',
    secrets: script?.secrets.join(' ') ?? '',
    fire_when: check?.fire_when ?? 'output',
    timeout: `${check?.timeout_seconds ?? 60}`,
    debounce: `${how?.kind === 'stream' ? how.debounce_seconds : 5}`,
  }
}

/** `<input type="datetime-local">` 要的写法，用浏览器的时区。 */
function local(at: Date): string {
  return new Date(at.getTime() - at.getTimezoneOffset() * 60_000).toISOString().slice(0, 16)
}

function how(draft: Draft): How {
  const { kind, command } = draft
  const secrets = draft.secrets.split(/[\s,，]+/).filter((name) => name !== '')
  if (kind === 'stream') return { kind, command, secrets, debounce_seconds: Number(draft.debounce) }
  const check = draft.checking ? { command, secrets, fire_when: draft.fire_when, timeout_seconds: Number(draft.timeout) } : null
  return kind === 'schedule' ? { kind, cron: draft.cron, check } : { kind, at: new Date(draft.at).toISOString(), check }
}

function Form({ agents, before, done }: { agents: Agent[]; before: Trigger | null; done: () => void }) {
  const [was] = useState(() => initial(before, agents))
  const [now, setNow] = useState(was)
  const { busy, error, run } = useAction()
  const set = (change: Partial<Draft>) => setNow({ ...now, ...change })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      const { name, prompt, agent } = now
      if (before === null) await api.createTrigger({ name, agent, prompt, how: how(now), enabled: true })
      else {
        // 怎么触发没改就不交，免得重算下次的时间、重起命令
        const rewired = JSON.stringify(how(now)) !== JSON.stringify(how(was))
        const changed = { ...(name !== was.name && { name }), ...(prompt !== was.prompt && { prompt }) }
        await api.actOnTrigger(before.id, { kind: 'edit', ...changed, ...(rewired && { how: how(now) }) })
      }
      done()
    })
  }
  const script = now.kind === 'stream' || now.checking
  const ready = [now.name, now.prompt, now.agent, now.kind === 'once' ? now.at : 'x', script ? now.command : 'x'].every((text) => text.trim() !== '')
  const text = (key: 'name' | 'cron' | 'secrets' | 'command') => ({ value: now[key], onChange: (e: { target: { value: string } }) => set({ [key]: e.target.value }) })
  return (
    <div className="h-full overflow-y-auto">
      <form onSubmit={submit} className="mx-auto flex max-w-2xl flex-col gap-4 px-4 py-6">
        <h1 className="text-lg font-medium">{before === null ? '新建触发器' : `编辑 ${before.name}`}</h1>
        <Field label="名字">
          <input {...text('name')} className="input input--primary w-full" />
        </Field>
        {before === null && (
          <Field label="交给谁">
            <Select value={now.agent} options={agents.map((a) => [a.id, a.name])} onChange={(agent) => set({ agent })} />
          </Field>
        )}
        <Field label="要它做什么" hint="每次触发都是一个新会话，它只看得到这段话">
          <textarea rows={5} value={now.prompt} onChange={(e) => set({ prompt: e.target.value })} className="textarea textarea--primary w-full" />
        </Field>
        <Field label="什么时候">
          <Select<Kind>
            value={now.kind}
            onChange={(kind) => set({ kind })}
            options={[
              ['schedule', '按 cron 定时'],
              ['once', '到某个时刻，只一次'],
              ['stream', '一直跑一条命令，它输出一行就是一个事件'],
            ]}
          />
        </Field>
        {now.kind === 'schedule' && (
          <Field label="cron" hint="分 时 日 月 周，用服务端配置的时区。如 0 9 * * 1-5 是工作日九点">
            <input {...text('cron')} className="input input--primary w-full font-mono" />
          </Field>
        )}
        {now.kind === 'once' && (
          <Field label="时刻" hint="用这台设备的时区">
            <input type="datetime-local" value={now.at} onChange={(e) => set({ at: e.target.value })} className="input input--primary w-full" />
          </Field>
        )}
        {now.kind !== 'stream' && (
          <label className="flex items-center gap-2 text-sm">
            <input type="checkbox" checked={now.checking} onChange={(e) => set({ checking: e.target.checked })} />
            先跑一条命令看有没有事，没事就不开会话
          </label>
        )}
        {script && (
          <>
            <Field label="命令" hint="bash，在 agent 的工作目录里跑">
              <textarea rows={4} {...text('command')} className="textarea textarea--primary w-full font-mono" />
            </Field>
            <Field label="secret" hint="要注入成环境变量的名字，用空格隔开">
              <input {...text('secrets')} className="input input--primary w-full font-mono" />
            </Field>
            {now.kind === 'stream' ? (
              <Field label="攒几秒" hint="第一个事件到了之后再等几秒，这期间的一起触发">
                <input type="number" min={0} max={3600} value={now.debounce} onChange={(e) => set({ debounce: e.target.value })} className="input input--primary w-full" />
              </Field>
            ) : (
              <div className="grid gap-4 sm:grid-cols-2">
                <Field label="什么算有事">
                  <Select
                    value={now.fire_when}
                    onChange={(fire_when) => set({ fire_when })}
                    options={[
                      ['output', '有输出'],
                      ['changed', '输出和上次不同'],
                    ]}
                  />
                </Field>
                <Field label="最多跑几秒">
                  <input type="number" min={1} max={3600} value={now.timeout} onChange={(e) => set({ timeout: e.target.value })} className="input input--primary w-full" />
                </Field>
              </div>
            )}
          </>
        )}
        {error !== null && <Alert>{error}</Alert>}
        <div className="flex justify-end gap-2">
          <button type="button" onClick={() => (before === null ? go({ page: 'triggers' }) : done())} className="button button--ghost button--sm">
            取消
          </button>
          <button type="submit" disabled={busy || !ready} className="button button--primary button--sm">
            {before === null ? '新建' : '保存'}
          </button>
        </div>
      </form>
    </div>
  )
}
