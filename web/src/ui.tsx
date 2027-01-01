import { type FormEvent, type KeyboardEvent, type ReactNode, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { reason } from './api/client'
import { go, type Route, url } from './route'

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

export function Link({ to, className, children }: { to: Route; className: string; children: ReactNode }) {
  const follow = (e: React.MouseEvent) => {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return
    e.preventDefault()
    go(to)
  }
  return (
    <a href={url(to)} onClick={follow} className={className}>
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

const DAY = 86_400_000

export function time(at: number): string {
  const date = new Date(at)
  const clock = date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
  if (date.toDateString() === new Date().toDateString()) return clock
  return Date.now() - at < 300 * DAY ? `${date.getMonth() + 1}/${date.getDate()} ${clock}` : date.toLocaleDateString('zh-CN')
}

/** 写消息。发成功了才清空。`children`：按钮左边放什么。 */
export function Composer({ submit, disabled = false, children }: { submit: (text: string) => Promise<unknown>; disabled?: boolean; children?: ReactNode }) {
  const [text, setText] = useState('')
  const { busy, error, run } = useAction()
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
    if (disabled || text.trim() === '') return
    void run(async () => {
      await submit(text)
      setText('')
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
    <form onSubmit={send} className="flex flex-col gap-2">
      {error !== null && <Alert>{error}</Alert>}
      <textarea
        ref={area}
        rows={1}
        value={text}
        readOnly={busy}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={key}
        aria-label="消息"
        placeholder="发消息…"
        className="textarea textarea--primary w-full resize-none"
      />
      <div className="flex items-center justify-end gap-2">
        {children}
        <button type="submit" disabled={busy || disabled || text.trim() === ''} className="button button--primary button--sm">
          发送
        </button>
      </div>
    </form>
  )
}
