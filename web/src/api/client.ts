import type { Created, NewSession, Overview, Say } from './types'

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
  const response = await fetch(`/api/${path}`, {
    method,
    headers: body === undefined ? {} : { 'content-type': 'application/json' },
    body: body === undefined ? null : JSON.stringify(body),
  })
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

export const login = (password: string) => ask('POST', 'login', { password })
export const logout = () => ask('POST', 'logout')
export const overview = async () => (await (await ask('GET', 'overview')).json()) as Overview
export const create = async (body: NewSession) => (await (await ask('POST', 'sessions', body)).json()) as Created
export const send = (id: string, body: Say) => ask('POST', `sessions/${id}/messages`, body)
export const stop = (id: string) => ask('POST', `sessions/${id}/stop`)
export const retry = (id: string) => ask('POST', `sessions/${id}/retry`)
export const events = (session: string | null) =>
  new EventSource(session === null ? '/api/events' : `/api/events?session=${session}`)
