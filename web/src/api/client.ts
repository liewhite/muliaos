import type {
  Access,
  AccessDraft,
  AgentAction,
  AgentChoices,
  AgentDetail,
  AgentSites,
  AgentSummary,
  ClientMachine,
  ClientToken,
  Created,
  Folder,
  IssueAction,
  IssueCreated,
  IssueDetail,
  Issues,
  NewAgent,
  NewClient,
  NewIssue,
  NewRole,
  NewSecret,
  NewSession,
  NewTrigger,
  Overview,
  ResourceAction,
  Resources,
  ResourceText,
  RoleAction,
  RoleDetail,
  Say,
  SecretAction,
  SiteLink,
  SiteShare,
  SkillDetail,
  Trigger,
  TriggerAction,
  TriggerDone,
} from './types'

export class ApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message)
  }
}

/** 给人看的原因。 */
export const reason = (e: unknown) => (e instanceof ApiError ? e.message : '连不上服务端')

async function ask(method: 'GET' | 'POST', path: string, body?: unknown): Promise<Response> {
  const raw = body === undefined || body instanceof Blob
  const response = await fetch(`/api/${path}`, {
    method,
    headers: raw ? {} : { 'content-type': 'application/json' },
    body: body === undefined ? null : raw ? body : JSON.stringify(body),
  })
  return check(response)
}

async function check(response: Response): Promise<Response> {
  if (response.ok) return response
  const text = await response.text()
  throw new ApiError(response.status, errorIn(text) ?? `请求失败（${response.status}）`)
}

function errorIn(text: string): string | undefined {
  try {
    const { error } = JSON.parse(text) as { error?: string }
    return error
  } catch {
    return undefined // 不是服务端自己说的，比如反向代理的错误页
  }
}

async function json<T>(response: Promise<Response>): Promise<T> {
  return (await (await response).json()) as T
}

export const login = (password: string) => ask('POST', 'login', { password })
export const logout = () => ask('POST', 'logout')
export const overview = () => json<Overview>(ask('GET', 'overview'))
export const create = (body: NewSession) => json<Created>(ask('POST', 'sessions', body))
export const send = (id: string, body: Say) => ask('POST', `sessions/${id}/messages`, body)
export const stop = (id: string) => ask('POST', `sessions/${id}/stop`)
export const retry = (id: string) => ask('POST', `sessions/${id}/retry`)
export const issues = () => json<Issues>(ask('GET', 'issues'))
export const issue = (id: number) => json<IssueDetail>(ask('GET', `issues/${id}`))
export const createIssue = (body: NewIssue) => json<IssueCreated>(ask('POST', 'issues', body))
export const actOnIssue = (id: number, action: IssueAction) => ask('POST', `issues/${id}`, action)
export const triggers = () => json<Trigger[]>(ask('GET', 'triggers'))
export const createTrigger = (body: NewTrigger) => ask('POST', 'triggers', body)
export const actOnTrigger = (id: string, action: TriggerAction) => json<TriggerDone>(ask('POST', `triggers/${id}`, action))
export const events = (session: string | null) =>
  new EventSource(session === null ? '/api/events' : `/api/events?session=${session}`)

// ---- 管理 ----

const q = encodeURIComponent
export const agents = () => json<AgentSummary[]>(ask('GET', 'agents'))
export const agent = (id: string) => json<AgentDetail>(ask('GET', `agents/${q(id)}`))
export const agentChoices = () => json<AgentChoices>(ask('GET', 'agents/choices'))
export const previewAgent = (draft: AccessDraft) => json<Access>(ask('POST', 'agents/preview', draft))
export const createAgent = (body: NewAgent) => json<Created>(ask('POST', 'agents', body))
export const actOnAgent = (id: string, action: AgentAction) => ask('POST', `agents/${q(id)}`, action)
export const roles = () => json<RoleDetail[]>(ask('GET', 'roles'))
export const previewRole = (draft: NewRole) => json<Access>(ask('POST', 'roles/preview', draft))
export const createRole = (body: NewRole) => ask('POST', 'roles', body)
export const actOnRole = (name: string, action: RoleAction) => ask('POST', `roles/${q(name)}`, action)
export const resources = () => json<Resources>(ask('GET', 'resources'))
export const resource = (at: string) => json<ResourceText>(ask('GET', `resource?at=${q(at)}`))
export const actOnResource = (action: ResourceAction) => ask('POST', 'resource', action)
export const upload = (at: string, file: File, version: string | null) =>
  ask('POST', `resource/upload?at=${q(at)}${version === null ? '' : `&version=${version}`}`, file)
/** 原样的内容，不安全的只给下载。 */
export const rawResource = (at: string) => `/api/resource/raw?at=${q(at)}`
export const skill = (name: string) => json<SkillDetail>(ask('GET', `skills/${q(name)}`))
export const createSecret = (body: NewSecret) => ask('POST', 'secrets', body)
export const actOnSecret = (name: string, action: SecretAction) => ask('POST', `secrets/${q(name)}`, action)
export const folder = (agent: string, path: string) => json<Folder>(ask('GET', `agents/${q(agent)}/files?path=${q(path)}`))
export const rawFile = (agent: string, path: string, download = false) => `/api/agents/${q(agent)}/file?path=${q(path)}${download ? '&download=true' : ''}`
export const sites = () => json<AgentSites[]>(ask('GET', 'sites'))
export const siteLink = (body: SiteShare) => json<SiteLink>(ask('POST', 'sites/link', body))
export const clients = () => json<ClientMachine[]>(ask('GET', 'clients'))
export const createClient = (body: NewClient) => json<ClientToken>(ask('POST', 'clients', body))
export const removeClient = (id: string) => ask('POST', `clients/${q(id)}/remove`)

const PEEK = 256 << 10

/** 取一个文件的开头当文字看；不是文字就是 null。`more`：后面还有。 */
export async function peek(url: string): Promise<{ text: string | null; more: boolean }> {
  const response = await fetch(url, { headers: { range: `bytes=0-${PEEK - 1}` } })
  if (response.status === 416) return { text: '', more: false } // 空文件
  await check(response)
  const bytes = await response.arrayBuffer()
  const total = Number(response.headers.get('content-range')?.split('/')[1] ?? bytes.byteLength)
  try {
    // 末尾可能正好切在一个字中间
    const text = new TextDecoder('utf-8', { fatal: true }).decode(bytes, { stream: true })
    return { text: text.includes('\0') ? null : text, more: total > bytes.byteLength }
  } catch {
    return { text: null, more: false }
  }
}
