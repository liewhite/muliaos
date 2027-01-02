import { ChevronDown, CircleAlert, type LucideIcon, Paperclip, Plus, Quote, Search, SendHorizontal, Square, X } from 'lucide-react'
import { type ClipboardEvent, createContext, type DragEvent, type FormEvent, type KeyboardEvent, type ReactNode, useContext, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { reason, upload } from './api/client'
import type { Agent, File as Stored, Say } from './api/types'
import { withQuotes } from './quote'
import { go, type Route, url } from './route'
import { Voice } from './voice'

/** 一次只做一件；失败了留下原因，直到下一次。 */
export function useAction() {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const run = async (work: () => Promise<unknown>) => {
    if (busy) return
    setBusy(true)
    setError(null)
    try {
      await work()
    } catch (e) {
      setError(reason(e))
    } finally {
      setBusy(false)
    }
  }
  return { busy, error, run }
}

// ---- 按钮、卡片、标签：HeroUI 的类，写法同旧版 ----

export type Variant = 'primary' | 'secondary' | 'tertiary' | 'outline' | 'ghost' | 'danger' | 'danger-soft'
export type Size = 'sm' | 'md' | 'lg'
export type Tone = 'default' | 'accent' | 'success' | 'warning' | 'danger'

export const buttonCls = (variant: Variant = 'primary', size: Size = 'md', iconOnly = false) =>
  `button button--${size} button--${variant}${iconOnly ? ' button--icon-only' : ''}`

/** 代码/日志块的统一样式。 */
export const CODE_BLOCK = 'my-1 max-h-80 overflow-auto whitespace-pre-wrap break-all rounded-lg bg-surface-secondary p-2 font-mono text-xs text-foreground'

/** 只有图标的按钮；给了 `to` 就是站内链接。 */
export function IconBtn({
  Icon,
  label,
  variant = 'ghost',
  size = 'sm',
  iconCls = 'size-5',
  className = '',
  disabled = false,
  to,
  onClick,
}: {
  Icon: LucideIcon
  label: string
  variant?: Variant
  size?: Size
  iconCls?: string
  className?: string
  disabled?: boolean
  to?: Route
  onClick?: () => void
}) {
  const cls = `${buttonCls(variant, size, true)} ${className}`
  const icon = <Icon className={iconCls} aria-hidden />
  if (to !== undefined)
    return (
      <Link to={to} label={label} className={cls}>
        {icon}
      </Link>
    )
  return (
    <button type="button" aria-label={label} title={label} disabled={disabled} onClick={onClick} className={cls}>
      {icon}
    </button>
  )
}

export function Card({ className = '', children }: { className?: string; children: ReactNode }) {
  return <div className={`card card--default ${className}`}>{children}</div>
}

/** 整张可点、打开详情的列表卡片；`active`（右侧正打开的就是它）时加强调色环。 */
export function LinkCard({ to, active = false, className = '', children }: { to: Route; active?: boolean; className?: string; children: ReactNode }) {
  return (
    <Link to={to} current={active} className="block">
      <Card className={`transition-colors hover:bg-surface-hover ${active ? 'ring-2 ring-accent' : ''} ${className}`}>{children}</Card>
    </Link>
  )
}

export function Chip({ tone = 'default', look = 'soft', size = 'sm', className = '', children }: { tone?: Tone; look?: 'soft' | 'secondary'; size?: Size; className?: string; children: ReactNode }) {
  return (
    <span className={`chip chip--${tone} chip--${size} chip--${look} ${className}`}>
      <span className="chip__label">{children}</span>
    </span>
  )
}

/** 行内的一小段代码（编号、cron、引用）：灰底等宽字。 */
export function Code({ className = '', children }: { className?: string; children: ReactNode }) {
  return <code className={`rounded bg-surface-secondary px-1.5 py-0.5 font-mono ${className}`}>{children}</code>
}

/** 卡片网格：按容器宽度自动排列，宽屏一行 3–4 张。 */
export function CardGrid({ children }: { children: ReactNode }) {
  return <div className="grid grid-cols-[repeat(auto-fill,minmax(17rem,1fr))] gap-3">{children}</div>
}

function Indicator({ expanded, className }: { expanded: boolean; className: string }) {
  return (
    <svg className={`disclosure__indicator ${className}`} viewBox="0 0 16 16" fill="none" width="16" height="16" data-expanded={expanded} aria-hidden>
      <path
        d="M2.97 5.47a.75.75 0 0 1 1.06 0L8 9.44l3.97-3.97a.75.75 0 1 1 1.06 1.06l-4.5 4.5a.75.75 0 0 1-1.06 0l-4.5-4.5a.75.75 0 0 1 0-1.06"
        fill="currentColor"
      />
    </svg>
  )
}

/** 可折叠的一块。内容只在展开时挂上。 */
export function Disclosure({
  defaultOpen = false,
  triggerCls,
  bodyCls,
  indicatorCls = 'ml-auto',
  indicatorFirst = false,
  trigger,
  children,
}: {
  defaultOpen?: boolean
  triggerCls: string
  bodyCls: string
  indicatorCls?: string
  indicatorFirst?: boolean
  trigger: ReactNode
  children: ReactNode
}) {
  const [open, setOpen] = useState(defaultOpen)
  const ind = <Indicator expanded={open} className={indicatorCls} />
  return (
    <div className="disclosure">
      <h3 className="disclosure__heading">
        <button type="button" className={`disclosure__trigger ${triggerCls}`} aria-expanded={open} onClick={() => setOpen(!open)}>
          {indicatorFirst ? (
            <>
              {ind}
              {trigger}
            </>
          ) : (
            <>
              {trigger}
              {ind}
            </>
          )}
        </button>
      </h3>
      {open && (
        <div className="disclosure__content" data-expanded="true" style={{ height: 'auto' }}>
          <div className={`disclosure__body ${bodyCls}`}>{children}</div>
        </div>
      )}
    </div>
  )
}

/** 列表里可折叠的一组（一个 agent 的触发器、一个分组的 agent）：组头靠左，强调色竖条 + 加粗大字。 */
export function GroupSection({ name, count, defaultOpen = true, children }: { name: string; count: number; defaultOpen?: boolean; children: ReactNode }) {
  return (
    <Disclosure
      defaultOpen={defaultOpen}
      triggerCls="flex w-full items-center gap-2 border-l-4 border-accent py-1 pl-2 text-base font-semibold"
      bodyCls="pt-2"
      indicatorCls="ms-0"
      indicatorFirst
      trigger={
        <>
          <span className="truncate">{name}</span>
          <Chip>{count}</Chip>
        </>
      }
    >
      {children}
    </Disclosure>
  )
}

/** 可折叠的一张卡片（「新建 xxx」表单、「已结束」的列表）：默认收起，内容展开时才挂上。 */
export function CollapsibleCard({ title, Icon = Plus, children }: { title: string; Icon?: LucideIcon; children: ReactNode }) {
  return (
    <Card>
      <Disclosure
        triggerCls="flex w-full items-center gap-2 px-1 font-medium"
        bodyCls="flex flex-col gap-4 pt-4"
        trigger={
          <>
            <Icon className="size-4" aria-hidden />
            {title}
          </>
        }
      >
        {children}
      </Disclosure>
    </Card>
  )
}

/** 虚线框、默认收起的一块（会话里的工具调用、事件）：标题行整行可点，右边的箭头随展开翻转；内容只在展开时挂上。 */
export function Fold({ title, lead, className = '', defaultOpen = false, children }: { title: ReactNode; lead?: ReactNode; className?: string; defaultOpen?: boolean; children: ReactNode }) {
  const [open, setOpen] = useState(defaultOpen)
  return (
    <div className={`rounded-xl border border-dashed border-separator px-3 py-1.5 text-sm text-muted ${className}`}>
      <div className="flex items-center gap-2">
        {lead}
        <button type="button" className="flex min-w-0 flex-1 items-center gap-2 text-left" aria-expanded={open} onClick={() => setOpen(!open)}>
          {title}
          <ChevronDown className={`size-4 shrink-0 transition-transform ${open ? 'rotate-180' : ''}`} aria-hidden />
        </button>
      </div>
      {open && <div className="pt-1">{children}</div>}
    </div>
  )
}

/** 存在本设备的一个选择（视图、筛选），跨刷新记住。 */
export function useStored<T>(key: string, initial: T): [T, (v: T) => void] {
  const [value, setValue] = useState<T>(() => {
    try {
      const had = localStorage.getItem(key)
      return had === null ? initial : (JSON.parse(had) as T)
    } catch {
      return initial
    }
  })
  return [
    value,
    (v: T) => {
      localStorage.setItem(key, JSON.stringify(v))
      setValue(v)
    },
  ]
}

// ---- 弹窗 ----

/** 居中的弹窗（HeroUI 的 Modal 外观），带右上角关闭按钮。点背景不关：误触会丢掉编辑中的草稿；只用 Esc 或关闭按钮。 */
export function Dialog({ onClose, label, size = 'lg', className = '', children }: { onClose: () => void; label: string; size?: 'xs' | 'sm' | 'md' | 'lg' | 'full'; className?: string; children: ReactNode }) {
  useEffect(() => {
    const escape = (e: globalThis.KeyboardEvent) => e.key === 'Escape' && !e.isComposing && onClose()
    addEventListener('keydown', escape)
    return () => removeEventListener('keydown', escape)
  }, [onClose])
  return (
    <div className="modal__backdrop modal__backdrop--opaque z-40" style={{ '--visual-viewport-height': '100dvh' } as React.CSSProperties}>
      <div className="modal__container" data-placement="auto">
        <section role="dialog" aria-modal="true" aria-label={label} className={`modal__dialog modal__dialog--scroll-inside modal__dialog--${size} pointer-events-auto ${className}`}>
          {children}
          <button type="button" aria-label="关闭" onClick={onClose} className="close-button close-button--default modal__close-trigger">
            <X className="size-4" aria-hidden />
          </button>
        </section>
      </div>
    </div>
  )
}

export const DialogHeader = ({ className = '', children }: { className?: string; children: ReactNode }) => <div className={`modal__header ${className}`}>{children}</div>
export const DialogHeading = ({ className = '', children }: { className?: string; children: ReactNode }) => <h2 className={`modal__heading ${className}`}>{children}</h2>
export const DialogBody = ({ className = '', children }: { className?: string; children: ReactNode }) => <div className={`modal__body modal__body--scroll-inside ${className}`}>{children}</div>
export const DialogFooter = ({ className = '', children }: { className?: string; children: ReactNode }) => <div className={`modal__footer ${className}`}>{children}</div>

// ---- 状态展示 ----

/** 提示框：图标、标题、说明。 */
export function Notice({ tone, Icon, title, className = '', children }: { tone: Tone; Icon: LucideIcon; title?: ReactNode; className?: string; children?: ReactNode }) {
  return (
    <div role="alert" className={`alert alert--${tone} ${className}`}>
      <div className="alert__indicator">
        <Icon className="size-5" aria-hidden />
      </div>
      <div className="alert__content min-w-0">
        {title !== undefined && <div className="alert__title">{title}</div>}
        {children !== undefined && <div className="alert__description whitespace-pre-wrap break-words">{children}</div>}
      </div>
    </div>
  )
}

/** 出错：红色提示框。 */
export function Alert({ title = '出错了', children }: { title?: string; children: ReactNode }) {
  return (
    <Notice tone="danger" Icon={CircleAlert} title={title}>
      {children}
    </Notice>
  )
}

export function Spinner({ size = 'sm', accent = false }: { size?: 'sm' | 'md' | 'lg'; accent?: boolean }) {
  return (
    <span className={`spinner spinner--${size} ${accent ? 'spinner--accent' : 'spinner--current'}`} role="status" aria-label="加载中">
      <svg className="size-full" viewBox="0 0 24 24" fill="none">
        <circle cx="12" cy="12" r="10" stroke="currentColor" strokeWidth="3" opacity="0.25" />
        <path d="M22 12a10 10 0 0 1-10 10" stroke="currentColor" strokeWidth="3" strokeLinecap="round" />
      </svg>
    </span>
  )
}

export function EmptyHint({ children }: { children: ReactNode }) {
  return <p className="py-10 text-center text-sm text-muted">{children}</p>
}

export function CenteredSpinner() {
  return (
    <div className="flex justify-center py-10">
      <Spinner size="md" />
    </div>
  )
}

export function Link({
  to,
  className,
  current = false,
  label,
  onClick,
  children,
}: {
  to: Route
  className: string
  current?: boolean
  label?: string
  onClick?: () => void
  children: ReactNode
}) {
  const follow = (e: React.MouseEvent) => {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return
    e.preventDefault()
    onClick?.()
    go(to)
  }
  return (
    <a href={url(to)} onClick={follow} aria-current={current ? 'page' : undefined} aria-label={label} title={label} className={className}>
      {children}
    </a>
  )
}

// ---- agent 头像与配色 ----

/** 全站的 agent 列表（按创建顺序），头像和负责项目的颜色按它取。 */
export const AgentsContext = createContext<Agent[]>([])

/** 相邻两个 agent 的色相间隔：黄金角，每加一个 agent 都落在已有色相间较大的空隙里。 */
const GOLDEN_ANGLE = 137.508

/** 色相（0–360）：按 agent 在列表里的位置依次取黄金角；不在列表里（已删除）时为 null（不着色）。 */
export function hueOf(agents: Agent[], who: string): number | null {
  const rank = agents.findIndex((a) => a.id === who || a.name === who)
  return rank < 0 ? null : Math.round((rank * GOLDEN_ANGLE) % 360)
}

/** 配合 owner-color 类（styles.css）得到 --owner-fg / --owner-bg。 */
export function ownerStyle(hue: number | null): React.CSSProperties | undefined {
  return hue === null ? undefined : ({ '--owner-hue': hue } as React.CSSProperties)
}

export function useHue(who: string): number | null {
  return hueOf(useContext(AgentsContext), who)
}

/** 名字的第一个字（按码点取，emoji 不被截半；拉丁字母转大写）。 */
export const initial = (name: string) => ([...name][0] ?? '?').toUpperCase()

/** agent 头像：名字首字，底色是这个 agent 的颜色。`who`：agent 的编号或名字。 */
export function Avatar({ name, who = name, className = 'size-9' }: { name: string; who?: string; className?: string }) {
  const hue = useHue(who)
  return (
    <span
      aria-hidden
      style={ownerStyle(hue)}
      className={`owner-color relative inline-flex shrink-0 items-center justify-center overflow-hidden rounded-full bg-(--owner-bg) font-semibold text-(--owner-fg) select-none ${className}`}
    >
      {initial(name)}
    </span>
  )
}

// ---- 表单 ----

/** 表单字段。表单都放在卡片或底部栏（surface 背景）上，统一用 secondary 变体。 */
export function Field({ label, hint, children }: { label: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <label className="flex w-full flex-col gap-1">
      <span className="label">{label}</span>
      {children}
      {hint !== undefined && <span className="description">{hint}</span>}
    </label>
  )
}

export const INPUT = 'input input--secondary input--full-width'
export const TEXTAREA = 'textarea textarea--secondary textarea--full-width'

/** 搜索框：左边放大镜，没有可见标签（`label` 是读屏名称）。 */
export function SearchBox({ label, value, placeholder, onChange, autoFocus = false }: { label: string; value: string; placeholder: string; onChange: (v: string) => void; autoFocus?: boolean }) {
  return (
    <div className="relative">
      <Search className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted" aria-hidden />
      <input type="search" aria-label={label} placeholder={placeholder} value={value} autoFocus={autoFocus} onChange={(e) => onChange(e.target.value)} className={`${INPUT} pl-9`} />
    </div>
  )
}

export function Select<T extends string>({ value, options, onChange, label }: { value: T; options: [T, string][]; onChange: (value: T) => void; label?: string }) {
  return (
    <div className="relative">
      <select value={value} aria-label={label} onChange={(e) => onChange(e.target.value as T)} className={`${INPUT} appearance-none pr-9`}>
        {options.map(([value, label]) => (
          <option key={value} value={value}>
            {label}
          </option>
        ))}
      </select>
      <ChevronDown className="pointer-events-none absolute top-1/2 right-3 size-4 -translate-y-1/2 text-muted" aria-hidden />
    </div>
  )
}

/** 单选切换（列表筛选等）。 */
export function Segmented<T extends string>({ label, value, options, onChange }: { label: string; value: T; options: [T, ReactNode][]; onChange: (v: T) => void }) {
  return (
    <div className="toggle-button-group toggle-button-group--horizontal" role="radiogroup" aria-label={label}>
      {options.map(([id, text]) => (
        <button
          key={id}
          type="button"
          role="radio"
          aria-checked={value === id}
          data-selected={value === id}
          onClick={() => onChange(id)}
          className="toggle-button toggle-button--default toggle-button--sm"
        >
          {text}
        </button>
      ))}
    </div>
  )
}

/** 标签页（HeroUI Tabs 的 secondary 外观）。只画标签栏；面板由调用方按选中值显示。 */
export function Tabs<T extends string>({ label, value, tabs, onChange }: { label: string; value: T; tabs: [T, ReactNode][]; onChange: (v: T) => void }) {
  return (
    <div className="tabs tabs--secondary" data-orientation="horizontal">
      <div className="tabs__list-container overflow-x-auto">
        <div className="tabs__list" role="tablist" aria-label={label} data-orientation="horizontal">
          {tabs.map(([id, text]) => (
            <div
              key={id}
              role="tab"
              tabIndex={value === id ? 0 : -1}
              aria-selected={value === id}
              data-selected={value === id}
              onClick={() => onChange(id)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault()
                  onChange(id)
                }
              }}
              className="tabs__tab whitespace-nowrap"
            >
              {text}
              {value === id && <div className="tabs__indicator" />}
            </div>
          ))}
        </div>
      </div>
    </div>
  )
}

/** 开关。`label` 描述它控制什么（读屏名称），状态由开关本身表达。 */
export function Switch({ label, checked, onChange, disabled = false, showLabel = false }: { label: string; checked: boolean; onChange: (on: boolean) => void; disabled?: boolean; showLabel?: boolean }) {
  return (
    <div className="switch switch--sm" data-selected={checked}>
      <label className="switch__content">
        <input type="checkbox" role="switch" className="sr-only" checked={checked} disabled={disabled} onChange={(e) => onChange(e.target.checked)} />
        <span className="switch__control" data-selected={checked}>
          <span className="switch__thumb" data-selected={checked} />
        </span>
        <span className={showLabel ? 'label text-sm' : 'label sr-only'}>{label}</span>
      </label>
    </div>
  )
}

/** 左边列表、右边内容：宽屏左列表右详情；窄屏只显示其一，打开详情时列表隐藏。`listWidth`：宽屏时列表的宽度。 */
export function Panes({ label, list, open, empty, listWidth = 'xl:w-96', children }: { label: string; list: ReactNode; open: boolean; empty?: string; listWidth?: string; children?: ReactNode }) {
  return (
    <div className="flex h-full">
      <nav aria-label={label} className={`h-full min-w-0 flex-col xl:flex ${listWidth} xl:flex-none xl:border-r xl:border-separator ${open ? 'hidden' : 'flex flex-1'}`}>
        {list}
      </nav>
      {open ? <div className="h-full min-w-0 flex-1">{children}</div> : <div className="hidden flex-1 items-center justify-center text-sm text-muted xl:flex">{empty}</div>}
    </div>
  )
}

/** 还没取到，或取不到。 */
export function Missing({ error }: { error: string | null }) {
  return error === null ? <CenteredSpinner /> : <div className="p-4"><Alert title="加载失败">{error}</Alert></div>
}

const DAY = 86_400_000

export function time(at: number): string {
  const date = new Date(at)
  const clock = date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
  if (date.toDateString() === new Date().toDateString()) return clock
  return Date.now() - at < 300 * DAY ? `${date.getMonth() + 1}/${date.getDate()} ${clock}` : date.toLocaleDateString('zh-CN')
}

/** 一天内的写成「刚刚」「5 分钟前」「3 小时前」，更早的写月日时分。 */
export function relative(at: number): string {
  const diff = (Date.now() - at) / 1000
  if (diff < 60) return '刚刚'
  if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`
  if (diff < 86400) return `${Math.floor(diff / 3600)} 小时前`
  return new Date(at).toLocaleString('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' })
}

/** 正文加附件的草稿。附件选好、粘贴或拖进来就传，传好的留着等发出；`send` 成功了才清空。
 * 引用（会话里选中的文字）发出时以 `> …` 接在正文前面。 */
export function useDraft() {
  const [text, setText] = useState('')
  const [files, setFiles] = useState<Stored[]>([])
  const [quotes, setQuotes] = useState<string[]>([])
  const { busy, error, run } = useAction()
  const add = (all: FileList | null) => {
    const picked = [...(all ?? [])]
    if (picked.length === 0) return
    void run(async () => {
      for (const file of picked) {
        const stored = await upload(file)
        setFiles((had) => [...had, stored])
      }
    })
  }
  const clear = () => {
    setText('')
    setFiles([])
    setQuotes([])
  }
  const say = (): Say => ({ text: withQuotes(quotes, text), files: files.map(({ hash, name }) => ({ hash, name })) })
  return {
    text,
    setText,
    files,
    add,
    remove: (i: number) => setFiles(files.filter((_, j) => j !== i)),
    quotes,
    quote: (q: string) => setQuotes((had) => [...had, q]),
    unquote: (i: number) => setQuotes(quotes.filter((_, j) => j !== i)),
    busy,
    error,
    run,
    clear,
    say,
    empty: text.trim() === '' && files.length === 0 && quotes.length === 0,
    /** 交出去，成功了清空 */
    send: (submit: (say: Say) => Promise<unknown>) =>
      void run(async () => {
        await submit(say())
        clear()
      }),
    /** 粘贴进来的文件当附件，文字照常粘贴 */
    paste: (e: ClipboardEvent<HTMLElement>) => {
      if (e.clipboardData.files.length === 0) return
      e.preventDefault()
      add(e.clipboardData.files)
    },
    /** 放在接拖入文件的元素上 */
    dropZone: {
      onDragOver: (e: DragEvent) => e.preventDefault(),
      onDrop: (e: DragEvent) => {
        e.preventDefault()
        add(e.dataTransfer.files)
      },
    },
  }
}

export type Draft = ReturnType<typeof useDraft>

/** 写正文的框，下面是传好的附件、出错原因和一排按钮（附件按钮在最前，`children` 接在后面）。⌘↩ 提交，`verb` 是提交叫什么；
 * 提示只在有键盘的设备上显示。 */
export function DraftBox({ draft, label, rows, verb, autoFocus = false, submit, children }: { draft: Draft; label: string; rows: number; verb?: string; autoFocus?: boolean; submit?: () => void; children?: ReactNode }) {
  const keyboard = matchMedia('(pointer: fine)').matches
  return (
    <div className="flex flex-col gap-2" {...draft.dropZone}>
      <Field label={label}>
        <textarea
          rows={rows}
          autoFocus={autoFocus}
          value={draft.text}
          readOnly={draft.busy}
          onChange={(e) => draft.setText(e.target.value)}
          onKeyDown={(e) => {
            if (submit !== undefined && e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.nativeEvent.isComposing) {
              e.preventDefault()
              submit()
            }
          }}
          onPaste={draft.paste}
          placeholder={submit !== undefined && verb !== undefined && keyboard ? `⌘↩ ${verb}` : undefined}
          className={TEXTAREA}
        />
      </Field>
      <Pending files={draft.files} busy={draft.busy} remove={draft.remove} />
      {draft.error !== null && <Alert>{draft.error}</Alert>}
      <div className="flex items-center gap-2">
        <AttachButton add={draft.add} busy={draft.busy} />
        {children}
      </div>
    </div>
  )
}

/** 添加附件的按钮（带隐藏的文件选择框）。 */
export function AttachButton({ add, busy }: { add: (files: FileList | null) => void; busy: boolean }) {
  const picker = useRef<HTMLInputElement>(null)
  return (
    <>
      <input
        ref={picker}
        type="file"
        multiple
        hidden
        onChange={(e) => {
          add(e.target.files)
          e.target.value = ''
        }}
      />
      <button type="button" aria-label="添加附件" title="添加附件" disabled={busy} onClick={() => picker.current?.click()} className={buttonCls('ghost', 'md', true)}>
        {busy ? <Spinner /> : <Paperclip className="size-4" aria-hidden />}
      </button>
    </>
  )
}

/** 传好、还没发出的附件，可以去掉。 */
export function Pending({ files, busy, remove }: { files: Stored[]; busy: boolean; remove: (i: number) => void }) {
  if (files.length === 0) return null
  return (
    <div className="flex flex-wrap gap-1.5">
      {files.map((file, i) => (
        <div key={i} className="flex max-w-full items-center gap-1.5 rounded-lg border border-separator px-2 py-1 text-xs">
          <Paperclip className="size-3.5 shrink-0 text-muted" aria-hidden />
          <span className="truncate">{file.name}</span>
          <button type="button" aria-label={`去掉 ${file.name}`} disabled={busy} onClick={() => remove(i)} className="text-muted hover:text-foreground">
            <X className="size-3.5" aria-hidden />
          </button>
        </div>
      ))}
    </div>
  )
}

/** 引用了、还没发出的文字，可以去掉。 */
function Quotes({ quotes, busy, remove }: { quotes: string[]; busy: boolean; remove: (i: number) => void }) {
  if (quotes.length === 0) return null
  return (
    <div className="flex flex-col gap-1.5">
      {quotes.map((quote, i) => (
        <div key={i} className="flex items-start gap-2 rounded-lg border-l-2 border-accent bg-default px-2 py-1 text-xs">
          <Quote className="mt-0.5 size-3.5 shrink-0 text-muted" aria-hidden />
          <span className="line-clamp-3 min-w-0 flex-1 whitespace-pre-wrap text-muted">{quote}</span>
          <button type="button" aria-label="去掉这段引用" disabled={busy} onClick={() => remove(i)} className="text-muted hover:text-foreground">
            <X className="size-3.5" aria-hidden />
          </button>
        </div>
      ))}
    </div>
  )
}

/** 写消息：附件按钮、按住说话、输入框、停止、发送排成一行。可以粘贴、拖入或选附件，上方是引用的文字。发成功了才清空。
 * 草稿由调用方持有（会话页要往里放引用）。`stop`：给了就显示停止按钮（会话在忙时）。 */
export function Composer({ draft, submit, hint = '回复…', stop, stopping = false }: { draft: Draft; submit: (say: Say) => Promise<unknown>; hint?: string; stop?: (() => void) | undefined; stopping?: boolean }) {
  const { text, setText, files, busy, error } = draft
  const area = useRef<HTMLTextAreaElement>(null)

  // 跟着内容长高，到头了就在里面滚
  useLayoutEffect(() => {
    const el = area.current
    if (el === null) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(el.scrollHeight + 2, window.innerHeight * 0.4)}px`
  }, [text])

  // 手机上一进来就弹出键盘很烦
  useEffect(() => {
    if (matchMedia('(pointer: fine)').matches) area.current?.focus()
  }, [])

  const send = (e?: FormEvent) => {
    e?.preventDefault()
    if (!draft.empty) draft.send(submit)
  }
  const key = (e: KeyboardEvent) => {
    // 输入法选词的回车不算；手机上回车是换行
    const typing = e.nativeEvent.isComposing || e.keyCode === 229
    if (e.key === 'Enter' && !e.shiftKey && !typing && matchMedia('(pointer: fine)').matches) {
      e.preventDefault()
      send()
    }
  }
  return (
    <form onSubmit={send} {...draft.dropZone} className="flex flex-col gap-2">
      {error !== null && <Alert>{error}</Alert>}
      <Quotes quotes={draft.quotes} busy={busy} remove={draft.unquote} />
      <Pending files={files} busy={busy} remove={draft.remove} />
      <div className="flex items-end gap-2">
        <AttachButton add={draft.add} busy={busy} />
        <Voice onText={(said) => setText((was) => (was.trim() === '' ? said : `${was.trimEnd()} ${said}`))} />
        <textarea
          ref={area}
          rows={1}
          value={text}
          readOnly={busy}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={key}
          onPaste={draft.paste}
          aria-label="消息"
          placeholder={hint}
          className="textarea textarea--secondary flex-1 resize-none"
        />
        {stop !== undefined && (
          <button type="button" aria-label="停止" title="停止" disabled={stopping} onClick={stop} className={buttonCls('danger-soft', 'md', true)}>
            <Square className="size-4" aria-hidden />
          </button>
        )}
        <button type="submit" aria-label="发送" title="发送" disabled={busy || draft.empty} className={buttonCls('primary', 'md', true)}>
          <SendHorizontal className="size-4" aria-hidden />
        </button>
      </div>
    </form>
  )
}
