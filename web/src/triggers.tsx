import { Archive, Pencil, Play, Trash2 } from 'lucide-react'
import { useState } from 'react'
import * as api from './api/client'
import type { Agent, How, Overview, Trigger } from './api/types'
import { useFetched } from './feed'
import { AgentPicker, Pick } from './picker'
import { go, type Route } from './route'
import { Page } from './shell'
import {
  Alert,
  buttonCls,
  CardGrid,
  Chip,
  Code,
  CODE_BLOCK,
  CollapsibleCard,
  Dialog,
  DialogBody,
  DialogFooter,
  DialogHeader,
  DialogHeading,
  EmptyHint,
  Field,
  GroupSection,
  INPUT,
  Link,
  Missing,
  Spinner,
  Switch,
  TEXTAREA,
  time,
  useAction,
} from './ui'

/** 触发方式在界面上的名字与选择时的一句话说明。 */
const KIND: Record<How['kind'], [title: string, summary: string]> = {
  schedule: ['定时', '按 cron 表达式周期运行'],
  once: ['一次性', '到指定时间运行一次，之后移入「已结束」'],
  stream: ['流式', '托管一条常驻命令，它输出的每一行是一个事件'],
}

/** 自动发起会话的入口：定时、一次性、流式。按 agent 分组的卡片网格，点卡片看详情。 */
export function Triggers({ route, overview, changes }: { route: Route; overview: Overview; changes: number }) {
  const { value, error } = useFetched('triggers', changes, api.triggers)
  const opened = route.page === 'trigger' ? route.id : null
  const live = value?.filter((t) => t.phase.kind !== 'finished') ?? []
  const finished = value?.filter((t) => t.phase.kind === 'finished') ?? []
  // 按 agent 分组：组的顺序同 agent 列表，列表里没有的 agent 排在最后；组内保持接口给的顺序
  const rank = (who: string | null) => {
    const i = overview.agents.findIndex((a) => a.id === who)
    return i < 0 ? overview.agents.length : i
  }
  const groups = [...new Set(live.map((t) => t.agent.agent ?? t.agent.name))]
    .map((key) => live.filter((t) => (t.agent.agent ?? t.agent.name) === key))
    .sort((a, b) => rank(a[0]?.agent.agent ?? null) - rank(b[0]?.agent.agent ?? null))
  const current = value?.find((t) => t.id === opened)
  const close = () => go({ page: 'triggers' })
  return (
    <Page title="触发器" wide>
      <div className="mx-auto flex w-full max-w-7xl flex-col gap-4 px-4 py-3">
        <CollapsibleCard title="新建触发器">
          <NewForm agents={overview.agents} />
        </CollapsibleCard>
        {error !== null && value !== null && <Alert title="重新加载失败，显示的是之前的内容">{error}</Alert>}
        {value === null ? (
          <Missing error={error} />
        ) : (
          <>
            {live.length === 0 && <EmptyHint>没有触发器</EmptyHint>}
            {groups.map((ts) => (
              <GroupSection key={ts[0]?.agent.agent ?? ts[0]?.agent.name} name={ts[0]?.agent.name ?? ''} count={ts.length}>
                <CardGrid>
                  {ts.map((t) => (
                    <TriggerCard key={t.id} trigger={t} showAgent={false} />
                  ))}
                </CardGrid>
              </GroupSection>
            ))}
            <CollapsibleCard title="已结束" Icon={Archive}>
              {finished.length === 0 ? (
                <EmptyHint>还没有跑完的一次性触发器</EmptyHint>
              ) : (
                <CardGrid>
                  {finished.map((t) => (
                    <TriggerCard key={t.id} trigger={t} showAgent />
                  ))}
                </CardGrid>
              )}
            </CollapsibleCard>
          </>
        )}
      </div>
      {route.page === 'newTrigger' && (
        <Dialog onClose={close} label="新建触发器" className="sm:max-w-3xl">
          <DialogHeader>
            <DialogHeading>新建触发器</DialogHeading>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-4">
            <NewForm agents={overview.agents} />
          </DialogBody>
        </Dialog>
      )}
      {opened !== null && current !== undefined && <Detail key={current.id} trigger={current} agents={overview.agents} close={close} />}
    </Page>
  )
}

/** 卡片上的一行配置摘要，完整内容在详情里。 */
function summary({ how, phase }: Trigger): string {
  switch (how.kind) {
    case 'schedule':
      return phase.kind === 'on' && phase.next !== null ? `${how.cron} · 下次 ${time(phase.next)}` : how.cron
    case 'once':
      return `计划 ${time(Date.parse(how.at))}`
    case 'stream':
      return how.command
  }
}

/** 需要人注意的状态：卡片上只给一句话，原因在详情里。 */
function warning(t: Trigger): string | null {
  if (t.fault !== null) return t.how.kind === 'stream' ? '流式命令反复退出' : '前置检查出错'
  if (t.phase.kind === 'finished' && t.phase.missed !== null) return '过去了，没有触发'
  return t.skipped > 0 ? `已连续跳过 ${t.skipped} 次` : null
}

const checkOf = (how: How) => (how.kind === 'stream' ? null : how.check)

/** 网格里的一张卡片：各项只显示开头，点开看详情。整张卡片可点（铺满的透明按钮），开关浮在它上面。 */
function TriggerCard({ trigger: t, showAgent }: { trigger: Trigger; showAgent: boolean }) {
  const finished = t.phase.kind === 'finished'
  const check = checkOf(t.how)
  const warn = warning(t)
  return (
    <div className={`card ${finished ? 'card--secondary' : 'card--default'} relative gap-2 transition-shadow hover:shadow-md`}>
      <Link
        to={{ page: 'trigger', id: t.id }}
        label={`查看触发器「${t.name}」的详情`}
        className="absolute inset-0 z-0 cursor-pointer rounded-[inherit] outline-none focus-visible:ring-2 focus-visible:ring-accent"
      >
        {null}
      </Link>
      <div className="pointer-events-none flex items-start gap-2">
        <div className="min-w-0 flex-1">
          <div className="truncate font-medium">{t.name}</div>
          <div className="mt-1 flex flex-wrap items-center gap-1.5">
            <Chip>{KIND[t.how.kind][0]}</Chip>
            {showAgent && <Chip tone="accent">{t.agent.name}</Chip>}
            {warn !== null && <Chip tone="warning">{warn}</Chip>}
          </div>
        </div>
        {/* 已结束的触发器不能启停 */}
        {!finished && (
          <div className="pointer-events-auto relative z-10">
            <EnableSwitch trigger={t} />
          </div>
        )}
      </div>
      <div className="pointer-events-none flex min-w-0 flex-col gap-1.5">
        <code className="truncate font-mono text-xs text-muted">{summary(t)}</code>
        {check !== null && (
          <div className="truncate text-xs text-muted">
            前置检查：<code className="font-mono">{check.command}</code>
          </div>
        )}
        <p className="line-clamp-3 text-sm break-words whitespace-pre-wrap">{t.prompt}</p>
        <div className="text-xs text-muted">{finished && t.phase.kind === 'finished' ? `完成 ${time(t.phase.at)}` : t.last_fired !== null ? `上次触发 ${time(t.last_fired)}` : '还没有触发过'}</div>
      </div>
    </div>
  )
}

/** 启用开关：卡片和详情里共用。 */
function EnableSwitch({ trigger: t }: { trigger: Trigger }) {
  const { busy, error, run } = useAction()
  return (
    <span title={error ?? undefined}>
      <Switch label={`启用触发器「${t.name}」`} checked={t.phase.kind === 'on'} disabled={busy} onChange={(on) => void run(() => api.actOnTrigger(t.id, { kind: 'edit', enabled: on }))} />
      {error !== null && <span className="sr-only">{error}</span>}
    </span>
  )
}

/** 详情弹窗：查看或编辑。 */
function Detail({ trigger: t, agents, close }: { trigger: Trigger; agents: Agent[]; close: () => void }) {
  const [editing, setEditing] = useState(false)
  const finished = t.phase.kind === 'finished'
  return (
    <Dialog onClose={close} label="触发器详情" className="sm:max-w-3xl">
      <DialogHeader className="flex flex-row items-start gap-3 pr-8">
        <div className="min-w-0 flex-1">
          <DialogHeading className="break-all">{t.name}</DialogHeading>
          <div className="mt-1 flex flex-wrap items-center gap-1.5 text-xs text-muted">
            <Chip>{KIND[t.how.kind][0]}</Chip>
            <Chip tone="accent">{t.agent.name}</Chip>
            <KindStatus trigger={t} />
            {t.phase.kind === 'finished' && <span>· 完成 {time(t.phase.at)}</span>}
          </div>
        </div>
        {!finished && <EnableSwitch trigger={t} />}
      </DialogHeader>
      {editing && !finished ? <Editor trigger={t} agents={agents} done={() => setEditing(false)} /> : <Shown trigger={t} edit={() => setEditing(true)} close={close} />}
    </Dialog>
  )
}

/** 这种方式自己的运行状态：下次时间、进程等。 */
function KindStatus({ trigger: t }: { trigger: Trigger }) {
  switch (t.how.kind) {
    case 'schedule':
      return (
        <span>
          <Code className="text-xs">{t.how.cron}</Code>
          {t.phase.kind === 'on' && t.phase.next !== null && ` · 下次 ${time(t.phase.next)}`}
          {t.skipped > 0 && <span className="text-warning"> · 已连续跳过 {t.skipped} 次：上次的会话还没做完</span>}
        </span>
      )
    case 'once':
      return <span>计划 {time(Date.parse(t.how.at))}</span>
    case 'stream':
      return (
        <span className="flex flex-col gap-1">
          <Code className="text-xs break-all">{t.how.command}</Code>
          <span>{t.phase.kind === 'on' ? '一直在听' : '未在运行'} · stderr：<code className="font-mono text-xs">trigger-logs/{t.name}.stderr.log</code></span>
        </span>
      )
  }
}

/** 详情正文开头的几行，查看与编辑时都显示。 */
function Facts({ trigger: t }: { trigger: Trigger }) {
  return (
    <>
      <div className="text-xs text-muted">
        {t.last_fired === null ? '还没有触发过' : `上次触发 ${time(t.last_fired)}`}
        {t.last_session !== null && (
          <span>
            {' · '}
            <Link to={{ page: 'session', id: t.last_session }} className="text-accent">
              上次会话
            </Link>
          </span>
        )}
      </div>
      {t.fault !== null && (
        <Alert title={t.how.kind === 'stream' ? '流式命令反复退出' : '前置检查出错，未触发'}>
          {time(t.fault.at)} {t.fault.error}
        </Alert>
      )}
      {t.phase.kind === 'finished' && t.phase.missed !== null && <Alert title="没有触发">{t.phase.missed}</Alert>}
    </>
  )
}

function Shown({ trigger: t, edit, close }: { trigger: Trigger; edit: () => void; close: () => void }) {
  const { busy, error, run } = useAction()
  const [quiet, setQuiet] = useState<string | null>(null)
  const finished = t.phase.kind === 'finished'
  const check = checkOf(t.how)
  const start = () =>
    void run(async () => {
      setQuiet(null)
      const did = await api.actOnTrigger(t.id, { kind: 'run' })
      if (did.session !== null) go({ page: 'session', id: did.session })
      else setQuiet(did.quiet)
    })
  const remove = () => {
    if (!confirm(finished ? `删除「${t.name}」的记录？\n它发起的会话不会被删除。` : `删除触发器「${t.name}」？`)) return
    void run(async () => {
      await api.actOnTrigger(t.id, { kind: 'delete' })
      close()
    })
  }
  return (
    <>
      <DialogBody className="flex flex-col gap-3">
        <Facts trigger={t} />
        {quiet !== null && <div className="text-xs text-muted">立即运行：{quiet}</div>}
        {check !== null && (
          <div className="flex flex-col gap-1 text-xs text-muted">
            <div>前置检查 · {check.fire_when === 'output' ? '有输出就触发' : '输出变化才触发'}</div>
            <pre className={CODE_BLOCK}>{check.command}</pre>
          </div>
        )}
        <p className="text-sm whitespace-pre-wrap">{t.prompt}</p>
        {error !== null && <Alert>{error}</Alert>}
      </DialogBody>
      <DialogFooter className="flex flex-wrap justify-start gap-2">
        {!finished && (
          <>
            <button type="button" onClick={edit} className={buttonCls('secondary', 'sm')}>
              <Pencil className="size-4" aria-hidden />
              编辑
            </button>
            <button type="button" disabled={busy || t.phase.kind !== 'on'} onClick={start} className={buttonCls('secondary', 'sm')}>
              {busy ? <Spinner /> : <Play className="size-4" aria-hidden />}
              立即运行
            </button>
          </>
        )}
        <button type="button" disabled={busy} onClick={remove} className={buttonCls('danger-soft', 'sm')}>
          <Trash2 className="size-4" aria-hidden />
          {finished ? '删除记录' : '删除'}
        </button>
      </DialogFooter>
    </>
  )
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


/** 触发方式各自的配置和前置检查的输入框；新建和编辑共用。 */
function Fields({ now, set, fresh }: { now: Draft; set: (change: Partial<Draft>) => void; fresh: boolean }) {
  const text = (key: 'name' | 'cron' | 'secrets' | 'command') => ({ value: now[key], onChange: (e: { target: { value: string } }) => set({ [key]: e.target.value }) })
  return (
    <>
      {fresh && (
        <Pick<Kind>
          label="触发方式"
          value={now.kind}
          onChange={(kind) => set({ kind, checking: kind === 'stream' ? false : now.checking })}
          options={(Object.keys(KIND) as Kind[]).map((k) => ({ id: k, label: KIND[k][0], description: KIND[k][1] }))}
        />
      )}
      {now.kind === 'schedule' && (
        <Field label="cron 表达式" hint="5 段式 cron 表达式，按服务端配置文件中的 timezone 解释，如 */5 * * * *">
          <input {...text('cron')} className={`${INPUT} font-mono`} />
        </Field>
      )}
      {now.kind === 'once' && (
        <Field label="触发时间" hint="用这台设备的时区；必须是将来的时间。触发一次之后它就从列表里消失，在「已结束」里还能看到结果">
          <input type="datetime-local" value={now.at} onChange={(e) => set({ at: e.target.value })} className={INPUT} />
        </Field>
      )}
      {now.kind === 'stream' && (
        <>
          <Field label="常驻命令（bash，在 agent 的工作目录里运行）" hint="stdout 每一行是一个事件；退出后按退避自动重启，停用或删除时被杀掉。stderr 写到工作目录的 trigger-logs/<名称>.stderr.log">
            <textarea rows={3} {...text('command')} className={`${TEXTAREA} font-mono text-sm`} />
          </Field>
          <Field label="合并窗口（秒）" hint="第一行到达后再等这么久，期间的行合并成一次触发；上次的会话还在忙时事件排队，它结束后一起投递">
            <input type="number" min={0} max={3600} value={now.debounce} onChange={(e) => set({ debounce: e.target.value })} className={`${INPUT} font-mono`} />
          </Field>
          <Field label="secret（可选）" hint="vault 里的 key，空格或逗号分隔，作为同名环境变量传给命令">
            <input {...text('secrets')} className={`${INPUT} font-mono`} />
          </Field>
        </>
      )}
      {now.kind !== 'stream' && (
        <div className="flex flex-col gap-2 rounded-xl border border-separator p-3">
          <Switch label="前置检查：先跑一条命令，有事才调用 agent" checked={now.checking} onChange={(checking) => set({ checking })} showLabel />
          {now.checking && (
            <div className="flex flex-col gap-2">
              <Field
                label="命令（bash，在 agent 的工作目录里执行）"
                hint="退出码 0：按下面的条件决定是否触发，输出作为事件交给 agent；非 0 视为检查出错，不触发并告警一次"
              >
                <textarea rows={3} {...text('command')} className={`${TEXTAREA} font-mono text-sm`} />
              </Field>
              <Pick<'output' | 'changed'>
                label="触发条件"
                value={now.fire_when}
                onChange={(fire_when) => set({ fire_when })}
                options={[
                  { id: 'output', label: '有输出就触发', description: '没有输出就跳过；适合脚本自己记游标、只打印新内容' },
                  { id: 'changed', label: '输出变化才触发', description: '与上次输出比较，交给 agent 差异和完整输出；第一次只记录基线' },
                ]}
              />
              <Field label="最多跑几秒">
                <input type="number" min={1} max={3600} value={now.timeout} onChange={(e) => set({ timeout: e.target.value })} className={INPUT} />
              </Field>
              <Field label="secret（可选）" hint="vault 里的 key，空格或逗号分隔，作为同名环境变量传给命令">
                <input {...text('secrets')} className={`${INPUT} font-mono`} />
              </Field>
            </div>
          )}
        </div>
      )}
    </>
  )
}

const ready = (now: Draft) =>
  [now.name, now.prompt, now.agent, now.kind === 'once' ? now.at : 'x', now.kind === 'stream' || now.checking ? now.command : 'x'].every((text) => text.trim() !== '')

/** 新建：建好一条就换一份新的表单。 */
function NewForm({ agents }: { agents: Agent[] }) {
  const [generation, setGeneration] = useState(0)
  return <NewFields key={generation} agents={agents} created={() => setGeneration(generation + 1)} />
}

function NewFields({ agents, created }: { agents: Agent[]; created: () => void }) {
  const [now, setNow] = useState(() => ({ ...initial(null, agents), agent: '' }))
  const { busy, error, run } = useAction()
  const set = (change: Partial<Draft>) => setNow({ ...now, ...change })
  const create = () =>
    void run(async () => {
      await api.createTrigger({ name: now.name, agent: now.agent, prompt: now.prompt, how: how(now), enabled: true })
      created()
    })
  return (
    <div className="flex flex-col gap-4">
      <Field label="名称" hint="小写字母、数字和 -，如 daily-report">
        <input value={now.name} onChange={(e) => set({ name: e.target.value })} className={`${INPUT} font-mono`} />
      </Field>
      <AgentPicker label="Agent" value={now.agent === '' ? null : now.agent} onChange={(agent) => set({ agent })} agents={agents} keyOf={(a) => a.id} />
      <Fields now={now} set={set} fresh />
      <Field
        label="处理说明"
        hint="每次触发新开这个 agent 的一个会话；事件内容（如流式命令输出的行）附在其后。触发的会话不会自动推送，需要时在说明里要求 agent 调用 notify_user"
      >
        <textarea rows={5} value={now.prompt} onChange={(e) => set({ prompt: e.target.value })} className={TEXTAREA} />
      </Field>
      {error !== null && <Alert>{error}</Alert>}
      <div>
        <button type="button" disabled={busy || !ready(now)} onClick={create} className={buttonCls()}>
          {busy && <Spinner />}
          创建
        </button>
      </div>
    </div>
  )
}

/** 编辑：保存时只发改过的字段（怎么触发没改就不交，免得重算下次的时间、重起命令）。 */
function Editor({ trigger, agents, done }: { trigger: Trigger; agents: Agent[]; done: () => void }) {
  const [was] = useState(() => initial(trigger, agents))
  const [now, setNow] = useState(was)
  const { busy, error, run } = useAction()
  const set = (change: Partial<Draft>) => setNow({ ...now, ...change })
  const save = () =>
    void run(async () => {
      const rewired = JSON.stringify(how(now)) !== JSON.stringify(how(was))
      const changed = { ...(now.name !== was.name && { name: now.name }), ...(now.prompt !== was.prompt && { prompt: now.prompt }) }
      if (rewired || Object.keys(changed).length > 0) await api.actOnTrigger(trigger.id, { kind: 'edit', ...changed, ...(rewired && { how: how(now) }) })
      done()
    })
  return (
    <>
      <DialogBody className="flex flex-col gap-3">
        <Facts trigger={trigger} />
        <Field label="名称">
          <input value={now.name} onChange={(e) => set({ name: e.target.value })} className={`${INPUT} font-mono`} />
        </Field>
        <Fields now={now} set={set} fresh={false} />
        <Field label="处理说明">
          <textarea rows={5} value={now.prompt} onChange={(e) => set({ prompt: e.target.value })} className={TEXTAREA} />
        </Field>
        {error !== null && <Alert>{error}</Alert>}
      </DialogBody>
      <DialogFooter className="flex flex-wrap justify-start gap-2">
        <button type="button" disabled={busy || !ready(now)} onClick={save} className={buttonCls('primary', 'sm')}>
          {busy && <Spinner />}
          保存
        </button>
        <button type="button" onClick={done} className={buttonCls('tertiary', 'sm')}>
          取消
        </button>
      </DialogFooter>
    </>
  )
}
