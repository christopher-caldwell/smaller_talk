import { queryOptions } from '@tanstack/react-query'

import { type Choice, type FileRef, type Manage, type Message, type Models, post, request } from './reader'

export const models = queryOptions({
  queryKey: ['models'],
  queryFn: () => request<Models>('/api/control/models'),
  staleTime: 30000,
})
export const manage = queryOptions({
  queryKey: ['manage'],
  queryFn: () => request<Manage>('/api/control/projects'),
  staleTime: 0,
})

export type Submission = { operation: string; text: string; attachments: string[] }
type SubmissionReply = { ok: true; usage?: { provider: Choice['provider']; label: string; report: string } }
export const startChat = (
  body: Submission & { chat: string; project: string | null; choice?: Choice; usage_provider?: string },
) => request<SubmissionReply>('/api/control/chats', post(body))
export const sendMessage = (chat: string, body: Submission) =>
  request<SubmissionReply>(`/api/control/chats/${chat}/messages`, post(body))

export type ChatAction =
  | { action: 'rename'; title: string }
  | { action: 'assign'; project: string | null }
  | { action: 'archive'; archived: boolean }
  | { action: 'delete' }
  | { action: 'model'; choice: Choice }
  | { action: 'stop'; attempt: string }
  | { action: 'steer'; attempt: string; entry: string }
  | { action: 'remove' | 'retry'; entry: string }
  | { action: 'resume' }
  | { action: 'respond'; token: number; approved: boolean; answers?: Record<string, string[]> }
export const chatAction = (chat: string, body: ChatAction) => request(`/api/control/chats/${chat}/actions`, post(body))
export const takeQueued = (chat: string, entry: string) =>
  request<{ text: string; attachments: FileRef[] }>(
    `/api/control/chats/${chat}/actions`,
    post({ action: 'edit', entry }),
  )

export type ProjectAction =
  | { action: 'create'; id: string; name: string; folder_from: string | null }
  | { action: 'rename'; id: string; name: string }
  | { action: 'remove'; id: string }
export const projectAction = (body: ProjectAction) => request('/api/control/projects', post(body))

export type Hit = {
  chat: string
  title: string
  project: string | null
  message: string | null
  excerpt: string
}
export const search = (text: string, hiddenProjects: string[]) => {
  const query = new URLSearchParams({ q: text })
  if (hiddenProjects.length) query.set('hidden', hiddenProjects.join(','))
  return request<{ hits: Hit[] }>(`/api/control/search?${query}`)
}
export const archivedChat = (chat: string) =>
  request<{ title: string; updatedAt?: number; messages: Message[] }>(`/api/control/archived/${chat}`)
export const chatFiles = (chat: string) =>
  request<{ files: (FileRef & { message: string })[] }>(`/api/control/chats/${chat}/attachments`)
export const fileUrl = (chat: string, file: string) =>
  `/api/control/chats/${chat}/attachments/${encodeURIComponent(file)}`
export const uploadPreviewUrl = (file: string) => `/api/control/attachments/${encodeURIComponent(file)}/preview`
export const uploadFile = (file: File) =>
  request<FileRef>(`/api/control/attachments?name=${encodeURIComponent(file.name || 'file')}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/octet-stream' },
    body: file,
  })
