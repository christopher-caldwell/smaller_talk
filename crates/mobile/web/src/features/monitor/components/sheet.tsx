import '@mantine/core/styles/CloseButton.css'
import '@mantine/core/styles/Overlay.css'
import '@mantine/core/styles/ModalBase.css'
import '@mantine/core/styles/Drawer.css'

import { Drawer, UnstyledButton } from '@mantine/core'
import { useReducedMotion } from '@mantine/hooks'
import { IconCheck, IconChevronLeft } from '@tabler/icons-react'
import { type FC, type FormEventHandler, type ReactNode, useEffect, useRef, useState } from 'react'

type SheetProps = {
  title: string
  contentKey?: string
  footer: ReactNode
  onClose: () => void
  onBack?: () => void
  onSubmit?: FormEventHandler<HTMLFormElement>
  children: ReactNode
}

const sheetMotion = {
  in: { transform: 'translateY(0)' },
  out: { transform: 'translateY(100%)' },
  transitionProperty: 'var(--preview-sheet-motion, transform, height, translate)',
}

export const Sheet: FC<SheetProps> = ({ title, contentKey, footer, onClose, onBack, onSubmit, children }) => {
  const [opened, setOpened] = useState(false)
  const [expanded, setExpanded] = useState(false)
  const reduceMotion = useReducedMotion()
  const sheet = useRef<HTMLDivElement>(null)
  const dragStart = useRef<number>(null)

  useEffect(() => {
    // Let Mantine mount the portal closed before starting the entry transition.
    const frame = requestAnimationFrame(() => setOpened(true))
    return () => cancelAnimationFrame(frame)
  }, [])

  const layout = (
    <>
      <div className="preview-sheet-scroll" key={contentKey}>
        {children}
      </div>
      {footer}
    </>
  )

  return (
    <Drawer.Root
      opened={opened}
      onClose={() => setOpened(false)}
      onExitTransitionEnd={onClose}
      position="bottom"
      size="auto"
      removeScrollProps={{ removeScrollBar: false }}
      transitionProps={{ transition: sheetMotion, duration: reduceMotion ? 0 : 200 }}
      classNames={{
        content: 'preview-sheet',
        header: 'preview-sheet-header',
        title: 'preview-sheet-title',
        body: 'preview-sheet-body',
        close: 'preview-sheet-close',
      }}
    >
      <Drawer.Overlay backgroundOpacity={0.38} />
      <Drawer.Content ref={sheet} data-expanded={expanded || undefined}>
        <Drawer.Header>
          {onBack ? (
            <UnstyledButton className="preview-sheet-close" aria-label="Back" onClick={onBack} autoFocus>
              <IconChevronLeft size={20} aria-hidden="true" />
            </UnstyledButton>
          ) : null}
          <Drawer.Title>{title}</Drawer.Title>
          <Drawer.CloseButton aria-label="Close" />
          <UnstyledButton
            type="button"
            className="preview-sheet-grip"
            aria-label={expanded ? 'Collapse drawer' : 'Expand drawer'}
            aria-expanded={expanded}
            onClick={(event) => {
              if (event.detail === 0) setExpanded((current) => !current)
            }}
            onPointerDown={(event) => {
              if (!event.isPrimary || event.button !== 0) return
              dragStart.current = event.clientY
              sheet.current?.setAttribute('data-dragging', '')
              event.currentTarget.setPointerCapture(event.pointerId)
            }}
            onPointerMove={(event) => {
              if (dragStart.current === null || !event.isPrimary) return
              const distance = event.clientY - dragStart.current
              sheet.current?.style.setProperty('--preview-sheet-pull', `${Math.max(0, distance)}px`)
              sheet.current?.style.setProperty('--preview-sheet-grow', `${Math.max(0, -distance)}px`)
            }}
            onPointerUp={(event) => {
              if (dragStart.current === null || !event.isPrimary) return
              const distance = event.clientY - dragStart.current
              if (distance >= 48 && !expanded) setOpened(false)
              else if (distance >= 48) setExpanded(false)
              else if (distance <= -48) setExpanded(true)
              else if (Math.abs(distance) < 6) setExpanded((current) => !current)
            }}
            onLostPointerCapture={() => {
              dragStart.current = null
              sheet.current?.removeAttribute('data-dragging')
              sheet.current?.style.removeProperty('--preview-sheet-pull')
              sheet.current?.style.removeProperty('--preview-sheet-grow')
            }}
          />
        </Drawer.Header>
        <Drawer.Body>
          {onSubmit ? (
            <form className="preview-sheet-layout" onSubmit={onSubmit}>
              {layout}
            </form>
          ) : (
            <div className="preview-sheet-layout">{layout}</div>
          )}
        </Drawer.Body>
      </Drawer.Content>
    </Drawer.Root>
  )
}

type OptionProps = {
  children: ReactNode
  selected: boolean
  onClick: () => void
}

export const SheetOption: FC<OptionProps> = ({ children, selected, onClick }) => (
  <UnstyledButton className="preview-option" aria-pressed={selected} onClick={onClick}>
    {children}
    {selected ? <IconCheck className="preview-option-check" size={19} aria-hidden="true" /> : null}
  </UnstyledButton>
)
