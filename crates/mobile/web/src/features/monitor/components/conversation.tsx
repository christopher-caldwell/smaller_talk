import { Button, UnstyledButton } from '@mantine/core'
import { useClipboard } from '@mantine/hooks'
import { IconArrowDown, IconCheck, IconCopy, IconDeviceLaptop, IconFile } from '@tabler/icons-react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { type FC, memo, type ReactNode, useEffect, useLayoutEffect, useRef, useState } from 'react'

import { chatFiles, fileUrl } from '../api/control'
import {
  continuation,
  type Control,
  type Detail,
  type FileRef,
  historyPage,
  type Message,
  type Page,
  type Segment,
  setSession,
} from '../api/reader'
import { Request } from './request'

type MessageProps = { chat: string; message: Message; files?: FileRef[]; found: boolean }
const Reply = memo(function Reply({ chat, message, files, found }: MessageProps) {
  const client = useQueryClient()
  const [rest, setRest] = useState('')
  const [offset, setOffset] = useState(message.more)
  const body = useRef<HTMLDivElement>(null)
  const clipboard = useClipboard()
  const more = useMutation({
    mutationFn: (offset: number) => continuation(chat, message.id, offset),
    onSuccess: (part) => {
      setRest((text) => text + part.text)
      setOffset(part.more)
    },
    onError: (error) => {
      if ((error as { status?: number }).status === 401) setSession(client, false)
    },
  })
  const assistant = message.role === 'assistant'
  // Only the Mac's sanitized Markdown renderer supplies HTML. User and live text stay plain.
  const html = message.html?.replaceAll('<a href=', '<a target="_blank" rel="noopener noreferrer" href=') ?? ''
  return (
    <li className={found ? `${message.role} found` : message.role} data-id={message.id}>
      <p className="screen-reader-only">{assistant ? 'Reply' : 'You'}</p>
      {assistant ? (
        <div ref={body} className="body" dangerouslySetInnerHTML={{ __html: html }} />
      ) : (
        <div className="body">{message.text}</div>
      )}
      {rest ? <p className="rest">{rest}</p> : null}
      {files?.length ? (
        <ul className="message-files" aria-label="Attached files">
          {files.map((file) => (
            <li key={file.id}>
              <a href={fileUrl(chat, file.id)} target="_blank" rel="noopener">
                {file.image ? (
                  <img src={fileUrl(chat, file.id)} alt={file.name} />
                ) : (
                  <>
                    <IconFile size={18} aria-hidden="true" />
                    {file.name}
                  </>
                )}
              </a>
            </li>
          ))}
        </ul>
      ) : null}
      {offset ? (
        <Button className="reader-button quiet-button" disabled={more.isPending} onClick={() => more.mutate(offset)}>
          {more.isError ? 'Retry loading more' : 'Show more'}
        </Button>
      ) : null}
      {assistant && !offset ? (
        <div className="reply-actions">
          <UnstyledButton
            className="copy-reply"
            aria-label="Copy reply"
            onClick={() => clipboard.copy([body.current?.innerText, rest].filter(Boolean).join('\n\n'))}
          >
            {clipboard.copied ? <IconCheck size={18} aria-hidden="true" /> : <IconCopy size={18} aria-hidden="true" />}
          </UnstyledButton>
          <span className="screen-reader-only" role="status">
            {clipboard.copied ? 'Copied' : ''}
          </span>
          {clipboard.error ? <span role="status">Couldn’t copy reply.</span> : null}
        </div>
      ) : null}
    </li>
  )
})

type Props = {
  chat: string
  detail: Detail
  history: Page
  live?: Segment
  timing?: string
  /** Present for a phone with chat control on a saved chat. */
  control?: Control
  files?: boolean
  /** A message to jump to, such as a search result. */
  target?: string
  /** Composer and queue. Without it the screen is read-only. */
  dock?: ReactNode
  readOnly?: string
}
export const Conversation: FC<Props> = (props) => {
  const { chat, detail, history, live, timing, control, target, dock } = props
  const viewport = useRef<HTMLElement>(null)
  const transcript = useRef<HTMLDivElement>(null)
  const client = useQueryClient()
  const [previous, setPrevious] = useState<Message[]>([])
  const [cursor, setCursor] = useState(history.older)
  const anchor = useRef<number | null>(null)
  const follow = useRef(!target)
  const jumped = useRef(false)
  const [canJump, setCanJump] = useState(false)
  const seen = new Set(history.messages.map(({ id }) => id))
  const messages = [...previous.filter(({ id }) => !seen.has(id)), ...history.messages]
  const newest = messages.at(-1)?.id
  const files = useQuery({
    queryKey: ['files', chat, newest],
    queryFn: () => chatFiles(chat),
    enabled: !!props.files,
    placeholderData: (old) => old,
  })
  const cards = control ? control.cards : []
  const isEmpty = !messages.length && !live && !cards.length && !detail.pending.length
  const pages = useMutation({
    mutationFn: (cursor: NonNullable<Page['older']>) => historyPage(chat, cursor),
    onSuccess: (page) => {
      anchor.current = viewport.current?.scrollHeight ?? null
      setCursor(page.older)
      setPrevious((old) => [...page.messages, ...old])
    },
    onError: (error) => {
      if ((error as { status?: number }).status === 401) setSession(client, false)
    },
  })
  const hasTarget = !!target && messages.some(({ id }) => id === target)
  const { mutate: loadOlder, isPending: loadingOlder, isError: olderFailed } = pages
  useEffect(() => {
    if (!target || hasTarget || !cursor || loadingOlder || olderFailed) return
    loadOlder(cursor)
  }, [target, hasTarget, cursor, loadingOlder, olderFailed, loadOlder])
  useLayoutEffect(() => {
    const pane = viewport.current
    const content = transcript.current
    if (!pane || !content) return
    const followLatest = () => {
      if (follow.current) pane.scrollTop = pane.scrollHeight
    }
    followLatest()
    const observer = new ResizeObserver(followLatest)
    observer.observe(pane)
    observer.observe(content)
    return () => observer.disconnect()
  }, [])
  useLayoutEffect(() => {
    const pane = viewport.current
    if (!pane || anchor.current === null) return
    pane.scrollTop += pane.scrollHeight - anchor.current
    anchor.current = null
  }, [previous])
  useLayoutEffect(() => {
    if (!hasTarget || jumped.current) return
    jumped.current = true
    follow.current = false
    viewport.current?.querySelector(`[data-id="${CSS.escape(target!)}"]`)?.scrollIntoView({ block: 'start' })
  }, [hasTarget, target])
  function jumpToLatest() {
    follow.current = true
    setCanJump(false)
    const pane = viewport.current
    if (pane) {
      pane.scrollTop = pane.scrollHeight
      pane.focus({ preventScroll: true })
    }
  }
  const latest = canJump ? (
    <UnstyledButton className="latest-button" onClick={jumpToLatest}>
      <IconArrowDown size={14} aria-hidden="true" /> Latest
    </UnstyledButton>
  ) : null
  return (
    <div className="conversation-view">
      <main
        id="chat"
        ref={viewport}
        tabIndex={-1}
        onScroll={({ currentTarget: pane }) => {
          follow.current = pane.clientHeight + pane.scrollTop >= pane.scrollHeight - 80
          setCanJump(!follow.current)
        }}
      >
        <div className="transcript" ref={transcript}>
          {cursor ? (
            <Button
              id="older"
              className="reader-button quiet-button"
              disabled={pages.isPending}
              onClick={() => pages.mutate(cursor)}
            >
              {pages.isError ? 'Retry loading history' : 'Load older messages'}
            </Button>
          ) : null}
          {isEmpty ? <p className="empty-chat">No messages yet.</p> : null}
          {messages.length ? (
            <ol id="messages" role="list" aria-label="Messages">
              {messages.map((message) => (
                <Reply
                  key={message.id}
                  chat={chat}
                  message={message}
                  found={message.id === target}
                  files={files.data?.files.filter((file) => file.message === message.id)}
                />
              ))}
            </ol>
          ) : null}
          {live ? (
            <article id="live" className="assistant">
              <p className="who">Writing…</p>
              <p className="text">{live.text}</p>
            </article>
          ) : null}
          {live?.truncated ? <p id="truncated">The rest of this reply is on your Mac until it is saved.</p> : null}
          <div id="pending">
            {control
              ? cards.map((card) => <Request key={card.token} chat={chat} card={card} />)
              : detail.pending.map((card, i) => (
                  <div key={i} className="card">
                    <p className="who">Continue on Mac</p>
                    <p>{card.title}</p>
                    {card.questions.map((question, j) => (
                      <div key={j}>
                        <p>{question.prompt}</p>
                        {question.options.length ? (
                          <ul className="pending-options">
                            {question.options.map((option, k) => (
                              <li key={k}>{option}</li>
                            ))}
                          </ul>
                        ) : null}
                      </div>
                    ))}
                  </div>
                ))}
          </div>
          {detail.paused ? <p id="paused">{detail.paused}</p> : null}
          {timing ? <footer id="timing">{timing}</footer> : null}
        </div>
      </main>
      <footer className={dock ? 'conversation-footer preview-dock' : 'conversation-footer'}>
        {dock ? (
          <div className="conversation-footer-inner preview-footer">
            {latest}
            {dock}
          </div>
        ) : (
          <div className="conversation-footer-inner">
            <IconDeviceLaptop size={17} aria-hidden="true" />
            <span>{props.readOnly ?? 'Read-only on this device'}</span>
            {latest}
          </div>
        )}
      </footer>
    </div>
  )
}
