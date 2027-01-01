import type {
  AnswerCard,
  Created,
  File as Stored,
  Device,
  FoundSessions,
  Histories,
  IssueAction,
  IssueCreated,
  IssueDetail,
  Issues,
  McpAction,
  McpFound,
  McpServer,
  McpTry,
  Models,
  NewIssue,
  NewMcpServer,
  NewSession,
  NewTrigger,
  Notice,
  Overview,
  PushKey,
  ReadNotices,
  Say,
  Speech,
  Trigger,
  TriggerAction,
  TriggerDone,
  UsageReport,
  Voice,
} from './types'

export class ApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message)
  }
}

/** 浏览器这边做不成，message 是给人看的。 */
export class Unable extends Error {}

/** 给人看的原因。 */
export const reason = (e: unknown) => (e instanceof ApiError || e instanceof Unable ? e.message : '连不上服务端')

function ask(method: 'GET' | 'POST' | 'DELETE', path: string, body?: unknown): Promise<Response> {
  return body === undefined ? request(path, { method }) : request(path, { method, headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) })
}

const request = async (path: string, init: RequestInit) => checked(await fetch(`/api/${path}`, init))

async function checked(response: Response): Promise<Response> {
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

/** 空的不写。 */
const query = (fields: Record<string, string | number | undefined>) =>
  new URLSearchParams(Object.entries(fields).flatMap(([key, value]) => (value === undefined || value === '' ? [] : [[key, `${value}`]])))

export const login = (password: string) => ask('POST', 'login', { password })
export const logout = () => ask('POST', 'logout')
export const overview = () => json<Overview>(ask('GET', 'overview'))
export const create = (body: NewSession) => json<Created>(ask('POST', 'sessions', body))
export const send = (id: string, body: Say) => ask('POST', `sessions/${id}/messages`, body)
export const stop = (id: string) => ask('POST', `sessions/${id}/stop`)
export const answer = (id: string, body: AnswerCard) => ask('POST', `sessions/${id}/answer`, body)
export const compact = (id: string) => ask('POST', `sessions/${id}/compact`)
export const remove = (id: string) => ask('DELETE', `sessions/${id}`)
export const upload = (file: File) =>
  json<Stored>(fetch(`/api/files?name=${encodeURIComponent(file.name)}`, { method: 'POST', body: file }).then(checked))
export const retry = (id: string) => ask('POST', `sessions/${id}/retry`)
export const issues = () => json<Issues>(ask('GET', 'issues'))
export const issue = (id: number) => json<IssueDetail>(ask('GET', `issues/${id}`))
export const createIssue = (body: NewIssue) => json<IssueCreated>(ask('POST', 'issues', body))
export const actOnIssue = (id: number, action: IssueAction) => ask('POST', `issues/${id}`, action)
export const triggers = () => json<Trigger[]>(ask('GET', 'triggers'))
export const createTrigger = (body: NewTrigger) => ask('POST', 'triggers', body)
export const actOnTrigger = (id: string, action: TriggerAction) => json<TriggerDone>(ask('POST', `triggers/${id}`, action))
export const notices = () => json<Notice[]>(ask('GET', 'notices'))
export const readNotices = (which: ReadNotices) => ask('POST', 'notices/read', which)
export const pushKey = () => json<PushKey>(ask('GET', 'push/key'))
export const registerDevice = (device: Device) => ask('POST', 'push/devices', device)
export const testPush = () => ask('POST', 'push/test')
export type HistoryFilter = { q?: string; agent?: string; importance?: string; limit: number }
export const history = (filter: HistoryFilter) => json<Histories>(ask('GET', `history?${query(filter)}`))
export const usage = (days: number) => json<UsageReport>(ask('GET', `usage?${query({ days })}`))
export const findSessions = (q: string) => json<FoundSessions>(ask('GET', `sessions?${query({ q })}`))
export const models = () => json<Models>(ask('GET', 'models'))
export const mcpServers = () => json<McpServer[]>(ask('GET', 'mcp'))
export const createMcp = (body: NewMcpServer) => ask('POST', 'mcp', body)
export const actOnMcp = (name: string, action: McpAction) => ask('POST', `mcp/${name}`, action)
export const tryMcp = (name: string, body: McpTry) => json<McpFound>(ask('POST', `mcp/${name}/try`, body))
export const voice = () => json<Voice>(ask('GET', 'transcribe'))
/** 录音自己带着 content-type。 */
export const transcribe = (audio: Blob) => json<Speech>(request('transcribe', { method: 'POST', body: audio }))
export const events = (session: string | null) =>
  new EventSource(session === null ? '/api/events' : `/api/events?session=${session}`)
