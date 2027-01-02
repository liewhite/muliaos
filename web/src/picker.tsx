import { Archive, Check, ChevronDown, ChevronRight, Folder } from 'lucide-react'
import { type ReactNode, useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { SearchBox } from './ui'

const GAP = 4

/** 下拉的壳（HeroUI 的 Select 外观）：标签、显示当前值的按钮、点开的弹层；点到外面或按 Esc 收起。
 * 弹层挂在 body 上、fixed 定位跟着按钮：不被卡片的 overflow 裁掉；下方放不下时翻到上方。
 * `panel` 每次打开新建一份（搜索词等随之清空），参数是收起弹层的函数。 */
export function Dropdown({
  label,
  shown,
  placeholder = '请选择',
  hint,
  disabled = false,
  panelCls = '',
  panel,
}: {
  label: string
  shown: ReactNode | null
  placeholder?: string
  hint?: ReactNode
  disabled?: boolean
  panelCls?: string
  panel: (close: () => void) => ReactNode
}) {
  const id = useId()
  const [open, setOpen] = useState(false)
  const trigger = useRef<HTMLButtonElement>(null)
  const floating = useRef<HTMLDivElement>(null)
  const place = () => {
    const t = trigger.current
    const el = floating.current
    if (t === null || el === null) return
    const r = t.getBoundingClientRect()
    const below = innerHeight - r.bottom - GAP * 2
    const above = r.top - GAP * 2
    el.style.minWidth = `${r.width}px`
    el.style.left = `${Math.max(GAP, Math.min(r.left, innerWidth - el.offsetWidth - GAP))}px`
    if (below >= Math.min(el.scrollHeight, 320) || below >= above) {
      el.style.top = `${r.bottom + GAP}px`
      el.style.bottom = 'auto'
      el.style.maxHeight = `${below}px`
    } else {
      el.style.top = 'auto'
      el.style.bottom = `${innerHeight - r.top + GAP}px`
      el.style.maxHeight = `${above}px`
    }
  }
  useLayoutEffect(() => {
    if (open) place()
  })
  useEffect(() => {
    if (!open) return
    const outside = (e: PointerEvent) => {
      const at = e.target
      if (at instanceof Node && !floating.current?.contains(at) && !trigger.current?.contains(at)) setOpen(false)
    }
    const escape = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.stopPropagation()
      setOpen(false)
    }
    const moved = (e: Event) => {
      if (!(e.target instanceof Node && floating.current?.contains(e.target))) place()
    }
    addEventListener('pointerdown', outside)
    addEventListener('keydown', escape, true)
    addEventListener('resize', place)
    document.addEventListener('scroll', moved, true)
    return () => {
      removeEventListener('pointerdown', outside)
      removeEventListener('keydown', escape, true)
      removeEventListener('resize', place)
      document.removeEventListener('scroll', moved, true)
    }
  }, [open])
  return (
    <div className="select select--full-width select--secondary relative">
      <span className="label" id={`${id}-l`}>
        {label}
      </span>
      <button
        ref={trigger}
        type="button"
        className="select__trigger select__trigger--full-width"
        aria-labelledby={`${id}-l`}
        aria-haspopup="listbox"
        aria-expanded={open}
        data-open={open}
        disabled={disabled}
        onClick={() => setOpen(!open)}
      >
        <span className="select__value flex min-w-0 items-center gap-2" data-placeholder={shown === null}>
          {shown ?? <span className="text-muted">{placeholder}</span>}
        </span>
        <ChevronDown className="select__indicator size-4" aria-hidden />
      </button>
      {hint !== undefined && <div className="description">{hint}</div>}
      {open &&
        createPortal(
          <div ref={floating} className={`fixed z-50 flex flex-col overflow-hidden rounded-xl bg-overlay shadow-lg ring-1 ring-separator ${panelCls}`}>
            {panel(() => setOpen(false))}
          </div>,
          document.body,
        )}
    </div>
  )
}

export type Opt<T extends string> = { id: T; label: string; description?: string }

function OptionBody({ label, description }: { label: ReactNode; description?: string | undefined }) {
  return (
    <div className="flex min-w-0 flex-col text-left">
      <span>{label}</span>
      {description !== undefined && <span className="text-xs text-muted">{description}</span>}
    </div>
  )
}

function OptionButton({ selected, pick, title, className = '', children }: { selected: boolean; pick: () => void; title?: string; className?: string; children: ReactNode }) {
  return (
    <button type="button" role="option" aria-selected={selected} title={title} onClick={pick} className={`flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-sm hover:bg-default ${className}`}>
      <div className="min-w-0 flex-1">{children}</div>
      {selected && <Check className="size-4 shrink-0 text-accent" aria-hidden />}
    </button>
  )
}

/** 下拉单选：按钮 + 弹出的选项列表，选项可带说明。 */
export function Pick<T extends string>({
  label,
  value,
  options,
  onChange,
  hint,
  placeholder,
  disabled,
}: {
  label: string
  value: T | null
  options: Opt<T>[]
  onChange: (v: T) => void
  hint?: ReactNode
  placeholder?: string
  disabled?: boolean
}) {
  const current = options.find((o) => o.id === value)
  return (
    <Dropdown
      label={label}
      shown={current === undefined ? null : <OptionBody label={current.label} description={current.description} />}
      {...(placeholder !== undefined && { placeholder })}
      {...(hint !== undefined && { hint })}
      {...(disabled !== undefined && { disabled })}
      panel={(close) => (
        <div className="max-h-72 min-h-0 overflow-y-auto p-1" role="listbox">
          {options.map((o) => (
            <OptionButton
              key={o.id}
              selected={o.id === value}
              pick={() => {
                onChange(o.id)
                close()
              }}
            >
              <OptionBody label={o.label} description={o.description} />
            </OptionButton>
          ))}
        </div>
      )}
    />
  )
}

/** 选 agent 时要知道的。 */
export type PickableAgent = { id: string; name: string; description: string; team: string | null; archived?: boolean }

const ARCHIVED = '已归档'

/** 选 agent 的下拉：一级是顶部的固定项（如「平台」「我」「全部」）、各分组（点开展开，当前值所在的组默认展开）和未分组的 agent；
 * 有搜索词时平铺按名称/描述匹配到的项并标出分组。`keyOf`：每个 agent 对应的值（编号或名字）。
 * `prefix`：名字前的小标记（如负责项目的色点）。 */
export function AgentPicker<T extends string>({
  label,
  value,
  onChange,
  agents,
  keyOf,
  fixed = [],
  prefix,
  hint,
  placeholder = '选择 agent',
  disabled = false,
}: {
  label: string
  value: T | null
  onChange: (v: T) => void
  agents: PickableAgent[]
  keyOf: (a: PickableAgent) => T
  fixed?: Opt<T>[]
  prefix?: (a: PickableAgent) => ReactNode
  hint?: ReactNode
  placeholder?: string
  disabled?: boolean
}) {
  const chosen = agents.find((a) => keyOf(a) === value)
  const fixedChosen = fixed.find((o) => o.id === value)
  const line = (a: PickableAgent, showGroup: boolean, firstLine: boolean) => (
    <div className="min-w-0">
      <div className="flex min-w-0 items-center gap-2">
        {prefix?.(a)}
        <span className="truncate font-medium">{a.name}</span>
        {showGroup && a.team !== null && <span className="shrink-0 text-xs text-muted">{a.team}</span>}
        {a.archived === true && <span className="shrink-0 text-xs text-muted">{ARCHIVED}</span>}
      </div>
      {firstLine && a.description !== '' && <div className="truncate text-xs text-muted">{a.description.split('\n')[0]}</div>}
    </div>
  )
  const shown = fixedChosen !== undefined ? <OptionBody label={fixedChosen.label} description={fixedChosen.description} /> : chosen !== undefined ? line(chosen, true, false) : null
  return (
    <Dropdown
      label={label}
      shown={shown}
      placeholder={placeholder}
      disabled={disabled}
      {...(hint !== undefined && { hint })}
      panelCls="w-[min(28rem,90vw)]"
      panel={(close) => <AgentPanel agents={agents} keyOf={keyOf} value={value} fixed={fixed} line={line} label={label} current={chosen === undefined ? null : folderOf(chosen)} pick={(v) => (onChange(v), close())} />}
    />
  )
}

const folderOf = (a: PickableAgent) => (a.archived === true ? ARCHIVED : a.team)

function AgentPanel<T extends string>({
  agents,
  keyOf,
  value,
  fixed,
  line,
  label,
  current,
  pick,
}: {
  agents: PickableAgent[]
  keyOf: (a: PickableAgent) => T
  value: T | null
  fixed: Opt<T>[]
  line: (a: PickableAgent, showGroup: boolean, firstLine: boolean) => ReactNode
  label: string
  current: string | null
  pick: (v: T) => void
}) {
  const [query, setQuery] = useState('')
  // 点过的组；当前值所在的组默认展开，点它是收起
  const [toggled, setToggled] = useState<Set<string>>(new Set())
  const isOpen = (name: string) => toggled.has(name) !== (current === name)
  const item = (a: PickableAgent, showGroup: boolean, className = '') => (
    <OptionButton key={a.id} selected={keyOf(a) === value} pick={() => pick(keyOf(a))} title={a.description} className={`items-start text-left ${className}`}>
      {line(a, showGroup, true)}
    </OptionButton>
  )
  const fixedItems = (os: Opt<T>[]) =>
    os.map((o) => (
      <OptionButton key={o.id} selected={o.id === value} pick={() => pick(o.id)}>
        <OptionBody label={o.label} description={o.description} />
      </OptionButton>
    ))
  const live = agents.filter((a) => a.archived !== true)
  const archived = agents.filter((a) => a.archived === true)
  const groups = [...new Set(live.flatMap((a) => (a.team === null ? [] : [a.team])))].sort()
  const folder = (name: string, members: PickableAgent[]) => {
    const on = isOpen(name)
    return [
      <button
        key={`g:${name}`}
        type="button"
        aria-expanded={on}
        onClick={() => setToggled((s) => new Set(s.has(name) ? [...s].filter((x) => x !== name) : [...s, name]))}
        className="flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-sm hover:bg-default"
      >
        {name === ARCHIVED ? <Archive className="size-4 shrink-0 text-muted" aria-hidden /> : <Folder className="size-4 shrink-0 text-muted" aria-hidden />}
        <span className="flex-1 truncate">{name}</span>
        <span className="text-xs text-muted">{members.length}</span>
        {on ? <ChevronDown className="size-4 text-muted" aria-hidden /> : <ChevronRight className="size-4 text-muted" aria-hidden />}
      </button>,
      ...(on ? members.map((a) => item(a, false, 'pl-8')) : []),
    ]
  }
  const q = query.trim().toLowerCase()
  let body: ReactNode[]
  if (q !== '') {
    const found = [
      ...fixedItems(fixed.filter((o) => o.label.toLowerCase().includes(q))),
      ...agents.filter((a) => a.name.toLowerCase().includes(q) || a.description.toLowerCase().includes(q)).map((a) => item(a, true)),
    ]
    body = found.length === 0 ? [<div key="none" className="px-3 py-4 text-center text-sm text-muted">没有匹配的项</div>] : found
  } else {
    body = [
      ...fixedItems(fixed),
      ...groups.flatMap((g) => folder(g, live.filter((a) => a.team === g))),
      ...live.filter((a) => a.team === null).map((a) => item(a, false)),
      ...(archived.length > 0 ? folder(ARCHIVED, archived) : []),
    ]
  }
  return (
    <>
      <div className="p-2">
        <SearchBox label={`搜索 ${label}`} value={query} placeholder="搜索名称或描述" onChange={setQuery} autoFocus />
      </div>
      <div className="max-h-96 min-h-0 overflow-y-auto p-1" role="listbox">
        {body}
      </div>
    </>
  )
}
