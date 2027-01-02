import { Field } from './ui'

/** 填一个保密的值。可以有几行（如私钥），原样保存。 */
export function Secretly({ value, onChange, hint = '原样保存，可以有几行。存好之后不能再看' }: { value: string; onChange: (value: string) => void; hint?: string }) {
  return (
    <Field label="值" hint={hint}>
      <textarea rows={3} value={value} onChange={(e) => onChange(e.target.value)} autoComplete="off" autoCapitalize="off" spellCheck={false} className="textarea textarea--secondary textarea--full-width font-mono" />
    </Field>
  )
}
