import type { ReactNode } from 'react'
import type { AccessUser, Agent, Who } from '../api/types'
import { Alert, Field, Link, Select } from '../ui'
import { REACH, via } from './access'
import type { Place } from './place'

export function To({ at, className, current, children }: { at: Place; className: string; current?: boolean; children: ReactNode }) {
  return (
    <Link to={{ page: 'manage', at }} className={className} {...(current !== undefined && { current })}>
      {children}
    </Link>
  )
}

/** 右边的一页。`back`：窄屏上返回哪里。 */
export function Sheet({ back, title, tags, actions, error = null, children }: { back: Place; title: string; tags?: ReactNode; actions?: ReactNode; error?: string | null; children: ReactNode }) {
  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto flex max-w-3xl flex-col gap-4 px-4 py-5">
        <div className="flex items-center gap-2">
          <To at={back} className="button button--ghost button--sm md:hidden">
            ‹ 返回
          </To>
          <h1 className="min-w-0 text-lg font-medium break-words">{title}</h1>
          {tags}
        </div>
        {actions !== undefined && <div className="flex flex-wrap gap-2">{actions}</div>}
        {error !== null && <Alert>{error}</Alert>}
        {children}
      </div>
    </div>
  )
}

export function Tag({ children }: { children: string }) {
  return <span className="shrink-0 rounded-full bg-accent/10 px-2 py-0.5 text-xs text-accent">{children}</span>
}

export function Button({ look = 'ghost', disabled = false, onClick, children }: { look?: 'primary' | 'secondary' | 'ghost' | 'danger-soft'; disabled?: boolean; onClick: () => void; children: ReactNode }) {
  return (
    <button type="button" disabled={disabled} onClick={onClick} className={`button button--${look} button--sm`}>
      {children}
    </button>
  )
}

/** 一张表单最后的取消和提交。 */
export function Submit({ label, ready, error, cancel }: { label: string; ready: boolean; error: string | null; cancel: () => void }) {
  return (
    <>
      {error !== null && <Alert>{error}</Alert>}
      <div className="flex justify-end gap-2">
        <Button onClick={cancel}>取消</Button>
        <button type="submit" disabled={!ready} className="button button--primary button--sm">
          {label}
        </button>
      </div>
    </>
  )
}

export function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2">
      <h2 className="text-sm font-medium text-muted">{title}</h2>
      {children}
    </section>
  )
}

/** 列表里的一行。 */
export function Row({ at, active, title, tag, about }: { at: Place; active: boolean; title: string; tag?: string | undefined; about: string }) {
  return (
    <To at={at} className={`block rounded-xl px-2.5 py-2 ${active ? 'bg-accent/10' : 'hover:bg-surface-hover'}`}>
      <span className="flex items-baseline gap-2">
        <span className="truncate text-sm font-medium">{title}</span>
        {tag !== undefined && <span className="ml-auto shrink-0 text-xs text-muted">{tag}</span>}
      </span>
      <span className="block truncate text-xs text-muted">{about}</span>
    </To>
  )
}

const PLATFORM = ''

/** 归谁。`null` 是平台。 */
export function Owner({ agents, value, onChange }: { agents: Agent[]; value: string | null; onChange: (owner: string | null) => void }) {
  return (
    <Field label="归谁" hint="主人总能用、能改。归平台的，谁能用看权限规则">
      <Select value={value ?? PLATFORM} options={[[PLATFORM, '平台'], ...agents.map((a): [string, string] => [a.id, a.name])]} onChange={(id) => onChange(id === PLATFORM ? null : id)} />
    </Field>
  )
}

/** 转移归属：选了就转。 */
export function Give({ agents, owner, busy, give }: { agents: Agent[]; owner: Who | null; busy: boolean; give: (owner: string | null) => void }) {
  const now = owner?.agent ?? PLATFORM
  const known = now === PLATFORM || agents.some((a) => a.id === now)
  return (
    <label className="flex items-center gap-2 text-sm">
      <span className="shrink-0 text-muted">归</span>
      <select
        value={now}
        disabled={busy}
        onChange={(e) => {
          const to = e.target.selectedOptions[0]?.text ?? ''
          if (confirm(`转给${to}？原来的主人要有规则才能继续用。`)) give(e.target.value === PLATFORM ? null : e.target.value)
        }}
        className="input input--primary min-w-0 flex-1 sm:max-w-60"
      >
        <option value={PLATFORM}>平台</option>
        {!known && <option value={now}>{owner?.name}</option>}
        {agents.map((a) => (
          <option key={a.id} value={a.id}>
            {a.name}
          </option>
        ))}
      </select>
    </label>
  )
}

/** 哪些 agent 能用。 */
export function Users({ users }: { users: AccessUser[] }) {
  if (users.length === 0) return <p className="text-sm text-muted">还没有 agent 能用</p>
  if (users.every((u) => u.via.kind === 'everyone')) return <p className="text-sm">全部 agent</p>
  return (
    <ul className="flex flex-col gap-1 text-sm">
      {users.map((u) => (
        <li key={u.agent.agent} className="min-w-0 break-words">
          {u.agent.name}
          <span className="text-xs text-muted">
            {' '}
            {via(u.via)}
            {REACH[u.reach]}
          </span>
        </li>
      ))}
    </ul>
  )
}

/** 存着的原文。 */
export function Text({ children }: { children: string }) {
  return <pre className="overflow-x-auto rounded-2xl bg-surface px-4 py-3 font-sans text-sm break-words whitespace-pre-wrap shadow-sm">{children}</pre>
}

export function size(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let [n, i] = [bytes / 1024, 0]
  while (n >= 1024 && i < units.length - 1) [n, i] = [n / 1024, i + 1]
  return `${n < 10 ? n.toFixed(1) : Math.round(n)} ${units[i]}`
}
