import { useState } from 'react'
import * as api from '../api/client'
import type { FolderEntry, Overview } from '../api/types'
import { useFetched } from '../feed'
import { Alert, Missing, time } from '../ui'
import { Button, size, Text, To } from './parts'
import type { Place } from './place'

type At = Extract<Place, { kind: 'folder' | 'file' }>

/** 看 agent 的工作目录。文件在客户端机器上，每次打开都去那里现读，所以只在打开和点刷新时取，不跟着推送刷新。 */
export function Files({ at, overview }: { at: At; overview: Overview }) {
  const [turn, setTurn] = useState(0)
  const agent = overview.agents.find((a) => a.id === at.agent)?.name ?? 'agent'
  const parts = at.path.split('/').filter((part) => part !== '')
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto flex max-w-4xl flex-col gap-4 px-4 py-5">
        <div className="flex items-center gap-2">
          <nav aria-label="路径" className="flex min-w-0 flex-1 flex-wrap items-center gap-1 text-sm break-all">
            <To at={{ kind: 'agent', id: at.agent }} className="underline">
              {agent}
            </To>
            <span aria-hidden>/</span>
            <To at={{ kind: 'folder', agent: at.agent, path: '' }} className="underline">
              工作目录
            </To>
            {parts.map((part, i) => (
              <span key={i}>
                <span aria-hidden>/ </span>
                {i === parts.length - 1 ? (
                  part
                ) : (
                  <To at={{ kind: 'folder', agent: at.agent, path: parts.slice(0, i + 1).join('/') }} className="underline">
                    {part}
                  </To>
                )}
              </span>
            ))}
          </nav>
          <Button onClick={() => setTurn(turn + 1)}>刷新</Button>
        </div>
        {at.kind === 'folder' ? <Folder agent={at.agent} path={at.path} turn={turn} /> : <File key={`${at.path}:${turn}`} agent={at.agent} path={at.path} />}
      </div>
    </div>
  )
}

function Folder({ agent, path, turn }: { agent: string; path: string; turn: number }) {
  const { value, error } = useFetched(`folder:${agent}:${path}`, turn, () => api.folder(agent, path))
  if (value === null) return <Missing error={error} />
  const at = ({ name, kind }: FolderEntry): At => ({ kind: kind.kind === 'dir' ? 'folder' : 'file', agent, path: path === '' ? name : `${path}/${name}` })
  const ROW = 'flex items-baseline gap-3 px-2.5 py-2 text-sm'
  return (
    <>
      {error !== null && <Alert>{error}</Alert>}
      {value.entries.length === 0 && <p className="text-sm text-muted">空目录</p>}
      <ul>
        {value.entries.map((entry) => {
          const line = (
            <>
              <span className="min-w-0 flex-1 break-all">
                {entry.name}
                {entry.kind.kind === 'dir' && '/'}
              </span>
              <span className="shrink-0 text-xs text-muted">{entry.kind.kind === 'file' && size(entry.kind.size)}</span>
              <span className="hidden w-24 shrink-0 text-right text-xs text-muted sm:block">{entry.modified !== null && time(entry.modified)}</span>
            </>
          )
          return (
            <li key={entry.name} className="border-b border-separator last:border-0">
              {entry.kind.kind === 'other' ? (
                <span className={`${ROW} text-muted`}>{line}</span>
              ) : (
                <To at={at(entry)} className={`${ROW} rounded-xl hover:bg-surface-hover`}>
                  {line}
                </To>
              )}
            </li>
          )
        })}
      </ul>
      {value.omitted > 0 && <p className="text-sm text-muted">太多了，还有 {value.omitted} 项没列出来</p>}
    </>
  )
}

/** 浏览器能直接显示、又不会跑脚本的，和服务端（web/raw.rs）愿意内联给出的一致。 */
const SHOWN: [RegExp, 'image' | 'video' | 'audio' | 'pdf'][] = [
  [/\.(png|jpe?g|gif|webp|avif)$/i, 'image'],
  [/\.(mp4|m4v|webm|mov)$/i, 'video'],
  [/\.(mp3|m4a|wav|ogg|oga|opus|flac)$/i, 'audio'],
  [/\.pdf$/i, 'pdf'],
]

function File({ agent, path }: { agent: string; path: string }) {
  const url = api.rawFile(agent, path)
  const kind = SHOWN.find(([name]) => name.test(path))?.[1]
  return (
    <>
      <a href={api.rawFile(agent, path, true)} download={path.split('/').at(-1)} className="button button--secondary button--sm self-start">
        下载
      </a>
      {kind === 'image' && <img src={url} alt={path} className="max-w-full self-start rounded-xl" />}
      {kind === 'video' && <video src={url} controls playsInline preload="metadata" className="max-h-[70vh] w-full rounded-xl bg-black" />}
      {kind === 'audio' && <audio src={url} controls preload="metadata" className="w-full" />}
      {kind === 'pdf' && (
        <a href={url} target="_blank" rel="noopener noreferrer" className="button button--primary button--sm self-start">
          打开 PDF
        </a>
      )}
      {kind === undefined && <Start url={url} />}
    </>
  )
}

/** 别的都只当文字看，而且只看开头。 */
function Start({ url }: { url: string }) {
  const { value, error } = useFetched(url, 0, () => api.peek(url))
  if (value === null) return <Missing error={error} />
  if (value.text === null) return <p className="text-sm text-muted">不是文本，下载了看</p>
  return (
    <>
      {value.more && <p className="text-sm text-muted">文件很大，只显示了开头</p>}
      {value.text === '' ? (
        <p className="text-sm text-muted">空文件</p>
      ) : (
        <div className="font-mono">
          <Text>{value.text}</Text>
        </div>
      )}
    </>
  )
}
