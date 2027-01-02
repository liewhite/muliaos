import { BellDot, CircleStop, GitBranch, Hourglass, Info } from 'lucide-react'
import { memo, type ReactNode, useMemo, useState } from 'react'
import type { CallProgress, Ending, File as Stored, Item, Piece, Running, Sender } from './api/types'
import { AskCard } from './card'
import type { Now } from './conversation'
import { Files } from './files'
import { Markdown } from './markdown'
import { isEvent } from './origin'
import { CODE_BLOCK, Fold, Link, Spinner, time } from './ui'

// 会话时间线：先把条目整理成展示块（连续的工具调用收成一组），再照旧版的样子画。

/** 一次工具调用：在哪条回复的第几个调用。 */
type Step = { item: number; position: number; name: string; args: string; progress: CallProgress; output: string | undefined }

type Block =
  | { kind: 'context' | 'summary' | 'notice'; key: string; text: string; at: number }
  | { kind: 'mail'; key: string; from: Sender | null; text: string; files: Stored[]; at: number }
  | { kind: 'text'; key: string; text: string; at: number; model: string }
  | { kind: 'ask'; key: string; item: number; position: number; progress: Extract<CallProgress, { kind: 'asking_user' }> }
  | { kind: 'process'; key: string; steps: Step[] }
  | { kind: 'cut'; key: string }

/** 一步有没有不随过程折叠的成果（交给用户的文件、在等的 thread）。 */
const hasOutputs = (s: Step) => (s.progress.kind === 'done' && s.progress.files.length > 0) || s.progress.kind === 'asking_thread'

/** 条目 → 展示块。连续的工具调用合成一组；有成果的组到此为止（成果显示在组下方，之后的另起一组）。 */
export function blocks(items: Item[], outputs: Running[]): Block[] {
  const out: Block[] = []
  let open: { steps: Step[]; closed: boolean } | null = null
  const push = (b: Block) => {
    open = null
    out.push(b)
  }
  for (const { id, at, body } of items) {
    switch (body.kind) {
      case 'context':
      case 'summary':
      case 'notice':
        push({ kind: body.kind, key: `${body.kind}:${id}`, text: body.text, at })
        break
      case 'mail':
        push({ kind: 'mail', key: `m:${id}`, from: body.from, text: body.text, files: body.files, at })
        break
      case 'reply': {
        let position = -1
        body.pieces.forEach((piece: Piece, i) => {
          if (piece.kind === 'text') {
            if (piece.text.trim() !== '') push({ kind: 'text', key: `t:${id}:${i}`, text: piece.text, at, model: body.model })
            return
          }
          position += 1
          const { name, args, progress } = piece
          if (progress.kind === 'asking_user') {
            push({ kind: 'ask', key: `a:${progress.mark}`, item: id, position, progress })
            return
          }
          const pos = position
          const step: Step = { item: id, position: pos, name, args, progress, output: outputs.find((o) => o.item === id && o.position === pos)?.output }
          const last: { steps: Step[]; closed: boolean } | null = open
          if (last !== null && !(last.closed && !hasOutputs(step))) {
            last.steps.push(step)
            last.closed ||= hasOutputs(step)
          } else {
            const group = { steps: [step], closed: hasOutputs(step) }
            out.push({ kind: 'process', key: `p:${id}:${pos}`, steps: group.steps })
            open = group
          }
        })
        if (body.end === 'cut') push({ kind: 'cut', key: `cut:${id}` })
        break
      }
    }
  }
  return out
}

export function Transcript({ session, items, outputs }: { session: string; items: Item[]; outputs: Running[] }) {
  const all = useMemo(() => blocks(items, outputs), [items, outputs])
  return (
    <div className="flex flex-col gap-3">
      {all.map((b) => (
        <div key={b.key} className="flex flex-col">
          <Shown session={session} block={b} />
        </div>
      ))}
    </div>
  )
}

/** 块每次整理都是新对象，内容没变就不重画（流式输出时只有最后几块在变）：比的是它引用的原数据。 */
function sameBlock(a: Block, b: Block): boolean {
  if (a.kind === 'process' && b.kind === 'process')
    return a.steps.length === b.steps.length && a.steps.every((s, i) => {
      const t = b.steps[i]
      return t !== undefined && s.progress === t.progress && s.args === t.args && s.output === t.output && s.name === t.name
    })
  if (a.kind === 'ask' && b.kind === 'ask') return a.progress === b.progress && a.item === b.item && a.position === b.position
  if (a.kind === 'mail' && b.kind === 'mail') return a.text === b.text && a.files === b.files && a.from?.label === b.from?.label
  return JSON.stringify(a) === JSON.stringify(b)
}

const Shown = memo(function Shown({ session, block: b }: { session: string; block: Block }) {
  switch (b.kind) {
    case 'context':
      return (
        <Fold className="max-w-[88%] self-start" lead={<Info className="size-3.5 shrink-0" aria-hidden />} title={<span className="truncate">本次运行的上下文</span>}>
          <pre className={CODE_BLOCK}>{b.text}</pre>
        </Fold>
      )
    case 'summary':
      return <Compaction text={b.text} at={b.at} />
    case 'notice':
      return <Note Icon={Info}>{b.text}</Note>
    case 'mail':
      return b.from !== null && isEvent(b.from.origin) ? (
        <Fold
          className="max-w-[88%] self-start"
          lead={
            <>
              <BellDot className="size-3.5 shrink-0" aria-hidden />
              <span className="shrink-0 text-foreground">{b.from.label}</span>
            </>
          }
          title={<span className="truncate">{b.text.split('\n')[0]}</span>}
        >
          <pre className={CODE_BLOCK}>{b.text}</pre>
          <Files files={b.files} />
        </Fold>
      ) : (
        <Letter from={b.from?.label ?? null} text={b.text} files={b.files} at={b.at} />
      )
    case 'text':
      return (
        <div className="max-w-[88%] min-w-0 self-start rounded-2xl rounded-bl-md bg-surface px-3.5 py-2.5 shadow-sm" title={`${time(b.at)} · ${b.model}`}>
          <Markdown text={b.text} />
        </div>
      )
    case 'ask':
      return <AskCard session={session} item={b.item} position={b.position} mark={b.progress.mark} card={b.progress.card} />
    case 'process':
      return <Process steps={b.steps} />
    case 'cut':
      return <Note Icon={CircleStop}>已停止（生成到一半）</Note>
  }
}, (x, y) => x.session === y.session && sameBlock(x.block, y.block))

function Note({ Icon, children }: { Icon: typeof Info; children: ReactNode }) {
  return (
    <div className="flex items-center gap-1.5 self-start text-xs whitespace-pre-wrap text-muted">
      <Icon className="size-3.5 shrink-0" aria-hidden />
      {children}
    </div>
  )
}

function Compaction({ text, at }: { text: string; at: number }) {
  const [open, setOpen] = useState(false)
  return (
    <div className="self-stretch border-y border-dashed border-separator py-1.5 text-sm text-muted">
      <button type="button" className="flex w-full items-center justify-center gap-2" aria-expanded={open} onClick={() => setOpen(!open)}>
        以上内容已压缩 · {time(at)}
        <svg viewBox="0 0 24 24" className={`size-4 shrink-0 transition-transform ${open ? 'rotate-180' : ''}`} fill="none" stroke="currentColor" strokeWidth="2" aria-hidden>
          <path d="m6 9 6 6 6-6" />
        </svg>
      </button>
      {open && (
        <div className="pt-2 text-foreground">
          <Markdown text={text} />
        </div>
      )}
    </div>
  )
}

/** 来信：用户的是右边的蓝色气泡；别处来的（触发器、issue、委派、事件）上面标明来源。 */
function Letter({ from, text, files, at, pending = false }: { from: string | null; text: string; files: Stored[]; at?: number; pending?: boolean }) {
  return (
    <div className={`flex flex-col items-end gap-1.5 self-stretch ${pending ? 'opacity-70' : ''}`} title={at === undefined ? undefined : time(at)}>
      {from !== null && (
        <div className="flex items-center gap-1 text-xs text-muted">
          <BellDot className="size-3.5" aria-hidden />
          来自{from}
        </div>
      )}
      {files.length > 0 && (
        <div className="flex max-w-[88%] justify-end">
          <Files files={files} />
        </div>
      )}
      {text !== '' && <div className="max-w-[88%] rounded-2xl rounded-br-md bg-accent px-3.5 py-2.5 break-words whitespace-pre-wrap text-accent-foreground">{text}</div>}
    </div>
  )
}

/** 排队中的消息（运行中发来的，下一次请求模型前一起交给它）。 */
export function Queued({ text }: { text: string }) {
  return <Letter from={null} text={text} files={[]} pending />
}

// ---- 工具调用 ----

type Status = { label: string; moving: boolean; pressing: number }

/** 工具调用在界面上的说法；`pressing`：还没做完的状态里哪个先说（小的在前）。 */
function statusOf(p: CallProgress | null): Status {
  if (p === null) return { label: '写参数中', moving: true, pressing: 1 }
  switch (p.kind) {
    case 'acting':
      return { label: '运行中', moving: true, pressing: 0 }
    case 'asking_thread':
    case 'asking_user':
      return { label: '等待中', moving: false, pressing: 2 }
    case 'waiting':
      return { label: '待执行', moving: false, pressing: 3 }
    case 'done':
      return { label: ENDED[p.ending], moving: false, pressing: 9 }
  }
}

const ENDED: Record<Ending, string> = { done: '完成', refused: '被退回', interrupted: '被打断', declined: '没批准' }

/** 连续的工具调用收成一组，默认折叠；标题汇总步骤数与状态。交给用户的文件、在等的 thread 是成果，显示在组下方。 */
function Process({ steps }: { steps: Step[] }) {
  const statuses = steps.map((s) => ({ s, st: statusOf(s.progress) }))
  const pressing = statuses.filter(({ st }) => st.pressing < 9).sort((a, b) => a.st.pressing - b.st.pressing)[0]
  const endings = steps.flatMap((s) => (s.progress.kind === 'done' && s.progress.ending !== 'done' ? [s.progress.ending] : []))
  const counted = (['refused', 'interrupted', 'declined'] as const).flatMap((e) => {
    const n = endings.filter((x) => x === e).length
    return n > 0 ? [`${n} 次${ENDED[e]}`] : []
  })
  const summary = pressing !== undefined ? `${pressing.st.label}：${pressing.s.name}` : ['完成', ...counted].join(' · ')
  const files = steps.flatMap((s) => (s.progress.kind === 'done' ? s.progress.files : []))
  return (
    <div className="flex flex-col gap-1.5 self-stretch">
      <Fold
        title={
          <>
            {pressing?.st.moving === true && <Spinner accent />}
            <span className="text-foreground">{steps.length} 次工具调用</span>
            <span className="ml-auto flex gap-2 text-xs whitespace-nowrap">{summary}</span>
          </>
        }
      >
        <div className="flex flex-col gap-2">
          {steps.map((s) => (
            <Call key={`${s.item}:${s.position}`} name={s.name} args={s.args} progress={s.progress} output={s.output} />
          ))}
        </div>
      </Fold>
      {files.length > 0 && <Files files={files} />}
      {steps.flatMap((s) =>
        s.progress.kind === 'asking_thread'
          ? [
              <Link
                key={s.progress.session}
                to={{ page: 'session', id: s.progress.session }}
                className="flex max-w-full min-w-0 items-center gap-2 self-start rounded-lg border border-separator px-2.5 py-1 text-sm hover:bg-surface-hover"
              >
                <Hourglass className="size-3.5 shrink-0 text-muted" aria-label="等待中" />
                <span className="min-w-12 truncate font-medium">{s.progress.name}</span>
                <span className="hidden min-w-0 truncate text-muted sm:inline">{s.progress.agent}</span>
              </Link>,
            ]
          : [],
      )}
    </div>
  )
}

/** 一次调用：虚线折叠块，标题是工具名和状态。`progress` 为 null：参数还没写完。 */
function Call({ name, args, progress, output }: { name: string; args: string; progress: CallProgress | null; output: string | undefined }) {
  const st = statusOf(progress)
  return (
    <Fold
      className="self-stretch"
      title={
        <>
          <span className="font-mono text-foreground">{name}</span>
          <span className="ml-auto flex items-center gap-2 text-xs whitespace-nowrap">
            {st.moving && <Spinner accent />}
            {st.label}
          </span>
        </>
      }
    >
      <ToolDetail args={args} progress={progress} output={output} />
    </Fold>
  )
}

/** 参数与结果：参数按字段画，跑命令的画成终端；可切到原文。 */
function ToolDetail({ args, progress, output }: { args: string; progress: CallProgress | null; output: string | undefined }) {
  const [raw, setRaw] = useState(false)
  const parsed = json(args)
  const failed = progress?.kind === 'done' && progress.ending !== 'done'
  const result = progress?.kind === 'done' ? progress.text : output
  const fields = typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : null
  const command = typeof fields?.['command'] === 'string' ? fields['command'] : null
  const shownArgs = argsShown(args, parsed)
  const rendered =
    command !== null ? (
      <Terminal command={command} output={result} failed={failed} />
    ) : (
      <>
        {fields !== null ? <ArgFields fields={fields} /> : shownArgs !== null && <pre className={CODE_BLOCK}>{shownArgs}</pre>}
        {result !== undefined && <pre className={`${CODE_BLOCK} ${failed ? 'text-danger' : ''}`}>{result}</pre>}
      </>
    )
  return (
    <div>
      {raw ? (
        <div>
          {shownArgs !== null && <pre className={CODE_BLOCK}>{shownArgs}</pre>}
          {result !== undefined && <pre className={CODE_BLOCK}>{result}</pre>}
        </div>
      ) : (
        <div>{rendered}</div>
      )}
      {shownArgs !== null && (
        <div className="flex justify-end">
          <button type="button" className="text-xs text-muted hover:text-foreground" onClick={() => setRaw(!raw)}>
            {raw ? '渲染' : '原文'}
          </button>
        </div>
      )}
    </div>
  )
}

function Terminal({ command, output, failed }: { command: string; output: string | undefined; failed: boolean }) {
  return (
    <div className="my-1 max-h-96 overflow-auto rounded-lg bg-zinc-900 p-2.5 font-mono text-xs leading-relaxed text-zinc-100 dark:bg-black">
      <div className="break-all whitespace-pre-wrap">
        <span className="text-emerald-400 select-none">$ </span>
        {command}
      </div>
      {output !== undefined && <div className={`break-all whitespace-pre-wrap ${failed ? 'text-red-400' : 'text-zinc-300'}`}>{output}</div>}
    </div>
  )
}

/** 短的字段排成两列，多行的（文件内容、提示词）单独成块。 */
function ArgFields({ fields }: { fields: Record<string, unknown> }) {
  const all = Object.entries(fields).map(([k, v]) => [k, typeof v === 'string' ? v : JSON.stringify(v, null, 2)] as const)
  const long = all.filter(([, v]) => v.includes('\n') || v.length > 120)
  const short = all.filter(([, v]) => !(v.includes('\n') || v.length > 120))
  return (
    <div>
      {short.length > 0 && (
        <dl className="my-1 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 text-xs">
          {short.map(([k, v]) => (
            <div key={k} className="contents">
              <dt className="text-muted">{k}</dt>
              <dd className="break-all text-foreground">{v}</dd>
            </div>
          ))}
        </dl>
      )}
      {long.map(([k, v]) => (
        <div key={k}>
          <div className="mb-0.5 font-mono text-xs break-all text-muted">{k}</div>
          <pre className={CODE_BLOCK}>{v}</pre>
        </div>
      ))}
    </div>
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

/** 参数原文里值得显示的：没有参数（空串、空对象）时为 null；是 JSON 的按缩进排版。 */
function argsShown(args: string, parsed: unknown): string | null {
  if (args.trim() === '') return null
  if (parsed === undefined) return args
  if (typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed) && Object.keys(parsed).length === 0) return null
  return JSON.stringify(parsed, null, 2)
}

/** 还没存下的：正在说的话，或者在等什么。 */
export function Current({ now, working }: { now: Now | null; working: boolean }) {
  if (now === null) return working ? <Busy>运行中…</Busy> : null
  const parts = now.kind === 'replying' ? now.parts : []
  return (
    <div className="flex flex-col gap-3">
      {parts.map(({ call, text }, i) => {
        if (call !== null) return <Call key={i} name={call} args={text} progress={null} output={undefined} />
        if (text === '') return null
        return (
          <div key={i} className="max-w-[88%] min-w-0 self-start rounded-2xl rounded-bl-md bg-surface px-3.5 py-2.5 shadow-sm">
            <Markdown text={text} />
          </div>
        )
      })}
      {now.retrying !== null ? (
        <Busy note={now.retrying}>出错了，自动重试中…</Busy>
      ) : (
        <Busy>{now.kind === 'compacting' ? '正在压缩较早的内容…' : '运行中…'}</Busy>
      )}
    </div>
  )
}

/** 会话在忙：转圈和一句话；暂时失败在退避重试时说明原因。 */
function Busy({ note, children }: { note?: string; children: ReactNode }) {
  return (
    <div className="flex flex-col items-end gap-1 self-end text-xs text-muted">
      <div className="flex items-center gap-2">
        <Spinner />
        {children}
      </div>
      {note !== undefined && <div className="max-w-full break-all text-danger">上次错误：{note}</div>}
    </div>
  )
}

/** 委派开出的会话：一行小卡片。 */
export function ThreadLink({ session, name, agent, running, waiting }: { session: string; name: string; agent: string; running: boolean; waiting: boolean }) {
  return (
    <Link
      to={{ page: 'session', id: session }}
      className="flex max-w-full min-w-0 items-center gap-2 self-start rounded-lg border border-separator px-2.5 py-1 text-sm hover:bg-surface-hover"
    >
      {running ? <Spinner accent /> : waiting ? <Hourglass className="size-3.5 shrink-0 text-muted" aria-label="等待中" /> : <GitBranch className="size-3.5 shrink-0 text-muted" aria-hidden />}
      <span className="min-w-12 truncate font-medium">{name}</span>
      <span className="hidden min-w-0 truncate text-muted sm:inline">{agent}</span>
    </Link>
  )
}

