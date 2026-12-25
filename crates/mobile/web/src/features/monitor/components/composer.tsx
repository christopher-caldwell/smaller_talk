import { Textarea, UnstyledButton } from '@mantine/core'
import { IconArrowUp, IconFile, IconPaperclip, IconPlayerStopFilled, IconX } from '@tabler/icons-react'
import { useMutation } from '@tanstack/react-query'
import { type FC, useRef, useState } from 'react'

import { uploadFile, uploadPreviewUrl } from '../api/control'
import type { FileRef } from '../api/reader'
import { type Draft } from '../hooks/drafts'

type Props = {
  draft: Draft
  onChange: (update: (old: Draft) => Draft) => void
  onSend: () => void
  onStop?: () => void
  sending: boolean
  error?: string
  model: string
  effort?: string
  onModel?: () => void
}

const megabytes = (count: number) => count * 1024 * 1024

const ComposerAttachment: FC<{ file: FileRef; onRemove: () => void }> = ({ file, onRemove }) => {
  const [failed, setFailed] = useState(false)
  const showImage = file.image && !failed

  return (
    <li className={showImage ? 'composer-image' : 'composer-file'} title={file.name}>
      {showImage ? (
        <img src={uploadPreviewUrl(file.id)} alt={file.name} onError={() => setFailed(true)} />
      ) : (
        <>
          <IconFile size={16} aria-hidden="true" />
          <span>{file.name}</span>
        </>
      )}
      <UnstyledButton type="button" aria-label={`Remove ${file.name}`} onClick={onRemove}>
        <IconX size={16} aria-hidden="true" />
      </UnstyledButton>
    </li>
  )
}

export const Composer: FC<Props> = (props) => {
  const { draft, onChange, onSend, onStop, sending, error, model, effort = 'Default', onModel } = props
  const textarea = useRef<HTMLTextAreaElement>(null)
  const picker = useRef<HTMLInputElement>(null)
  const upload = useMutation({
    mutationFn: async (files: File[]) => {
      for (const file of files) {
        const limit = megabytes(file.type.startsWith('image/') ? 10 : 50)
        if (file.size > limit) throw Error(`${file.name} is larger than ${limit / megabytes(1)} MB.`)
        const stored = await uploadFile(file)
        onChange((old) => ({ ...old, files: [...old.files, stored] }))
      }
    },
  })
  const hasContent = draft.text.trim().length > 0 || draft.files.length > 0
  const canSend = hasContent && !sending && !upload.isPending
  const problem = upload.error?.message ?? error

  return (
    <form
      className="preview-composer"
      onSubmit={(event) => {
        event.preventDefault()
        if (!canSend) return
        onSend()
        textarea.current?.focus()
      }}
    >
      {draft.files.length || upload.isPending ? (
        <ul className="composer-files" aria-label="Attachments">
          {draft.files.map((file) => (
            <ComposerAttachment
              key={file.id}
              file={file}
              onRemove={() => onChange((old) => ({ ...old, files: old.files.filter(({ id }) => id !== file.id) }))}
            />
          ))}
          {upload.isPending ? (
            <li className="composer-file" role="status">
              Attaching…
            </li>
          ) : null}
        </ul>
      ) : null}
      {problem ? (
        <p className="composer-error" role="alert">
          {problem}
        </p>
      ) : null}
      <Textarea
        ref={textarea}
        classNames={{ input: 'preview-composer-input' }}
        variant="unstyled"
        aria-label="Message"
        placeholder="Message…"
        autosize
        minRows={1}
        maxRows={5}
        maxLength={65536}
        value={draft.text}
        onChange={(event) => {
          const text = event.currentTarget.value
          onChange((old) => ({ ...old, text }))
        }}
      />
      <div className="preview-composer-tools">
        <input
          ref={picker}
          type="file"
          multiple
          hidden
          aria-label="Attach files"
          onChange={(event) => {
            const files = [...(event.currentTarget.files ?? [])]
            event.currentTarget.value = ''
            if (files.length) upload.mutate(files)
          }}
        />
        <UnstyledButton
          type="button"
          className="preview-icon-button"
          aria-label="Attach"
          disabled={upload.isPending}
          onClick={() => picker.current?.click()}
        >
          <IconPaperclip size={20} aria-hidden="true" />
        </UnstyledButton>
        {onModel ? (
          <UnstyledButton
            type="button"
            aria-label={`Select model · ${model} ${effort}`}
            aria-haspopup="dialog"
            className="preview-model"
            onClick={onModel}
          >
            <span>{model}</span>
            <small>{effort}</small>
          </UnstyledButton>
        ) : (
          <span className="preview-model">
            <span>{model}</span>
            <small>{effort}</small>
          </span>
        )}
        {onStop ? (
          <UnstyledButton
            className={hasContent ? 'preview-send composer-stop' : 'preview-send'}
            type="button"
            aria-label="Stop response"
            onClick={onStop}
          >
            <IconPlayerStopFilled size={16} aria-hidden="true" />
          </UnstyledButton>
        ) : null}
        {!onStop || hasContent ? (
          <UnstyledButton
            className="preview-send"
            type="submit"
            aria-label={onStop ? 'Queue message' : 'Send message'}
            disabled={!canSend}
          >
            <IconArrowUp size={20} aria-hidden="true" />
          </UnstyledButton>
        ) : null}
      </div>
    </form>
  )
}
