import { Button, TextInput } from '@mantine/core'
import { useMutation } from '@tanstack/react-query'
import { type FC, useState } from 'react'

import { chatAction } from '../api/control'
import type { Card } from '../api/reader'

const headings = {
  approval: 'Permission request',
  questions: 'Question',
  plan: 'Leave Plan mode?',
  link: 'Continue on Mac',
  form: 'Continue on Mac',
}

export const Request: FC<{ chat: string; card: Card }> = ({ chat, card }) => {
  const [selected, setSelected] = useState<Record<string, string[]>>({})
  const [typed, setTyped] = useState<Record<string, string>>({})
  const respond = useMutation({
    mutationFn: (approved: boolean) =>
      chatAction(chat, {
        action: 'respond',
        token: card.token,
        approved,
        answers: approved && card.kind === 'questions' ? answers() : {},
      }),
  })
  const questions = card.questions ?? []
  const answer = (id: string) => (typed[id]?.trim() ? [typed[id].trim()] : (selected[id] ?? []))
  const answers = () => Object.fromEntries(questions.map(({ id }) => [id, answer(id)]))
  const complete = questions.every(({ id }) => answer(id).length > 0)
  // A sent answer stays locked until the card leaves, so it cannot be sent twice.
  const locked = respond.isPending || respond.isSuccess
  return (
    <section className="card preview-request" aria-label={headings[card.kind]}>
      <p className="who">{headings[card.kind]}</p>
      <p>{card.title}</p>
      {card.macOnly ? (
        <>
          <p className="preview-response">Answer on your Mac or decline to continue.</p>
          <Button className="reader-button quiet-button" disabled={locked} onClick={() => respond.mutate(false)}>
            Decline request
          </Button>
        </>
      ) : null}
      {!card.macOnly && card.kind === 'approval' ? (
        <>
          {card.chatPreview ? (
            <>
              <p>{card.chatPreview.title}</p>
              <p className="request-detail">{card.chatPreview.brief}</p>
              <p className="who">{[card.chatPreview.provider, card.chatPreview.model].filter(Boolean).join(' · ')}</p>
            </>
          ) : null}
          {card.explanation ? <p>{card.explanation}</p> : null}
          {card.fields?.map((field, index) => (
            <div key={index}>
              <p className="who">{field.label}</p>
              <p className="request-detail">{field.value}</p>
            </div>
          ))}
          {card.arguments ? (
            <details open={!card.fields?.length && !card.chatPreview}>
              <summary>Details</summary>
              <pre>{card.arguments}</pre>
            </details>
          ) : null}
        </>
      ) : null}
      {card.kind === 'plan' && card.html ? (
        <div className="body" dangerouslySetInnerHTML={{ __html: card.html }} />
      ) : null}
      {!card.macOnly && card.kind === 'questions' ? (
        <form
          className="preview-fields"
          onSubmit={(event) => {
            event.preventDefault()
            if (complete && !locked) respond.mutate(true)
          }}
        >
          {questions.map((question) => (
            <fieldset key={question.id}>
              <legend>{question.prompt}</legend>
              {question.options.map((option) => (
                <label key={option}>
                  <input
                    type={question.multiple ? 'checkbox' : 'radio'}
                    name={`${card.token}-${question.id}`}
                    checked={!typed[question.id] && (selected[question.id]?.includes(option) ?? false)}
                    onChange={(event) => {
                      const checked = event.currentTarget.checked
                      setTyped((old) => ({ ...old, [question.id]: '' }))
                      setSelected((old) => {
                        const rest = (old[question.id] ?? []).filter((value) => value !== option)
                        const next = question.multiple ? [...rest, ...(checked ? [option] : [])] : [option]
                        return { ...old, [question.id]: next }
                      })
                    }}
                  />
                  {option}
                </label>
              ))}
              <TextInput
                aria-label={question.options.length ? `Other answer: ${question.prompt}` : question.prompt}
                placeholder={question.options.length ? 'Other answer' : 'Your answer'}
                value={typed[question.id] ?? ''}
                onChange={(event) => {
                  const value = event.currentTarget.value
                  setTyped((old) => ({ ...old, [question.id]: value }))
                }}
              />
            </fieldset>
          ))}
          <div className="preview-request-actions">
            <Button className="reader-button quiet-button" disabled={locked} onClick={() => respond.mutate(false)}>
              Decline
            </Button>
            <Button className="reader-button" type="submit" disabled={!complete || locked}>
              Submit answer
            </Button>
          </div>
        </form>
      ) : null}
      {!card.macOnly && (card.kind === 'approval' || card.kind === 'plan') ? (
        <div className="preview-request-actions">
          <Button className="reader-button quiet-button" disabled={locked} onClick={() => respond.mutate(false)}>
            {card.kind === 'plan' ? 'Keep planning' : 'Deny'}
          </Button>
          <Button className="reader-button" disabled={locked} onClick={() => respond.mutate(true)}>
            {card.kind === 'plan' ? 'Approve plan' : (card.allow ?? 'Approve')}
          </Button>
        </div>
      ) : null}
      {respond.isError ? (
        <p className="composer-error" role="alert">
          {respond.error.message}
        </p>
      ) : null}
    </section>
  )
}
