import { type QueryClient, queryOptions } from '@tanstack/react-query'

export type Chat = {
  id: string
  title: string
  project: string | null
  status: string
  queued: number
  attention: boolean
}
export type Overview = { projects: { id: string; name: string }[]; chats: Chat[] }
export type Detail = Pick<Chat, 'title' | 'status' | 'queued'> & {
  paused: string | null
  pending: { title: string; questions: { prompt: string; options: string[] }[] }[]
}
export type Cursor = { at: number; id: string }
export type Message = Cursor & { role: 'assistant' | 'user'; text?: string; html?: string; more: number | null }
export type Page = { messages: Message[]; older: Cursor | null }
export type Segment = { id: string; generation: number; from: number; text: string; truncated: boolean }
export type Update = { list?: Overview; state?: Detail; history?: Page & { reset: boolean }; live?: Segment | null }

export const session = queryOptions({
  queryKey: ['session'],
  queryFn: async ({ signal }) => {
    const response = await fetch('/api/session', { signal })
    if (response.status === 401) return false
    if (!response.ok) throw Error()
    return true
  },
  staleTime: Infinity,
})

export const setSession = (client: QueryClient, paired: boolean) => {
  client.setQueryData(session.queryKey, paired)
}

const request = async <T>(path: string, init?: RequestInit): Promise<T> => {
  const response = await fetch(path, init)
  if (!response.ok) throw Error(String(response.status))
  return response.json()
}
const post = (body: object) => ({
  method: 'POST',
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
})
export const pair = (code: string) => request<{ confirmation: string }>('/api/pair', post({ code }))
export const approval = (signal: AbortSignal) =>
  request<{ state: 'waiting' | 'approved' | 'gone' }>('/api/pair/status', { ...post({}), signal })
export const historyPage = (chat: string, cursor: Cursor) =>
  request<Page>(`/api/chats/${chat}/history?at=${cursor.at}&id=${cursor.id}`)
export const continuation = (chat: string, id: string, offset: number) =>
  request<{ text: string; more: number | null }>(`/api/chats/${chat}/messages/${id}?offset=${offset}`)
