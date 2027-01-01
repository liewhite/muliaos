import type { File as Stored } from './api/types'

export const address = ({ hash, name }: { hash: string; name: string }) => `/api/files/${hash}?name=${encodeURIComponent(name)}`

/** 图片、视频、音频直接显示，其余给链接。 */
export function Files({ files }: { files: Stored[] }) {
  if (files.length === 0) return null
  return (
    <div className="flex flex-wrap gap-2">
      {files.map((file, i) => (
        <Shown key={i} file={file} />
      ))}
    </div>
  )
}

function Shown({ file }: { file: Stored }) {
  const src = address(file)
  if (file.mime.startsWith('image/')) {
    return (
      <a href={src} target="_blank" rel="noreferrer">
        <img src={src} alt={file.name} loading="lazy" className="max-h-72 max-w-full rounded-xl border border-separator object-contain" />
      </a>
    )
  }
  if (file.mime.startsWith('video/')) return <video src={src} controls preload="metadata" className="max-h-96 max-w-full rounded-xl" />
  if (file.mime.startsWith('audio/')) return <audio src={src} controls preload="metadata" className="max-w-full" />
  return (
    <a href={src} target="_blank" rel="noreferrer" className="flex max-w-full items-center gap-2 rounded-xl border border-separator bg-surface px-3 py-2 text-sm text-foreground">
      <span aria-hidden>📄</span>
      <span className="truncate">{file.name}</span>
      <span className="shrink-0 text-xs text-muted">{size(file.size)}</span>
    </a>
  )
}

export function size(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`
}
