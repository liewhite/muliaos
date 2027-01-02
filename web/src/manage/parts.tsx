import type { ReactNode } from 'react'
import type { AccessUser, Agent, Who } from '../api/types'
import { Page } from '../shell'
import { Alert, buttonCls, Card, Chip, Field, INPUT, Link, LinkCard, Select } from '../ui'
import { REACH, via } from './access'
import type { Place } from './place'

export function To({ at, className, current, children }: { at: Place; className: string; current?: boolean; children: ReactNode }) {
  return (
    <Link to={{ page: 'manage', at }} className={className} {...(current !== undefined && { current })}>
      {children}
    </Link>
  )
}

/** 右边的一页（旧版的 page：头部有返回、标题和操作，内容居中）。`back`：返回哪里。 */
export function Sheet({ back, title, tags, actions, error = null, children }: { back: Place; title: string; tags?: ReactNode; actions?: ReactNode; error?: string | null; children: ReactNode }) {
  return (
    <Page
      back={{ page: 'manage', at: back }}
      title={
        <span className="flex min-w-0 items-center gap-2">
          <span className="truncate">{title}</span>
          {tags}
        </span>
      }
    >
      {actions !== undefined && <div className="flex flex-wrap gap-2">{actions}</div>}
      {error !== null && <Alert>{error}</Alert>}
      {children}
    </Page>
  )
}

export function Tag({ tone = 'accent', children }: { tone?: 'accent' | 'warning' | 'danger' | 'default'; children: string }) {
  return <Chip tone={tone}>{children}</Chip>
}

export function Button({ look = 'ghost', disabled = false, onClick, children }: { look?: 'primary' | 'secondary' | 'ghost' | 'danger-soft'; disabled?: boolean; onClick: () => void; children: ReactNode }) {
  return (
    <button type="button" disabled={disabled} onClick={onClick} className={buttonCls(look, 'sm')}>
      {children}
    </button>
  )
}

/** 一张表单最后的提交和取消。 */
export function Submit({ label, ready, error, cancel }: { label: string; ready: boolean; error: string | null; cancel: () => void }) {
  return (
    <>
      {error !== null && <Alert>{error}</Alert>}
      <div className="flex flex-wrap gap-2">
        <button type="submit" disabled={!ready} className={buttonCls()}>
          {label}
        </button>
        <button type="button" onClick={cancel} className={buttonCls('ghost')}>
          取消
        </button>
      </div>
    </>
  )
}

/** 一块：卡片，标题在上。 */
export function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Card>
      <div className="card__header">
        <h2 className="card__title text-sm">{title}</h2>
      </div>
      <div className="card__content flex flex-col gap-2">{children}</div>
    </Card>
  )
}

/** 列表里的一张卡片：标题、说明（一行），`tag`：右上的小字。 */
export function Row({ at, active, title, tag, about, chips }: { at: Place; active: boolean; title: string; tag?: string | undefined; about: string; chips?: ReactNode }) {
  return (
    <LinkCard to={{ page: 'manage', at }} active={active}>
      <div className="card__header">
        <div className="flex items-baseline gap-2">
          <h3 className="card__title min-w-0 truncate">{title}</h3>
          {tag !== undefined && <span className="ml-auto shrink-0 text-xs text-muted">{tag}</span>}
        </div>
        <p className="card__description truncate" title={about}>
          {about}
        </p>
      </div>
      {chips !== undefined && <div className="card__footer flex flex-wrap gap-2">{chips}</div>}
    </LinkCard>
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
        className={`${INPUT} min-w-0 flex-1 sm:max-w-60`}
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
  return <pre className="card card--default overflow-x-auto font-sans text-sm break-words whitespace-pre-wrap">{children}</pre>
}

export function size(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let [n, i] = [bytes / 1024, 0]
  while (n >= 1024 && i < units.length - 1) [n, i] = [n / 1024, i + 1]
  return `${n < 10 ? n.toFixed(1) : Math.round(n)} ${units[i]}`
}
