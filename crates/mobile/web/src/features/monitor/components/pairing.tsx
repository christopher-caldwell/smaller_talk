import { Button } from '@mantine/core'
import { useForm } from '@tanstack/react-form'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { type FC, useEffect } from 'react'

import { approval, pair, setSession } from '../api/reader'

export const Pairing: FC = () => {
  const client = useQueryClient()
  const challenge = useMutation({ mutationFn: pair, gcTime: 0 })
  const form = useForm({ defaultValues: { code: '' }, onSubmit: ({ value }) => challenge.mutate(value.code) })
  const pending = useQuery({
    queryKey: ['approval', challenge.submittedAt],
    enabled: challenge.isSuccess,
    gcTime: 0,
    queryFn: ({ signal }) => approval(signal),
    refetchInterval: (query) => (query.state.data?.state === 'waiting' && !query.state.error ? 1500 : false),
  })
  const state = pending.data?.state
  useEffect(() => {
    if (state === 'approved') setSession(client, true)
  }, [client, state])
  const checking = challenge.isSuccess && state !== 'gone'
  const invalid = challenge.error?.message === '403'
  return (
    <section id="pair">
      {checking ? (
        <div id="confirm">
          <h2>Check the number</h2>
          <p>Approve this phone on your Mac only if both screens show the same number.</p>
          <output id="number" aria-label="Confirmation number">
            {challenge.data.confirmation}
          </output>
          {pending.isError ? (
            <Button className="reader-button" onClick={() => pending.refetch()}>
              Retry approval check
            </Button>
          ) : (
            <p id="pair-status" role="status">
              Waiting for approval…
            </p>
          )}
        </div>
      ) : (
        <form
          id="pair-form"
          onSubmit={(event) => {
            event.preventDefault()
            void form.handleSubmit()
          }}
        >
          <h2>Pair this phone</h2>
          <p>
            On your Mac, open Settings → Mobile Access and choose <strong>Pair a phone</strong>.
          </p>
          <label htmlFor="code">8-digit code</label>
          <form.Field name="code">
            {(field) => (
              <input
                id="code"
                inputMode="numeric"
                autoComplete="one-time-code"
                pattern="[0-9]{8}"
                maxLength={8}
                required
                value={field.state.value}
                onChange={(e) => field.handleChange(e.target.value)}
              />
            )}
          </form.Field>
          <Button className="reader-button" disabled={challenge.isPending} type="submit">
            {challenge.isPending ? 'Checking code…' : 'Continue'}
          </Button>
          {challenge.isError ? (
            <p role="alert">
              {invalid ? 'That code didn’t work. Get a new code on your Mac.' : 'Couldn’t check the code. Try again.'}
            </p>
          ) : null}
          {state === 'gone' ? <p role="alert">Pairing ended. Get a new code on your Mac.</p> : null}
        </form>
      )}
      <p className="note">
        This phone can read all unarchived chats. Sending and managing chats is a separate choice on your Mac, where you
        can also remove this phone.
      </p>
    </section>
  )
}
