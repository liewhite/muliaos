import { type KeyboardEvent, type PointerEvent, useEffect, useRef, useState } from 'react'
import * as api from './api/client'

// Chrome、Firefox 录 webm 或 ogg，iOS 只有 mp4
const KINDS = ['audio/webm;codecs=opus', 'audio/webm', 'audio/ogg;codecs=opus', 'audio/mp4']
/** 到这么久自动停下并转写 */
const LONGEST = 5 * 60_000
/** 更短的当作误触 */
const SHORTEST = 500

type Phase =
  | { kind: 'idle' }
  /** 等麦克风授权 */
  | { kind: 'asking' }
  | { kind: 'recording'; since: number; outside: boolean }
  | { kind: 'transcribing' }

/** 一次按住。松手时 `end`，还没开始录就松手则什么也不录。 */
type Take = { end: (keep: boolean) => void }

let asked: Promise<boolean> | undefined

/** 服务端配置了没有，不会变，问到一次就记住。 */
function available(): Promise<boolean> {
  asked ??= api.voice().then(
    (v) => v.available,
    () => {
      asked = undefined
      return false
    },
  )
  return asked
}

/** 按住说话，松手转成文字交给 `onText`；移出按钮再松手是取消。服务端没配置或浏览器录不了就不显示。 */
export function Voice({ onText }: { onText: (text: string) => void }) {
  const [shown, show] = useState(false)
  const [phase, setPhase] = useState<Phase>({ kind: 'idle' })
  const [error, setError] = useState<string | null>(null)
  const take = useRef<Take | null>(null)
  const heard = useRef(onText)
  heard.current = onText

  useEffect(() => {
    let gone = false
    // 不是 HTTPS 也不是本机时浏览器不给 mediaDevices
    if (typeof MediaRecorder !== 'undefined' && navigator.mediaDevices !== undefined) void available().then((yes) => !gone && show(yes))
    return () => {
      gone = true
      take.current?.end(false)
    }
  }, [])

  const transcribe = async (audio: Blob) => {
    setPhase({ kind: 'transcribing' })
    try {
      const { text } = await api.transcribe(audio)
      if (text === '') setError('没有听到说话内容')
      else heard.current(text)
    } catch (e) {
      setError(`语音转文字失败：${api.reason(e)}`)
    } finally {
      setPhase({ kind: 'idle' })
    }
  }
  const press = async () => {
    if (phase.kind !== 'idle' || take.current !== null) return
    let released = false
    const mine: Take = {
      end: () => {
        released = true
        take.current = null
        setPhase({ kind: 'idle' })
      },
    }
    take.current = mine
    setError(null)
    setPhase({ kind: 'asking' })
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true })
      if (released) {
        release(stream)
        return
      }
      mine.end = record(stream, (audio) => {
        if (take.current === mine) take.current = null
        if (audio === null) setPhase({ kind: 'idle' })
        else void transcribe(audio)
      })
      setPhase({ kind: 'recording', since: Date.now(), outside: false })
    } catch (e) {
      if (take.current === mine) mine.end(false)
      setError(`无法使用麦克风：${e instanceof Error ? e.message : String(e)}`)
    }
  }
  const end = (keep: boolean) => take.current?.end(keep)

  if (!shown) return null
  const recording = phase.kind === 'recording'
  const label = recording
    ? phase.outside
      ? '松手取消'
      : '松手转成文字，移出按钮取消'
    : phase.kind === 'transcribing'
      ? '正在转成文字'
      : '按住说话'
  const isKey = (e: KeyboardEvent) => e.key === ' ' || e.key === 'Enter'
  return (
    <div className="relative flex shrink-0 items-center">
      <button
        type="button"
        aria-label={label}
        title={label}
        disabled={phase.kind === 'transcribing'}
        // 长按时不滚动、不选字、不弹菜单
        className={`inline-flex h-10 min-w-10 shrink-0 touch-none items-center justify-center gap-1.5 rounded-xl px-2.5 text-sm transition-colors select-none [-webkit-touch-callout:none] disabled:opacity-50 ${recording ? (phase.outside ? 'bg-default text-muted' : 'bg-danger text-danger-foreground') : 'text-foreground hover:bg-default'}`}
        onContextMenu={(e) => e.preventDefault()}
        onPointerDown={(e) => {
          if (e.button !== 0) return
          // 移出去以后松手也还能收到
          e.currentTarget.setPointerCapture(e.pointerId)
          void press()
        }}
        onPointerMove={(e) => {
          const outside = !inside(e)
          setPhase((was) => (was.kind === 'recording' && was.outside !== outside ? { ...was, outside } : was))
        }}
        onPointerUp={(e) => end(inside(e))}
        // 弹出授权窗口之类的，收不到松手了
        onLostPointerCapture={() => end(false)}
        onKeyDown={(e) => {
          if (!isKey(e)) return
          e.preventDefault()
          if (!e.repeat) void press()
        }}
        onKeyUp={(e) => {
          if (!isKey(e)) return
          e.preventDefault()
          end(true)
        }}
        onBlur={() => end(false)}
      >
        <Microphone />
        {recording && <Clock since={phase.since} />}
      </button>
      {/* 录音时的说明、出错的原因：浮在按钮上方，不挤输入框 */}
      <span
        role="status"
        className={`absolute bottom-full left-0 mb-2 w-max max-w-[70vw] rounded-lg bg-overlay px-2 py-1 text-xs break-words shadow ring-1 ring-separator empty:hidden ${error === null ? 'text-muted' : 'text-danger'}`}
      >
        {error ?? (phase.kind === 'idle' ? '' : phase.kind === 'asking' ? '等待麦克风…' : label)}
      </span>
    </div>
  )
}

function inside(e: PointerEvent): boolean {
  const { left, right, top, bottom } = e.currentTarget.getBoundingClientRect()
  return e.clientX >= left && e.clientX <= right && e.clientY >= top && e.clientY <= bottom
}

/** 开始录，返回怎么停。停下后交出录音；不要的、太短的是 null。 */
function record(stream: MediaStream, done: (audio: Blob | null) => void): (keep: boolean) => void {
  const kind = KINDS.find((k) => MediaRecorder.isTypeSupported(k))
  const recorder = new MediaRecorder(stream, kind === undefined ? {} : { mimeType: kind })
  const began = Date.now()
  const pieces: Blob[] = []
  let wanted = true
  const stop = (keep: boolean) => {
    // 松手之后还会来「收不到指针了」，只有第一次算
    if (recorder.state === 'inactive') return
    wanted = keep && Date.now() - began >= SHORTEST
    recorder.stop()
  }
  const timer = setTimeout(() => stop(true), LONGEST)
  recorder.ondataavailable = ({ data }) => pieces.push(data)
  recorder.onstop = () => {
    clearTimeout(timer)
    release(stream)
    const audio = new Blob(pieces, { type: recorder.mimeType })
    done(wanted && audio.size > 0 ? audio : null)
  }
  recorder.start()
  return stop
}

const release = (stream: MediaStream) => stream.getTracks().forEach((track) => track.stop())

function Clock({ since }: { since: number }) {
  const [now, tick] = useState(Date.now)
  useEffect(() => {
    const timer = setInterval(() => tick(Date.now()), 500)
    return () => clearInterval(timer)
  }, [])
  const seconds = Math.max(0, Math.floor((now - since) / 1000))
  return (
    <span className="tabular-nums">
      {Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}
    </span>
  )
}

function Microphone() {
  return (
    <svg aria-hidden viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" className="size-4">
      <rect x="9" y="2" width="6" height="12" rx="3" />
      <path d="M5 11a7 7 0 0 0 14 0M12 18v4" />
    </svg>
  )
}
