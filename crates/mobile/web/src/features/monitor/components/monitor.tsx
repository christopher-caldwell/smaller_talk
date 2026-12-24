import { Link } from '@tanstack/react-router'
import type { FC } from 'react'

import type { Overview } from '../api/reader'
import { useMonitor } from '../hooks/use_monitor'
import { Conversation } from './conversation'

const labels: Record<string, string> = {
  idle: 'Idle',
  starting: 'Starting…',
  connecting: 'Connecting tools…',
  working: 'Working…',
  thinking: 'Thinking…',
  responding: 'Responding…',
  compacting: 'Compacting…',
  waiting: 'Waiting for you on the Mac',
  stopping: 'Stopping…',
  paused: 'Queue paused',
  failed: 'The last response failed',
  stopped: 'The last response was stopped',
}
const describe = (item: { status: string; queued: number; attention?: boolean }) =>
  [labels[item.status], item.queued ? `${item.queued} queued` : '', item.attention ? 'Needs you' : '']
    .filter(Boolean)
    .join(' · ')
const ChatList: FC<Overview> = ({ projects, chats }) => {
  if (!chats.length) return <p>No chats yet.</p>
  return (
    <section id="list">
      {[...projects, { id: null, name: 'No project' }].map((group) => {
        const rows = chats.filter((chat) => chat.project === group.id)
        if (!rows.length) return null
        return (
          <section key={group.id ?? 'none'}>
            <h2>{group.name}</h2>
            {rows.map((chat) => (
              <Link
                key={chat.id}
                className={chat.attention ? 'row attention' : 'row'}
                to="/chats/$chatId"
                params={{ chatId: chat.id }}
                search={(prev) => ({ timing: prev.timing })}
              >
                {chat.title}
                <small>{describe(chat)}</small>
              </Link>
            ))}
          </section>
        )
      })}
    </section>
  )
}
type Props = { chat?: string; timing?: boolean }
export const Monitor: FC<Props> = ({ chat, timing }) => {
  const { screen, status } = useMonitor(chat, timing)
  const detail = screen.state
  const description = detail ? describe(detail) : ''
  return (
    <div className="reader">
      <header>
        {chat ? (
          <Link id="back" to="/" search={(prev) => ({ timing: prev.timing })} replace>
            <span aria-hidden="true">‹</span> Chats
          </Link>
        ) : null}
        <h1 id="title">{detail?.title ?? 'Smaller Talk'}</h1>
        <p id="status" role="status">
          {status || description}
        </p>
      </header>
      {chat && detail && screen.history ? (
        <Conversation
          key={screen.revision}
          chat={chat}
          detail={detail}
          history={screen.history}
          live={screen.live}
          timing={screen.timing}
        />
      ) : (
        <main>{screen.list ? <ChatList {...screen.list} /> : null}</main>
      )}
    </div>
  )
}
