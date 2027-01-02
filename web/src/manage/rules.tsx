import { useEffect, useState } from 'react'
import { reason } from '../api/client'
import type { Access, AccessItem } from '../api/types'
import { Alert, Field, Spinner } from '../ui'
import { type Group, groups, KIND, suggestions } from './access'

/** 一行一条规则，也可以从现有的工具和资源里挑。 */
export function Rules({ label, hint, value, items, onChange }: { label: string; hint: string; value: string; items: AccessItem[]; onChange: (value: string) => void }) {
  return (
    <div className="flex flex-col gap-1">
      <Field label={label} hint={hint}>
        <textarea rows={3} spellCheck={false} autoCapitalize="off" value={value} onChange={(e) => onChange(e.target.value)} className="textarea textarea--secondary textarea--full-width font-mono" />
      </Field>
      <select
        aria-label={`给「${label}」加一条`}
        value=""
        onChange={(e) => onChange([value.trimEnd(), e.target.value].filter((text) => text !== '').join('\n'))}
        className="input input--secondary input--full-width"
      >
        <option value="">从现有的里加一条…</option>
        {suggestions(items).map((rule) => (
          <option key={rule}>{rule}</option>
        ))}
      </select>
    </div>
  )
}

/** 边填边看最终能用什么。`draft` 变了稍后重新算。 */
export function Preview<T>({ draft, load }: { draft: T; load: (draft: T) => Promise<Access> }) {
  const [shown, show] = useState<{ access: Access | null; error: string | null }>({ access: null, error: null })
  const key = JSON.stringify(draft)
  useEffect(() => {
    let over = false
    const waiting = window.setTimeout(async () => {
      try {
        const access = await load(draft)
        if (!over) show({ access, error: null })
      } catch (e) {
        if (!over) show((was) => ({ ...was, error: reason(e) }))
      }
    }, 400)
    return () => {
      over = true
      clearTimeout(waiting)
    }
    // draft 每次渲染都是新的，内容由 key 说了算
  }, [key])
  return (
    <div className="flex flex-col gap-2 rounded-2xl border border-separator p-3">
      <span className="text-sm font-medium">预览：最终能用什么</span>
      {shown.error !== null ? <Alert>{shown.error}</Alert> : shown.access === null ? <Spinner /> : <Usable access={shown.access} />}
    </div>
  )
}

export function Usable({ access }: { access: Access }) {
  const { usable, denied } = groups(access)
  return (
    <div className="flex flex-col gap-1 text-sm">
      {usable.length === 0 && <p className="text-muted">什么都没给</p>}
      {usable.map((group) => (
        <Kind key={group.kind} title={KIND[group.kind]} group={group} />
      ))}
      {denied.map((group) => (
        <Kind key={group.kind} title={`禁止的${KIND[group.kind]}`} group={group} />
      ))}
    </div>
  )
}

function Kind({ title, group }: { title: string; group: Group }) {
  return (
    <details>
      <summary className="cursor-pointer py-1">
        {title} <span className="text-xs text-muted">{group.count}</span>
      </summary>
      <dl className="flex flex-col gap-2 border-l-2 border-separator py-1 pl-3">
        {group.sources.map(({ from, names }) => (
          <div key={from} className="min-w-0 break-words">
            <dt className="text-xs text-muted">{from}</dt>
            <dd>{names.join('、')}</dd>
          </div>
        ))}
      </dl>
    </details>
  )
}
