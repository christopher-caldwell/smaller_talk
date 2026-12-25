import { useQueryClient } from '@tanstack/react-query'
import { useEffect, useState } from 'react'

import type { Control, Detail, Manage, Overview, Page, Segment } from '../api/reader'
import { subscribe } from '../api/stream'
import { rememberFirstOverview } from './read_replies'

type Screen = {
  revision?: number
  list?: Overview
  manage?: Manage
  state?: Detail
  control?: Control
  history?: Page
  live?: Segment
  timing?: string
}
const merge = (previous: Page | undefined, next: Page) => {
  if (!previous) return next
  const entries = new Map(previous.messages.map((message) => [message.id, message]))
  for (const message of next.messages) entries.set(message.id, message)
  const messages = [...entries.values()].sort((a, b) => a.at - b.at || a.id.localeCompare(b.id))
  return { messages, older: previous.older }
}

export const useMonitor = (chat?: string, timing?: boolean, enabled = true) => {
  const client = useQueryClient()
  const [status, setStatus] = useState('Connecting…')
  const [screen, setScreen] = useState<Screen>({})
  useEffect(() => {
    if (!enabled) return
    let current: Screen = {}
    let revision = 0
    let bytes = 0
    const encoder = new TextEncoder()
    let frame = 0
    let updates = 0,
      lastReceipt = 0,
      lastPaint = 0,
      receipt = 0,
      painted = 0,
      long = 0
    const unsubscribe = subscribe(
      client,
      chat,
      (data, reset) => {
        if (reset) current = {}
        if (data.list) {
          rememberFirstOverview(data.list.chats)
          current.list = data.list
        }
        if (data.state) current.state = data.state
        if (data.manage) current.manage = data.manage
        if (data.control) current.control = data.control
        if (data.history) {
          if (data.history.reset) current.revision = ++revision
          current.history = merge(data.history.reset ? undefined : current.history, data.history)
        }
        if (data.live === null) current.live = undefined
        const part = data.live
        if (part) {
          if (!part.from) {
            bytes = 0
            current.live = part
            lastReceipt = lastPaint = 0
          } else {
            const previous = current.live
            if (!previous || previous.id !== part.id || previous.generation !== part.generation || bytes !== part.from)
              return false
            current.live = { ...part, text: previous.text + part.text }
          }
          bytes += encoder.encode(part.text).length
          if (timing) {
            updates++
            const now = performance.now()
            if (lastReceipt) receipt = Math.max(receipt, Math.round(now - lastReceipt))
            lastReceipt = now
          }
        }
        frame ||= requestAnimationFrame(() => {
          frame = 0
          if (timing && lastReceipt > lastPaint) {
            const now = performance.now()
            if (lastPaint) {
              const gap = Math.round(now - lastPaint)
              painted = Math.max(painted, gap)
              if (gap > 200) long++
            }
            lastPaint = now
            current.timing = `${updates} updates · longest gap ${receipt} ms received, ${painted} ms painted · ${long} over 200 ms`
          }
          setScreen({ ...current })
        })
        return true
      },
      setStatus,
    )
    return () => {
      unsubscribe()
      cancelAnimationFrame(frame)
    }
  }, [chat, client, enabled, timing])
  return { screen, status }
}
