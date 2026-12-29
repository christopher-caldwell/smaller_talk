import { Button, UnstyledButton } from '@mantine/core'
import { IconChevronRight } from '@tabler/icons-react'
import { useQuery } from '@tanstack/react-query'
import { type FC, useLayoutEffect, useRef, useState } from 'react'

import { models } from '../api/control'
import type { Choice } from '../api/reader'
import { Sheet, SheetOption } from './sheet'

type Props = {
  choice: Choice | null
  accessLabel?: string
  error?: string
  onClose: () => void
  onSave: (choice: Choice) => void
}

export const ModelPicker: FC<Props> = ({ choice, accessLabel, error, onClose, onSave }) => {
  const catalog = useQuery(models)
  const [picked, setPicked] = useState<Choice>()
  const [page, setPage] = useState<'model' | 'effort' | 'access'>('model')
  const effortButton = useRef<HTMLButtonElement>(null)
  const openedEffort = useRef(false)

  useLayoutEffect(() => {
    if (page === 'model' && openedEffort.current) effortButton.current?.focus()
  }, [page])

  const selection = picked ?? choice ?? catalog.data?.default ?? null
  const options = catalog.data?.providers.flatMap((p) => p.models.map((m) => ({ ...m, provider: p.provider }))) ?? []
  const current = options.find((m) => m.provider === selection?.provider && m.id === selection.model)
  const provider = catalog.data?.providers.find((p) => p.provider === selection?.provider)
  const access = catalog.data?.access?.find(({ provider }) => provider === selection?.provider)
  const currentAccess = selection?.provider === choice?.provider ? accessLabel : undefined
  const accessName =
    access?.options.find(({ id }) => id === selection?.permission)?.label ??
    currentAccess ??
    access?.defaultLabel ??
    'Mac setting'
  const titles = { model: 'Select model', effort: 'Reasoning effort', access: 'Access' }

  return (
    <Sheet
      title={titles[page]}
      onClose={onClose}
      onBack={page === 'model' ? undefined : () => setPage('model')}
      contentKey={page}
      footer={
        <Button
          className="reader-button preview-sheet-action"
          disabled={!current || !selection}
          onClick={() => selection && onSave(selection)}
        >
          Done
        </Button>
      }
    >
      {page === 'effort' ? (
        <div role="group" aria-label="Reasoning effort">
          {current?.efforts.map((effort) => (
            <SheetOption
              key={effort}
              selected={selection?.effort === effort}
              onClick={() => {
                if (selection) setPicked({ ...selection, effort })
                setPage('model')
              }}
            >
              <span>{effort}</span>
            </SheetOption>
          ))}
        </div>
      ) : null}
      {page === 'access' && selection ? (
        <div role="group" aria-label="Access level">
          <SheetOption
            selected={!selection.permission}
            onClick={() => {
              setPicked({ ...selection, permission: undefined })
              setPage('model')
            }}
          >
            <span>Keep Mac setting</span>
          </SheetOption>
          {access?.options.map(({ id, label, description }) => (
            <SheetOption
              key={id}
              selected={selection.permission === id}
              onClick={() => {
                setPicked({ ...selection, permission: id })
                setPage('model')
              }}
            >
              <span className="access-option-label">
                {label}
                <small>{description}</small>
              </span>
            </SheetOption>
          ))}
          <p className="access-hint">Available levels depend on the provider settings on your Mac.</p>
        </div>
      ) : null}
      {page === 'model' ? (
        <>
          {selection && provider?.planMode !== false ? (
            <div className="model-mode">
              <p id="chat-mode-label">Mode</p>
              <div className="mode-choice" role="group" aria-labelledby="chat-mode-label">
                {[false, true].map((plan) => (
                  <UnstyledButton
                    key={String(plan)}
                    aria-pressed={selection.plan === plan}
                    onClick={() => setPicked({ ...selection, plan })}
                  >
                    {plan ? 'Plan' : 'Chat'}
                  </UnstyledButton>
                ))}
              </div>
            </div>
          ) : null}
          {selection && access ? (
            <UnstyledButton className="preview-option preview-effort" onClick={() => setPage('access')}>
              <span>Access</span>
              <small>{accessName}</small>
              <IconChevronRight size={17} aria-hidden="true" />
            </UnstyledButton>
          ) : null}
          {catalog.isPending ? <p role="status">Loading models…</p> : null}
          {catalog.isError || (catalog.data && !options.length) ? (
            <p role="alert">No models are available. Check the providers on your Mac.</p>
          ) : null}
          <div role="group" aria-label="Models">
            {options.map((model) => (
              <SheetOption
                key={`${model.provider}:${model.id}`}
                selected={current === model}
                onClick={() =>
                  setPicked({
                    provider: model.provider,
                    model: model.id,
                    effort: model.defaultEffort,
                    plan:
                      (selection?.plan ?? false) &&
                      catalog.data?.providers.find((p) => p.provider === model.provider)?.planMode !== false,
                    permission: model.provider === selection?.provider ? selection.permission : undefined,
                  })
                }
              >
                <span>{model.label}</span>
              </SheetOption>
            ))}
          </div>
          {current?.efforts.length ? (
            <UnstyledButton
              ref={effortButton}
              className="preview-option preview-effort"
              onClick={() => {
                openedEffort.current = true
                setPage('effort')
              }}
            >
              <span>Reasoning effort</span>
              <small>{selection?.effort ?? 'Default'}</small>
              <IconChevronRight size={17} aria-hidden="true" />
            </UnstyledButton>
          ) : null}
          {error ? (
            <p className="composer-error" role="alert">
              {error}
            </p>
          ) : null}
        </>
      ) : null}
    </Sheet>
  )
}
