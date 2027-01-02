import { useMutation, useQuery } from '@tanstack/react-query'
import { type FC, useState } from 'react'

import { chatAction, models, sendMessage, startChat, type Submission } from '../api/control'
import { type Choice, type Control, RequestError } from '../api/reader'
import { type Draft, type NewChat, readDraft, useDraft } from '../hooks/drafts'
import { Composer } from './composer'
import { ModelPicker } from './model_picker'
import { Queue } from './queue'

type Props = {
  chat: string
  /** Set until the first message creates the chat on the Mac. */
  unsent?: NewChat
  onUnsent: (chat: NewChat) => void
  onStarted: () => void
  control?: Control
}

const withoutPending = (draft: Draft): Draft => ({ text: draft.text, files: draft.files })

export const Dock: FC<Props> = ({ chat, unsent, onUnsent, onStarted, control }) => {
  const { draft, hasText, change, changeText } = useDraft(chat)
  const hasDraft = hasText || draft.files.length > 0
  const [picking, setPicking] = useState(false)
  const catalog = useQuery(models)
  const choice = unsent ? (unsent.choice ?? catalog.data?.default ?? null) : (control?.choice ?? null)

  const send = useMutation({
    mutationFn: (request: { body: Omit<Submission, 'operation'>; signature: string; operation: string }) => {
      const submission = { ...request.body, operation: request.operation }
      if (!unsent) return sendMessage(chat, submission)
      const selection =
        submission.text === '/usage' ? { usage_provider: choice?.provider } : { choice: choice ?? undefined }
      return startChat({ ...submission, chat, project: unsent.project, ...selection })
    },
    onSuccess: (result, { body }) => {
      // Keep anything typed or attached after this was sent.
      change((old) => ({
        text: old.text.trim() === body.text ? '' : old.text,
        files: old.files.filter(({ id }) => !body.attachments.includes(id)),
      }))
      if (unsent && !result.usage) onStarted()
    },
    onError: (error) => {
      // A definite refusal saved nothing. Otherwise keep the identity for the retry.
      const status = error instanceof RequestError ? error.status : 0
      if (status >= 400 && status < 500 && status !== 429) change(withoutPending)
    },
  })
  const submit = () => {
    const current = readDraft(chat)
    const body = { text: current.text.trim(), attachments: current.files.map(({ id }) => id) }
    if (unsent && !choice && body.text !== '/usage') {
      setPicking(true)
      return
    }
    const signature = JSON.stringify(unsent ? [body, unsent.project, choice] : body)
    const operation = current.pending?.signature === signature ? current.pending.operation : crypto.randomUUID()
    change((old) => ({ ...old, pending: { operation, signature } }))
    send.mutate({ body, signature, operation })
  }

  const stop = useMutation({
    mutationFn: (attempt: string) => chatAction(chat, { action: 'stop', attempt }),
  })
  const save = useMutation({
    mutationFn: (next: Choice) => chatAction(chat, { action: 'model', choice: next }),
    onSuccess: () => setPicking(false),
  })

  const provider = catalog.data?.providers.find((p) => p.provider === choice?.provider)
  const model = provider?.models.find(({ id }) => id === choice?.model)
  const label = model?.label ?? (choice?.model || provider?.label || 'Model')
  const effort = [choice?.effort, choice?.plan ? 'Plan' : null].filter(Boolean).join(' · ') || 'Default'
  const attempt = control?.attempt
  const unconfirmed = send.error instanceof RequestError && send.error.status === 0
  const usage = send.data?.usage

  return (
    <>
      {control ? <Queue chat={chat} control={control} hasDraft={hasDraft} onEdit={change} /> : null}
      <Composer
        draft={draft}
        hasContent={hasDraft}
        onChange={change}
        onTextChange={changeText}
        onSend={submit}
        onStop={attempt && !control.stopping ? () => stop.mutate(attempt) : undefined}
        sending={send.isPending}
        notice={usage ? `${usage.label} usage\n${usage.report}` : undefined}
        error={
          unconfirmed
            ? 'Not confirmed. Send again to check; it will not be sent twice.'
            : (send.error?.message ?? stop.error?.message)
        }
        model={label}
        effort={effort}
        onModel={control?.busy || send.isPending ? undefined : () => setPicking(true)}
      />
      {picking ? (
        <ModelPicker
          choice={choice}
          accessLabel={control?.permission}
          error={save.error?.message}
          onClose={() => setPicking(false)}
          onSave={(next) => {
            send.reset()
            if (!unsent) return save.mutate(next)
            onUnsent({ ...unsent, choice: next })
            setPicking(false)
          }}
        />
      ) : null}
    </>
  )
}
