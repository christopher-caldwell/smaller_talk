import { type RefObject, useLayoutEffect, useState } from 'react'

import type { Message } from '../api/reader'

const windowAfter = 30
const overscan = '900px 0px'

/** Keep each row's measured footprint while its Markdown is outside the scroll window. */
export function useMessageWindow(viewport: RefObject<HTMLElement | null>, messages: Message[]) {
  const [heights, setHeights] = useState(() => new Map<string, number>())
  const [width, setWidth] = useState<number>()

  useLayoutEffect(() => {
    const pane = viewport.current
    if (!pane) return
    // A width change rewraps text. Re-measure in the new layout before reusing placeholders.
    let previousWidth: number | undefined
    const size = new ResizeObserver(([entry]) => {
      const currentWidth = entry.contentRect.width
      if (previousWidth !== undefined && previousWidth !== currentWidth) {
        setHeights(new Map())
        setWidth(currentWidth)
      }
      previousWidth = currentWidth
    })
    size.observe(pane)
    return () => size.disconnect()
  }, [viewport])

  useLayoutEffect(() => {
    const pane = viewport.current
    if (!pane || messages.length <= windowAfter) return
    const observer = new IntersectionObserver(
      (entries) => {
        const selection = document.getSelection()
        setHeights((old) => {
          let next = old
          for (const entry of entries) {
            const row = entry.target as HTMLElement
            const id = row.dataset.id
            if (!id) continue
            const inUse =
              row.contains(document.activeElement) ||
              (selection && !selection.isCollapsed && selection.containsNode(row, true))
            const height = entry.boundingClientRect.height
            if (entry.isIntersecting || inUse) {
              if (!next.has(id)) continue
              if (next === old) next = new Map(old)
              next.delete(id)
            } else if (height > 0 && next.get(id) !== height) {
              if (next === old) next = new Map(old)
              next.set(id, height)
            }
          }
          return next
        })
      },
      { root: pane, rootMargin: overscan },
    )
    pane.querySelectorAll('#messages > li[data-id]').forEach((row) => observer.observe(row))
    return () => observer.disconnect()
  }, [viewport, messages, width])

  return heights
}
