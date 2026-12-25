import { Button } from '@mantine/core'
import { useMutation } from '@tanstack/react-query'
import type { FC } from 'react'

import { type ChatAction, chatAction, takeQueued } from '../api/control'
import type { Control } from '../api/reader'
import type { Draft } from '../hooks/drafts'

type Props = {
  chat: string
  control: Control
  draft: Draft
  onEdit: (update: (old: Draft) => Draft) => void
}

/** Follow-ups waiting on the Mac. */
export const Queue: FC<Props> = ({ chat, control, draft, onEdit }) => {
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
  const uncertain = control.queue.some(({ state }) => state === 'uncertain')
  const failure = act.error?.message ?? edit.error?.message
  return (
    <section className="queue" aria-label="Queued messages">
      {control.queue.map((entry) => (
        <div key={entry.id} className="queue-entry">
          <p>{entry.text || entry.files.join(', ')}</p>
          {entry.error || entry.state !== 'pending' ? <small>{entry.error ?? entry.state}</small> : null}
          <div className="queue-actions">
            {control.steer && control.attempt && entry.state === 'pending' && !control.paused ? (
              <Button
                className="reader-button quiet-button"
                disabled={busy}
                onClick={() => act.mutate({ action: 'steer', attempt: control.attempt!, entry: entry.id })}
              >
                Steer
              </Button>
            ) : null}
            {entry.state === 'uncertain' ? (
              <Button
                className="reader-button quiet-button"
                disabled={busy}
                onClick={() => act.mutate({ action: 'retry', entry: entry.id })}
              >
                Retry
              </Button>
            ) : null}
            {entry.state === 'pending' || entry.state === 'failed' || entry.state === 'uncertain' ? (
              <>
                <Button
                  className="reader-button quiet-button"
                  disabled={busy || draft.text.trim().length > 0 || draft.files.length > 0}
                  onClick={() => edit.mutate(entry.id)}
                >
                  Edit
                </Button>
                <Button
                  className="reader-button quiet-button"
                  disabled={busy}
                  onClick={() => act.mutate({ action: 'remove', entry: entry.id })}
                >
                  Remove
                </Button>
              </>
            ) : null}
          </div>
        </div>
      ))}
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
