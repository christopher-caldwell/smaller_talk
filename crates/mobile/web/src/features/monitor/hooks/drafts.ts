import { useCallback, useEffect, useRef, useState } from 'react'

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
const pendingDrafts = new Map<string, { draft: Draft; timer: number }>()
const draftSaveDelay = 300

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
export const readDraft = (chat: string) => pendingDrafts.get(chat)?.draft ?? read<Draft>(prefix + chat) ?? empty

function cancelDraftSave(chat: string) {
  const pending = pendingDrafts.get(chat)
  if (!pending) return
  window.clearTimeout(pending.timer)
  pendingDrafts.delete(chat)
}

export const writeDraft = (chat: string, draft: Draft) => {
  cancelDraftSave(chat)
  write(prefix + chat, draft.text || draft.files.length || draft.pending ? draft : null)
}

function flushDraft(chat: string) {
  const pending = pendingDrafts.get(chat)
  if (pending) writeDraft(chat, pending.draft)
}

export function useDraft(chat: string) {
  const [draft, setDraft] = useState(() => readDraft(chat))
  const current = useRef(draft)
  const [hasText, setHasText] = useState(() => !!draft.text.trim())
  useEffect(() => {
    const flush = () => flushDraft(chat)
    const flushWhenHidden = () => {
      if (document.hidden) flush()
    }
    window.addEventListener('pagehide', flush)
    document.addEventListener('visibilitychange', flushWhenHidden)
    return () => {
      window.removeEventListener('pagehide', flush)
      document.removeEventListener('visibilitychange', flushWhenHidden)
      flush()
    }
  }, [chat])
  const change = useCallback(
    (update: (old: Draft) => Draft) => {
      const next = update(readDraft(chat))
      current.current = next
      writeDraft(chat, next)
      setHasText(!!next.text.trim())
      setDraft(next)
    },
    [chat],
  )
  const changeText = useCallback(
    (text: string) => {
      const previous = current.current
      const next = { ...previous, text }
      current.current = next
      cancelDraftSave(chat)
      pendingDrafts.set(chat, { draft: next, timer: window.setTimeout(() => flushDraft(chat), draftSaveDelay) })
      // The browser owns typed text. React only needs to know whether Send is available.
      const nextHasText = !!text.trim()
      if (nextHasText !== !!previous.text.trim()) setHasText(nextHasText)
    },
    [chat],
  )
  return { draft, hasText, change, changeText }
}

export const readNewChat = () => read<NewChat>(newChatKey)
export const writeNewChat = (chat: NewChat | null) => write(newChatKey, chat)

/** Forget everything typed on this phone, as when it is no longer paired. */
export function clearDrafts() {
  for (const chat of pendingDrafts.keys()) cancelDraftSave(chat)
  memory.clear()
  try {
    for (const key of Object.keys(localStorage))
      if (key.startsWith(prefix) || key === newChatKey) localStorage.removeItem(key)
  } catch {
    // Nothing was stored.
  }
}
