import { useCallback, useState } from 'react'

import type { Choice, FileRef } from '../api/reader'

/** Unsent content stays on this phone and survives reloads and failed sends. */
export type Draft = {
  text: string
  files: FileRef[]
  /** The send whose outcome is not known yet. Sending the same content again reuses its identity. */
  pending?: { operation: string; signature: string }
}
/** The one chat that does not exist on the Mac until its first message. */
export type NewChat = { id: string; project: string | null; choice: Choice | null }

const prefix = 'smaller-talk:draft:'
const newChatKey = 'smaller-talk:new-chat'
const memory = new Map<string, unknown>()

function read<T>(key: string): T | null {
  try {
    const stored = localStorage.getItem(key)
    if (stored) return JSON.parse(stored) as T
  } catch {
    // Fall back to this tab when storage is unavailable.
  }
  return (memory.get(key) as T | undefined) ?? null
}

function write(key: string, value: unknown) {
  if (value === null) memory.delete(key)
  else memory.set(key, value)
  try {
    if (value === null) localStorage.removeItem(key)
    else localStorage.setItem(key, JSON.stringify(value))
  } catch {
    // The draft still works while this tab is open.
  }
}

const empty: Draft = { text: '', files: [] }
export const readDraft = (chat: string) => read<Draft>(prefix + chat) ?? empty
export const writeDraft = (chat: string, draft: Draft) =>
  write(prefix + chat, draft.text || draft.files.length || draft.pending ? draft : null)

export function useDraft(chat: string) {
  const [draft, setDraft] = useState(() => readDraft(chat))
  const change = useCallback(
    (update: (old: Draft) => Draft) => {
      // Storage is the source of truth, so a send that finishes after navigation still applies.
      const next = update(readDraft(chat))
      writeDraft(chat, next)
      setDraft(next)
    },
    [chat],
  )
  return [draft, change] as const
}

export const readNewChat = () => read<NewChat>(newChatKey)
export const writeNewChat = (chat: NewChat | null) => write(newChatKey, chat)

/** Forget everything typed on this phone, as when it is no longer paired. */
export function clearDrafts() {
  memory.clear()
  try {
    for (const key of Object.keys(localStorage))
      if (key.startsWith(prefix) || key === newChatKey) localStorage.removeItem(key)
  } catch {
    // Nothing was stored.
  }
}
