import { type QueryClient, queryOptions } from '@tanstack/react-query'

export type Chat = {
  id: string
  title: string
  project: string | null
  parent?: string | null
  updatedAt?: number
  status: string
  queued: number
  attention: boolean
  lastReply?: string | null
}
export type Overview = { projects: { id: string; name: string }[]; chats: Chat[] }
export type Detail = Pick<Chat, 'title' | 'status' | 'queued' | 'lastReply' | 'updatedAt'> & {
  project?: string | null
  paused: string | null
  pending: { title: string; questions: { prompt: string; options: string[] }[] }[]
}
export type Cursor = { at: number; id: string }
export type Message = Cursor & { role: 'assistant' | 'user'; text?: string; html?: string; more: number | null }
export type Page = { messages: Message[]; older: Cursor | null }
export type Segment = { id: string; generation: number; from: number; text: string; truncated: boolean }

export type Access = 'supervised' | 'accept_edits' | 'auto' | 'full_access'
export type Choice = {
  /** A provider key from the Mac's model list. */
  provider: string
  model: string
  effort: string | null
  plan: boolean
  permission?: Access
}
export type Models = {
  providers: {
    provider: Choice['provider']
    label: string
    planMode: boolean
    models: { id: string; label: string; efforts: string[]; defaultEffort: string | null; images: boolean }[]
  }[]
  default: Choice | null
  access?: {
    provider: Choice['provider']
    defaultLabel: string
    options: { id: Access; label: string; description: string }[]
  }[]
}
export type FileRef = { id: string; name: string; size: number; image: boolean }
export type Card = {
  token: number
  title: string
  kind: 'approval' | 'questions' | 'plan' | 'link' | 'form'
  macOnly: boolean
  deferred: boolean
  explanation?: string | null
  fields?: { label: string; value: string }[]
  arguments?: string
  allow?: string
  chatPreview?: { title: string; brief: string; provider: string | null; model: string | null } | null
  questions?: { id: string; prompt: string; options: string[]; multiple?: boolean }[]
  html?: string
}
export type Queued = { id: string; text: string; files: string[]; state: string; error: string | null }
export type Control = {
  project: string | null
  choice: Choice
  permission: string
  attempt: string | null
  busy: boolean
  stopping: boolean
  steer: boolean
  paused: boolean
  queue: Queued[]
  cards: Card[]
}
export type Manage = {
  projects: { id: string; name: string; folder: string | null }[]
  archived: { id: string; title: string; project: string | null }[]
}
export type Update = {
  list?: Overview
  manage?: Manage
  state?: Detail
  control?: Control
  history?: Page & { reset: boolean }
  live?: Segment | null
}

/** `false` until this browser is paired; `control` once the Mac owner allowed chat control. */
export const session = queryOptions({
  queryKey: ['session'],
  queryFn: async ({ signal }): Promise<false | { control: boolean }> => {
    const response = await fetch('/api/session', { signal })
    if (response.status === 401) return false
    if (!response.ok) throw Error()
    const body = (await response.json()) as { control?: boolean }
    return { control: body.control === true }
  },
  staleTime: Infinity,
})

export const setSession = (client: QueryClient, paired: boolean) => {
  client.setQueryData(session.queryKey, paired ? { control: false } : false)
  if (paired) void client.invalidateQueries({ queryKey: session.queryKey })
}

/** `status` is 0 when no answer arrived, so the outcome of a write is unknown. */
export class RequestError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message)
  }
}

export const request = async <T>(path: string, init?: RequestInit): Promise<T> => {
  let response: Response
  try {
    response = await fetch(path, init)
  } catch {
    throw new RequestError(0, 'No answer from your Mac. Check the connection.')
  }
  if (!response.ok) {
    const body = (await response.json().catch(() => null)) as { error?: string } | null
    throw new RequestError(response.status, body?.error ?? `Request failed (${response.status}).`)
  }
  return response.json()
}
export const post = (body: object) => ({
  method: 'POST',
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
})
export const pair = (code: string) => request<{ confirmation: string }>('/api/pair', post({ code }))
export const approval = (signal: AbortSignal) =>
  request<{ state: 'waiting' | 'approved' | 'gone' }>('/api/pair/status', { ...post({}), signal })
export const historyPage = (chat: string, cursor: Cursor) =>
  request<Page>(`/api/chats/${chat}/history?at=${cursor.at}&id=${cursor.id}`)
export const continuation = (chat: string, id: string, offset: number, markdown: boolean) =>
  request<{ text: string; html?: string | null; more: number | null }>(
    `/api/chats/${chat}/messages/${id}?offset=${offset}&markdown=${markdown}`,
  )
