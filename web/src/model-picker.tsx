import { useId } from 'react'
import * as api from './api/client'
import { useFetched } from './feed'
import { Field } from './ui'

/** 选一个模型，写完整的 `<服务商>:<模型名>`。空的表示不指定，`unset` 说那时用哪个。写错了由服务端拒绝并给出相近的。 */
export function ModelPicker({ value, onChange, unset }: { value: string; onChange: (value: string) => void; unset: string }) {
  const list = useId()
  const { value: models, error } = useFetched('models', 0, api.models)
  const broken = models?.providers.filter((p) => p.error !== null).map((p) => p.name) ?? []
  const hint = error ?? (broken.length > 0 ? `查不到 ${broken.join('、')} 的模型列表，可以直接写全名` : undefined)
  return (
    <Field label="模型" {...(hint !== undefined && { hint })}>
      <input
        type="search"
        list={list}
        value={value}
        onChange={(e) => onChange(e.target.value.trim())}
        placeholder={unset}
        autoCapitalize="off"
        autoCorrect="off"
        spellCheck={false}
        className="input input--primary w-full"
      />
      <datalist id={list}>{models?.providers.flatMap((p) => p.models.map((m) => <option key={m} value={m} />))}</datalist>
    </Field>
  )
}
