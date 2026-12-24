import { useMutation, useQueryClient } from '@tanstack/react-query'
import { type FC, memo, useLayoutEffect, useRef, useState } from 'react'

import {
  continuation,
  type Detail,
  historyPage,
  type Message,
  type Page,
  type Segment,
  setSession,
} from '../api/reader'

type MessageProps = { chat: string; message: Message }
const Reply = memo(function Reply({ chat, message }: MessageProps) {
  const client = useQueryClient()
  const [rest, setRest] = useState('')
  const [offset, setOffset] = useState(message.more)
  const more = useMutation({
    mutationFn: (offset: number) => continuation(chat, message.id, offset),
    onSuccess: (part) => {
      setRest((text) => text + part.text)
      setOffset(part.more)
    },
    onError: (error) => {
      if (error.message === '401') setSession(client, false)
    },
  })
  const assistant = message.role === 'assistant'
  // Only the Mac's sanitized Markdown renderer supplies HTML. User and live text stay plain.
  const html = message.html?.replaceAll('<a href=', '<a target="_blank" rel="noopener noreferrer" href=') ?? ''
  return (
    <li className={message.role} data-id={message.id}>
      <p className="who">{assistant ? 'Reply' : 'You'}</p>
      {assistant ? (
        <div className="body" dangerouslySetInnerHTML={{ __html: html }} />
      ) : (
        <div className="body">{message.text}</div>
      )}
      {rest ? <p className="rest">{rest}</p> : null}
      {offset ? (
        <button disabled={more.isPending} onClick={() => more.mutate(offset)}>
          {more.isError ? 'Retry loading more' : 'Show more'}
        </button>
      ) : null}
    </li>
  )
})
type Props = { chat: string; detail: Detail; history: Page; live?: Segment; timing?: string }
export const Conversation: FC<Props> = ({ chat, detail, history, live, timing }) => {
  const viewport = useRef<HTMLElement>(null)
  const client = useQueryClient()
  const [previous, setPrevious] = useState<Message[]>([])
  const [cursor, setCursor] = useState(history.older)
  const anchor = useRef<number | null>(null)
  const follow = useRef(true)
  const pages = useMutation({
    mutationFn: (cursor: NonNullable<Page['older']>) => historyPage(chat, cursor),
    onSuccess: (page) => {
      anchor.current = viewport.current?.scrollHeight ?? null
      setCursor(page.older)
      setPrevious((old) => [...page.messages, ...old])
    },
    onError: (error) => {
      if (error.message === '401') setSession(client, false)
    },
  })
  useLayoutEffect(() => {
    const pane = viewport.current
    if (!pane) return
    if (anchor.current !== null) {
      pane.scrollTop += pane.scrollHeight - anchor.current
      anchor.current = null
    } else if (follow.current) pane.scrollTop = pane.scrollHeight
  }, [history, live, previous])
  return (
    <main
      id="chat"
      ref={viewport}
      onScroll={({ currentTarget: pane }) => {
        follow.current = pane.clientHeight + pane.scrollTop >= pane.scrollHeight - 80
      }}
    >
      {cursor ? (
        <button id="older" disabled={pages.isPending} onClick={() => pages.mutate(cursor)}>
          {pages.isError ? 'Retry loading history' : 'Load older messages'}
        </button>
      ) : null}
      <ol id="messages">
        {[...previous, ...history.messages].map((message) => (
          <Reply key={message.id} chat={chat} message={message} />
        ))}
      </ol>
      {live ? (
        <article id="live" className="assistant">
          <p className="who">Writing…</p>
          <p className="text">{live.text}</p>
        </article>
      ) : null}
      {live?.truncated ? <p id="truncated">The rest of this reply is on your Mac until it is saved.</p> : null}
      <div id="pending">
        {detail.pending.map((card, i) => (
          <div key={i} className="card">
            <p className="who">Continue on Mac</p>
            <p>{card.title}</p>
            {card.questions.map((question, j) => (
              <div key={j}>
                <p>{question.prompt}</p>
                {question.options.map((option, k) => (
                  <p key={k} className="who">
                    • {option}
                  </p>
                ))}
              </div>
            ))}
          </div>
        ))}
      </div>
      {detail.paused ? <p id="paused">{detail.paused}</p> : null}
      {timing ? <footer id="timing">{timing}</footer> : null}
    </main>
  )
}
