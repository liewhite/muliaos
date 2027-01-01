import { type FormEvent, type KeyboardEvent, type ReactNode, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { reason, upload } from './api/client'
import type { File as Stored, Say } from './api/types'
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

export function Alert({ children }: { children: ReactNode }) {
  return (
    <div role="alert" className="alert alert--danger">
      <div className="alert__content min-w-0 whitespace-pre-wrap break-words">{children}</div>
    </div>
  )
}

export function Spinner() {
  return <span role="status" aria-label="进行中" className="inline-block size-3.5 shrink-0 animate-spin rounded-full border-2 border-current border-t-transparent opacity-70" />
}

export function Link({ to, className, current = false, children }: { to: Route; className: string; current?: boolean; children: ReactNode }) {
  const follow = (e: React.MouseEvent) => {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return
    e.preventDefault()
    go(to)
  }
  return (
    <a href={url(to)} onClick={follow} aria-current={current ? 'page' : undefined} className={className}>
      {children}
    </a>
  )
}

export function Avatar({ name }: { name: string }) {
  return (
    <span aria-hidden className="flex size-9 shrink-0 items-center justify-center rounded-full bg-accent/10 font-medium text-accent">
      {[...name][0] ?? '?'}
    </span>
  )
}

export function Field({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <label className="flex flex-col gap-1 text-sm">
      <span className="font-medium">{label}</span>
      {children}
      {hint !== undefined && <span className="text-xs text-muted">{hint}</span>}
    </label>
  )
}

export function Select<T extends string>({ value, options, onChange }: { value: T; options: [T, string][]; onChange: (value: T) => void }) {
  return (
    <select value={value} onChange={(e) => onChange(e.target.value as T)} className="input input--primary w-full">
      {options.map(([value, label]) => (
        <option key={value} value={value}>
          {label}
        </option>
      ))}
    </select>
  )
}

/** 左边列表、右边内容；窄屏只显示一个。`open`：右边开着东西。 */
export function Panes({ label, list, open, children }: { label: string; list: ReactNode; open: boolean; children: ReactNode }) {
  return (
    <div className="flex min-h-0 flex-1">
      <nav aria-label={label} className={`w-full flex-col md:flex md:w-80 md:shrink-0 md:border-r md:border-separator ${open ? 'hidden' : 'flex'}`}>
        {list}
      </nav>
      <main className={`min-w-0 flex-1 ${open ? '' : 'hidden md:block'}`}>{children}</main>
    </div>
  )
}

export function Nothing({ children }: { children: ReactNode }) {
  return <div className="flex h-full items-center justify-center gap-2 p-4 text-sm text-muted">{children}</div>
}

/** 还没取到，或取不到。 */
export function Missing({ error }: { error: string | null }) {
  return <Nothing>{error ?? <Spinner />}</Nothing>
}

const DAY = 86_400_000

export function time(at: number): string {
  const date = new Date(at)
  const clock = date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
  if (date.toDateString() === new Date().toDateString()) return clock
  return Date.now() - at < 300 * DAY ? `${date.getMonth() + 1}/${date.getDate()} ${clock}` : date.toLocaleDateString('zh-CN')
}

/** 写消息。`attach`：可以粘贴、拖入或选附件。发成功了才清空。`children`：按钮左边放什么。 */
export function Composer({ submit, attach = true, hint = '发消息…', children }: { submit: (say: Say) => Promise<unknown>; attach?: boolean; hint?: string; children?: ReactNode }) {
  const [text, setText] = useState('')
  const [files, setFiles] = useState<Stored[]>([])
  const { busy, error, run } = useAction()
  const picker = useRef<HTMLInputElement>(null)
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

  const empty = text.trim() === '' && files.length === 0
  const send = (e?: FormEvent) => {
    e?.preventDefault()
    if (empty) return
    void run(async () => {
      await submit({ text, files: files.map(({ hash, name }) => ({ hash, name })) })
      setText('')
      setFiles([])
    })
  }
  const add = (all: FileList | null) => {
    const picked = attach ? [...(all ?? [])] : []
    if (picked.length === 0) return
    void run(async () => {
      for (const file of picked) {
        const stored = await upload(file)
        setFiles((had) => [...had, stored])
      }
    })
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
    <form
      onSubmit={send}
      onDragOver={(e) => e.preventDefault()}
      onDrop={(e) => {
        e.preventDefault()
        add(e.dataTransfer.files)
      }}
      className="flex flex-col gap-2"
    >
      {error !== null && <Alert>{error}</Alert>}
      {files.length > 0 && (
        <ul className="flex flex-wrap gap-2">
          {files.map((file, i) => (
            <li key={i} className="flex max-w-full items-center gap-1 rounded-lg border border-separator px-2 py-1 text-xs">
              <span className="truncate">{file.name}</span>
              <button type="button" aria-label={`去掉 ${file.name}`} disabled={busy} onClick={() => setFiles(files.filter((_, j) => j !== i))}>
                ✕
              </button>
            </li>
          ))}
        </ul>
      )}
      <textarea
        ref={area}
        rows={1}
        value={text}
        readOnly={busy}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={key}
        onPaste={(e) => {
          if (!attach || e.clipboardData.files.length === 0) return
          e.preventDefault()
          add(e.clipboardData.files)
        }}
        aria-label="消息"
        placeholder={hint}
        className="textarea textarea--primary w-full resize-none"
      />
      <div className="flex items-center justify-end gap-2">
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
        {attach && (
          <button type="button" disabled={busy} onClick={() => picker.current?.click()} className="button button--ghost button--sm mr-auto">
            {busy ? <Spinner /> : '附件'}
          </button>
        )}
        <Voice onText={(said) => setText((was) => (was === '' ? said : `${was} ${said}`))} />
        {children}
        <button type="submit" disabled={busy || empty} className="button button--primary button--sm">
          发送
        </button>
      </div>
    </form>
  )
}
