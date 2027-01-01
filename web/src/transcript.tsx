import { memo, type ReactNode } from 'react'
import type { CallProgress, Item, Piece, Running } from './api/types'
import type { Now } from './conversation'
import { Markdown } from './markdown'
import { AskCard } from './card'
import { Files } from './files'
import { Alert, Link, Spinner, time } from './ui'

const mine = 'max-w-full whitespace-pre-wrap break-words rounded-2xl rounded-br-md bg-accent px-3.5 py-2.5 text-accent-foreground'
const said = 'max-w-[88%] min-w-0 self-start rounded-2xl rounded-bl-md bg-surface px-3.5 py-2.5 shadow-sm'

const NONE: Running[] = []

export function Transcript({ session, items, outputs }: { session: string; items: Item[]; outputs: Running[] }) {
  return items.map((item) => {
    const own = outputs.filter((o) => o.item === item.id)
    return <Entry key={item.id} session={session} item={item} outputs={own.length === 0 ? NONE : own} />
  })
}

const Entry = memo(function Entry({ session, item: { id, at, body }, outputs }: { session: string; item: Item; outputs: Running[] }) {
  switch (body.kind) {
    case 'context':
      return <Aside title={`开始运行 · ${time(at)}`}>{body.text}</Aside>
    case 'summary':
      return <Aside title={`较早的内容已压缩成摘要 · ${time(at)}`}>{body.text}</Aside>
    case 'notice':
      return <div className="self-center text-center text-xs whitespace-pre-wrap text-muted">{body.text}</div>
    case 'mail':
      return body.from === null ? (
        <div className="flex max-w-[88%] flex-col items-end gap-2 self-end" title={time(at)}>
          {body.text !== '' && <div className={mine}>{body.text}</div>}
          <Files files={body.files} />
        </div>
      ) : (
        <div className="flex max-w-[88%] flex-col gap-1 self-start rounded-2xl border border-dashed border-separator px-3.5 py-2.5 text-sm">
          <span className="text-xs text-muted">来自{body.from}</span>
          <span className="break-words whitespace-pre-wrap">{body.text}</span>
          <Files files={body.files} />
        </div>
      )
    case 'reply':
      return (
        <div className="flex flex-col gap-2">
          <Pieces session={session} item={id} pieces={body.pieces} outputs={outputs} />
          <div className="text-xs text-muted">
            {time(at)} · {body.model}
            {body.end === 'cut' && ' · 没说完'}
          </div>
        </div>
      )
  }
})

function Pieces({ session, item, pieces, outputs }: { session: string; item: number; pieces: Piece[]; outputs: Running[] }) {
  let position = -1
  return pieces.map((piece, i) => {
    if (piece.kind === 'text') {
      return (
        <div key={i} className={said}>
          <Markdown text={piece.text} />
        </div>
      )
    }
    position += 1
    const at = position
    const output = outputs.find((o) => o.position === at)?.output
    const { name, args, progress } = piece
    if (progress.kind === 'asking_user') return <AskCard key={progress.mark} session={session} item={item} position={at} mark={progress.mark} card={progress.card} />
    return (
      <div key={i} className="flex flex-col gap-2 self-stretch">
        <Call name={name} args={args} progress={progress} output={output} />
        {progress.kind === 'asking_thread' && (
          <Link to={{ page: 'session', id: progress.session }} className="self-start text-xs text-accent">
            在等 {progress.agent} 的 thread「{progress.name}」，去看看 ›
          </Link>
        )}
        {progress.kind === 'done' && <Files files={progress.files} />}
      </div>
    )
  })
}

/** 还没存下的：正在说的话，或者在等什么。 */
export function Current({ now, working }: { now: Now | null; working: boolean }) {
  if (now === null) {
    return working ? <Status>工作中</Status> : null
  }
  const parts = now.kind === 'replying' ? now.parts : []
  return (
    <div className="flex flex-col gap-2">
      {parts.map(({ call, text }, i) => {
        if (call !== null) return <Call key={i} name={call} args={text} progress={null} output={undefined} />
        if (text === '') return null
        return (
          <div key={i} className={said}>
            <Markdown text={text} />
          </div>
        )
      })}
      {now.retrying !== null && <Alert>出错了，稍后自动重试：{now.retrying}</Alert>}
      <Status>{now.kind === 'compacting' ? '正在压缩较早的内容' : parts.length === 0 ? '思考中' : '正在写'}</Status>
    </div>
  )
}

function Status({ children }: { children: ReactNode }) {
  return (
    <div className="flex items-center gap-2 text-xs text-muted">
      <Spinner />
      {children}
    </div>
  )
}

function Aside({ title, children }: { title: string; children: string }) {
  return (
    <details className="self-stretch text-xs text-muted">
      <summary className="cursor-pointer text-center">{title}</summary>
      <div className="mt-2 rounded-xl border border-separator p-3 break-words whitespace-pre-wrap">{children}</div>
    </details>
  )
}

/** `progress` 为 null：参数还没写完。 */
function Call({ name, args, progress, output }: { name: string; args: string; progress: CallProgress | null; output: string | undefined }) {
  const parsed = json(args)
  const failed = progress?.kind === 'done' && progress.is_error
  const shown = progress?.kind === 'done' ? progress.text : output
  return (
    <details className="max-w-full self-stretch rounded-xl border border-separator bg-surface text-sm">
      <summary className="flex cursor-pointer list-none items-center gap-2 px-3 py-2">
        {progress?.kind === 'done' ? <span className={failed ? 'text-danger' : 'text-success'}>{failed ? '✕' : '✓'}</span> : <Spinner />}
        <span className="shrink-0 font-medium">{name}</span>
        <span className="truncate font-mono text-xs text-muted">{gist(parsed)}</span>
      </summary>
      <div className="flex flex-col gap-2 border-t border-separator p-3">
        <Block>{parsed === undefined ? args : display(parsed)}</Block>
        {shown !== undefined && <Block danger={failed}>{shown}</Block>}
      </div>
    </details>
  )
}

function Block({ danger = false, children }: { danger?: boolean; children: string }) {
  return (
    <pre className={`max-h-96 overflow-auto rounded-lg bg-background p-2.5 font-mono text-xs break-words whitespace-pre-wrap ${danger ? 'text-danger' : ''}`}>
      {children}
    </pre>
  )
}

/** 没写完的不是合法的 JSON。 */
function json(text: string): unknown {
  try {
    return JSON.parse(text)
  } catch {
    return undefined
  }
}

/** 参数里的第一段文字，通常就是命令或路径。 */
function gist(value: unknown): string {
  if (typeof value === 'string') return value.trim().split('\n')[0]?.slice(0, 200) ?? ''
  if (typeof value !== 'object' || value === null) return ''
  return Object.values(value).map(gist).find((found) => found !== '') ?? ''
}

/** 一个参数一行；多行的文字照原样换行，不显示成 \n。 */
function display(args: unknown): string {
  if (typeof args !== 'object' || args === null || Array.isArray(args)) return JSON.stringify(args, null, 2)
  return Object.entries(args)
    .map(([key, value]) => {
      if (typeof value !== 'string') return `${key}: ${JSON.stringify(value, null, 2)}`
      return value.includes('\n') ? `${key}:\n${value}` : `${key}: ${value}`
    })
    .join('\n')
}
