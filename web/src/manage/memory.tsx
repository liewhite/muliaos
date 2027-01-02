import { useState } from 'react'
import * as api from '../api/client'
import type { ResourceText } from '../api/types'
import { useFetched } from '../feed'
import { Alert, Missing, useAction } from '../ui'
import { Button, Text } from './parts'

/** 一份记忆：看，和改。 */
export function MemoryBox({ at, changes }: { at: string; changes: number }) {
  const { value, error } = useFetched(`text:${at}`, changes, () => api.resource(at))
  const [editing, edit] = useState<ResourceText | null>(null)
  if (editing !== null) return <Editor at={at} before={editing} done={() => edit(null)} />
  if (value === null) return <Missing error={error} />
  return (
    <div className="flex flex-col items-start gap-2">
      {error !== null && <Alert>没有更新：{error}</Alert>}
      {value.text === null || value.text === '' ? <p className="text-sm text-muted">还是空的</p> : <div className="w-full"><Text>{value.text}</Text></div>}
      <Button look="secondary" onClick={() => edit(value)}>
        编辑
      </Button>
    </div>
  )
}

/** 改一份已有的文本。带着打开时的版本，别处改过了就存不进去，写的字留着。 */
export function Editor({ at, before, done }: { at: string; before: ResourceText; done: () => void }) {
  const [text, setText] = useState(before.text ?? '')
  const { busy, error, run } = useAction()
  const save = () =>
    void run(async () => {
      if (text !== before.text) await api.actOnResource({ kind: 'write', at, text, version: before.version, owner: null })
      done()
    })
  return (
    <div className="flex flex-col gap-2">
      <textarea aria-label={at} rows={16} spellCheck={false} value={text} readOnly={busy} onChange={(e) => setText(e.target.value)} className="textarea textarea--secondary textarea--full-width font-mono" />
      {error !== null && <Alert>{error}</Alert>}
      <div className="flex justify-end gap-2">
        <Button onClick={done}>取消</Button>
        <Button look="primary" disabled={busy} onClick={save}>
          保存
        </Button>
      </div>
    </div>
  )
}
