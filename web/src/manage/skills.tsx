import { type FormEvent, useRef, useState } from 'react'
import * as api from '../api/client'
import { Page } from '../shell'
import type { Agent, ResourceText, SkillFile } from '../api/types'
import { useFetched } from '../feed'
import { go } from '../route'
import { Alert, Card, Field, Missing, useAction } from '../ui'
import { Editor } from './memory'
import { Button, Give, Owner, Section, Sheet, size, Submit, Text, To, Users } from './parts'
import { MAIN, type Place } from './place'

const ALL: Place = { kind: 'skills' }

export function Skill({ name, file, agents, changes }: { name: string; file: string; agents: Agent[]; changes: number }) {
  const { value, error } = useFetched(`skill:${name}`, changes, () => api.skill(name))
  const [adding, add] = useState(false)
  const picker = useRef<HTMLInputElement>(null)
  const action = useAction()
  if (value === null) return <Missing error={error} />
  const { skill, files, grants } = value
  const shown = files.find((f) => f.path === file)
  const show = (path: string, how: 'push' | 'replace' = 'push') => go({ page: 'manage', at: { kind: 'skill', name, file: path } }, how)
  const at = (path: string) => `skill/${name}/${path}`
  const upload = (picked: FileList | null) => {
    const chosen = picked?.[0]
    if (chosen === undefined) return
    const old = files.find((f) => f.path === chosen.name)
    if (old !== undefined && !confirm(`换掉已有的 ${chosen.name}？`)) return
    void action.run(async () => {
      await api.uploadResource(at(chosen.name), chosen, old?.version ?? null)
      show(chosen.name)
    })
  }
  const remove = (path: string) => {
    if (!confirm(path === MAIN ? `删除整个 skill「${name}」和它的全部文件？不能恢复。` : `删除 ${path}？不能恢复。`)) return
    void action.run(async () => {
      await api.actOnResource({ kind: 'delete', at: at(path) })
      if (path === MAIN) go({ page: 'manage', at: ALL }, 'replace')
      else show(MAIN, 'replace')
    })
  }
  return (
    <Sheet
      back={ALL}
      title={name}
      error={action.error ?? error}
      actions={
        <>
          <Button look="secondary" disabled={action.busy} onClick={() => add(true)}>
            新建文件
          </Button>
          <Button look="secondary" disabled={action.busy} onClick={() => picker.current?.click()}>
            上传附件
          </Button>
          <Button look="danger-soft" disabled={action.busy} onClick={() => remove(MAIN)}>
            删除 skill
          </Button>
          <input
            ref={picker}
            type="file"
            hidden
            onChange={(e) => {
              upload(e.target.files)
              e.target.value = '' // 同一个文件也能再选
            }}
          />
        </>
      }
    >
      <p className="text-sm break-words whitespace-pre-wrap">{skill.description}</p>
      <Give agents={agents} owner={skill.owner} busy={action.busy} give={(owner) => void action.run(() => api.actOnResource({ kind: 'give_skill', skill: name, owner }))} />
      {adding && (
        <NewFile
          at={at}
          done={(path) => {
            add(false)
            if (path !== null) show(path)
          }}
        />
      )}
      <Section title="文件">
        <ul className="flex flex-col">
          {files.map((f) => (
            <li key={f.path}>
              <To at={{ kind: 'skill', name, file: f.path }} current={f === shown} className={`flex gap-2 rounded-xl px-2.5 py-1.5 text-sm ${f === shown ? 'bg-accent/10' : 'hover:bg-surface-hover'}`}>
                <span className="min-w-0 break-all">{f.path}</span>
                <span className="ml-auto shrink-0 text-xs text-muted">{size(f.size)}</span>
              </To>
            </li>
          ))}
        </ul>
      </Section>
      {shown === undefined ? <p className="text-sm text-muted">没有 {file}，可能已经删除了</p> : <Content key={shown.path} at={at(shown.path)} file={shown} remove={() => remove(shown.path)} />}
      {grants.length > 0 && (
        <Section title="不再问就能执行的">
          <ul className="flex flex-col gap-2">
            {grants.map((g) => (
              <li key={g.id} className="flex items-center gap-2 text-sm">
                <span className="min-w-0">
                  <span className="block font-mono text-xs break-all">{[g.script, ...g.args].join(' ')}</span>
                  <span className="text-xs text-muted">
                    {g.agent.name}
                    {g.secrets.length > 0 && `，用 ${g.secrets.join('、')}`}
                    {!g.current && '，脚本改过了，下次还是会问'}
                  </span>
                </span>
                <span className="ml-auto shrink-0">
                  <Button disabled={action.busy} onClick={() => void action.run(() => api.actOnResource({ kind: 'revoke_grant', id: g.id }))}>
                    收回
                  </Button>
                </span>
              </li>
            ))}
          </ul>
        </Section>
      )}
      <Section title="谁能用">
        <Users users={skill.users} />
      </Section>
    </Sheet>
  )
}

const IMAGE = /\.(png|jpe?g|gif|webp|avif)$/i

function Content({ at, file, remove }: { at: string; file: SkillFile; remove: () => void }) {
  // 版本变了才重新取
  const { value, error } = useFetched(`text:${at}:${file.version}`, 0, () => api.resource(at))
  const [editing, edit] = useState<ResourceText | null>(null)
  if (editing !== null) return <Editor at={at} before={editing} done={() => edit(null)} />
  return (
    <Section title={file.path}>
      <div className="flex flex-wrap gap-2">
        {value?.text != null && (
          <Button look="secondary" onClick={() => edit(value)}>
            编辑
          </Button>
        )}
        <a href={api.rawResource(at)} download={file.path.split('/').at(-1)} className="button button--ghost button--sm">
          下载
        </a>
        {file.path !== MAIN && <Button onClick={remove}>删除</Button>}
      </div>
      {error !== null && <Alert>{error}</Alert>}
      {value?.text != null && <Text>{value.text}</Text>}
      {value !== null && value.text === null && (IMAGE.test(file.path) ? <img src={`${api.rawResource(at)}&v=${file.version}`} alt={file.path} className="max-w-full self-start rounded-xl" /> : <p className="text-sm text-muted">不是文本，下载了看</p>)}
    </Section>
  )
}

function NewFile({ at, done }: { at: (path: string) => string; done: (path: string | null) => void }) {
  const [path, setPath] = useState('')
  const [text, setText] = useState('')
  const { busy, error, run } = useAction()
  const create = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      await api.actOnResource({ kind: 'write', at: at(path), text, version: null, owner: null })
      done(path)
    })
  }
  return (
    <form onSubmit={create} className="flex flex-col gap-3 rounded-2xl border border-separator p-3">
      <Field label="路径" hint="如 scripts/deploy.sh">
        <input value={path} onChange={(e) => setPath(e.target.value)} autoCapitalize="off" spellCheck={false} className="input input--secondary input--full-width font-mono" />
      </Field>
      <Field label="内容">
        <textarea rows={8} value={text} onChange={(e) => setText(e.target.value)} spellCheck={false} className="textarea textarea--secondary textarea--full-width font-mono" />
      </Field>
      <Submit label="新建" ready={!busy && path.trim() !== ''} error={error} cancel={() => done(null)} />
    </form>
  )
}

const TEMPLATE = `---
description: 什么时候该用它
---

怎么做
`

export function NewSkill({ agents }: { agents: Agent[] }) {
  const [name, setName] = useState('')
  const [owner, setOwner] = useState<string | null>(null)
  const [text, setText] = useState(TEMPLATE)
  const { busy, error, run } = useAction()
  const create = (e: FormEvent) => {
    e.preventDefault()
    void run(async () => {
      await api.actOnResource({ kind: 'write', at: `skill/${name}/${MAIN}`, text, version: null, owner })
      go({ page: 'manage', at: { kind: 'skill', name, file: MAIN } }, 'replace')
    })
  }
  return (
    <Page title="新建 skill" back={{ page: 'manage', at: ALL }}>
      <Card>
      <form onSubmit={create} className="card__content flex flex-col gap-4">
        <Field label="名字" hint="小写字母、数字和 -">
          <input value={name} onChange={(e) => setName(e.target.value)} autoCapitalize="off" spellCheck={false} className="input input--secondary input--full-width" />
        </Field>
        <Owner agents={agents} value={owner} onChange={setOwner} />
        <Field label={MAIN} hint="开头的 description 写清什么时候该用它，agent 靠它决定读不读。脚本等附件建好之后再加">
          <textarea rows={14} value={text} onChange={(e) => setText(e.target.value)} spellCheck={false} className="textarea textarea--secondary textarea--full-width font-mono" />
        </Field>
        <Submit label="新建" ready={!busy && name.trim() !== ''} error={error} cancel={() => go({ page: 'manage', at: ALL })} />
      </form>
      </Card>
    </Page>
  )
}
