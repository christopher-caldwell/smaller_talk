import type { Chat } from '../api/reader'

/** The `project` value of the archived-chats view. */
export const archivedProject = 'archived'

const key = 'smaller-talk:read-replies'
type ReadReplies = Record<string, string | null>
let current: ReadReplies | null = null

export function readReplies(): ReadReplies | null {
  try {
    const stored = localStorage.getItem(key)
    if (stored) return JSON.parse(stored) as ReadReplies
  } catch {
    // Reading still works when the browser disallows persistent storage.
  }
  return current
}

function saveReadReplies(replies: ReadReplies) {
  current = replies
  try {
    localStorage.setItem(key, JSON.stringify(replies))
  } catch {
    // Keep the read state in this tab when storage is unavailable.
  }
}

export function rememberFirstOverview(chats: Chat[]) {
  if (readReplies() === null && chats.some((chat) => chat.lastReply !== undefined)) {
    saveReadReplies(Object.fromEntries(chats.map((chat) => [chat.id, chat.lastReply ?? null])))
  }
}

export function markReplyRead(chat: string, reply: string | null) {
  const replies = readReplies()
  if (replies && replies[chat] !== reply) saveReadReplies({ ...replies, [chat]: reply })
}
