import { Button, Menu } from '@mantine/core'
import { IconPencil, IconRefresh, IconSteeringWheel, IconTrash } from '@tabler/icons-react'
import { useMutation } from '@tanstack/react-query'
import type { FC } from 'react'

import { type ChatAction, chatAction, takeQueued } from '../api/control'
import type { Control } from '../api/reader'
import type { Draft } from '../hooks/drafts'
import { ActionMenu } from './controls'

type Props = {
  chat: string
  control: Control
  hasDraft: boolean
  onEdit: (update: (old: Draft) => Draft) => void
}

/** Follow-ups waiting on the Mac. */
export const Queue: FC<Props> = ({ chat, control, hasDraft, onEdit }) => {
  const act = useMutation({ mutationFn: (action: ChatAction) => chatAction(chat, action) })
  const edit = useMutation({
    mutationFn: (entry: string) => takeQueued(chat, entry),
    // The entry is gone from the Mac, so keep it even if something was typed meanwhile.
    onSuccess: (taken) =>
      onEdit((old) => ({
        text: [taken.text, old.text].filter(Boolean).join('\n\n'),
        files: [...taken.attachments, ...old.files],
      })),
  })
  if (!control.queue.length && !control.paused) return null
  const busy = act.isPending || edit.isPending
  const activeAttempt = control.steer && !control.paused ? control.attempt : null
  const uncertain = control.queue.some(({ state }) => state === 'uncertain')
  const failure = act.error?.message ?? edit.error?.message
  return (
    <section className="queue" aria-label="Queued messages">
      {control.queue.map((entry) => {
        const attempt = entry.state === 'pending' ? activeAttempt : null
        const hasActions = entry.state === 'pending' || entry.state === 'failed' || entry.state === 'uncertain'
        return (
          <div key={entry.id} className="queue-entry">
            <div>
              <p>{entry.text || entry.files.join(', ')}</p>
              {entry.error || entry.state !== 'pending' ? <small>{entry.error ?? entry.state}</small> : null}
            </div>
            {hasActions ? (
              <ActionMenu
                label="Queued message actions"
                icon={<IconSteeringWheel size={20} aria-hidden="true" />}
                position="top-end"
                disabled={busy}
              >
                {attempt ? (
                  <Menu.Item
                    leftSection={<IconSteeringWheel size={18} aria-hidden="true" />}
                    onClick={() => act.mutate({ action: 'steer', attempt, entry: entry.id })}
                  >
                    Steer
                  </Menu.Item>
                ) : null}
                {entry.state === 'uncertain' ? (
                  <Menu.Item
                    leftSection={<IconRefresh size={18} aria-hidden="true" />}
                    onClick={() => act.mutate({ action: 'retry', entry: entry.id })}
                  >
                    Retry
                  </Menu.Item>
                ) : null}
                <Menu.Item
                  disabled={hasDraft}
                  leftSection={<IconPencil size={18} aria-hidden="true" />}
                  onClick={() => edit.mutate(entry.id)}
                >
                  Edit
                </Menu.Item>
                <Menu.Item
                  data-destructive
                  leftSection={<IconTrash size={18} aria-hidden="true" />}
                  onClick={() => act.mutate({ action: 'remove', entry: entry.id })}
                >
                  Remove
                </Menu.Item>
              </ActionMenu>
            ) : null}
          </div>
        )
      })}
      {control.paused && !uncertain ? (
        <Button className="reader-button" disabled={busy} onClick={() => act.mutate({ action: 'resume' })}>
          Resume queue
        </Button>
      ) : null}
      {failure ? (
        <p className="composer-error" role="alert">
          {failure}
        </p>
      ) : null}
    </section>
  )
}
