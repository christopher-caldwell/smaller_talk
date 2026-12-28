import '@mantine/core/styles/Popover.css'
import '@mantine/core/styles/Menu.css'

import { Button, Menu, type MenuProps, TextInput, type TextInputProps, UnstyledButton } from '@mantine/core'
import {
  IconArchive,
  IconArrowBackUp,
  IconChevronRight,
  IconCopy,
  IconDots,
  IconFolder,
  IconPencil,
  IconPin,
  IconPinnedOff,
  IconTrash,
} from '@tabler/icons-react'
import { type FC, type ReactNode, useState } from 'react'

import { Sheet, SheetOption } from './sheet'

const menu = { dropdown: 'preview-chat-menu', item: 'preview-chat-action', divider: 'preview-menu-divider' }

type ActionMenuProps = {
  label: string
  icon: ReactNode
  children: ReactNode
  position?: MenuProps['position']
  disabled?: boolean
}

export const ActionMenu: FC<ActionMenuProps> = ({ label, icon, children, position = 'bottom-end', disabled }) => (
  <Menu position={position} offset={6} width={230} radius={18} zIndex={100} classNames={menu}>
    <Menu.Target>
      <UnstyledButton className="preview-icon-button" aria-label={label} disabled={disabled}>
        {icon}
      </UnstyledButton>
    </Menu.Target>
    <Menu.Dropdown>{children}</Menu.Dropdown>
  </Menu>
)

type ChatMenuProps = {
  archived: boolean
  hasProject: boolean
  pinned: boolean
  onCopyId: () => void
  onTogglePin?: () => void
  actions?: {
    onRename: () => void
    onMove: () => void
    onArchive: () => void
    onDelete: () => void
  }
}

export const ChatMenu: FC<ChatMenuProps> = ({ archived, hasProject, pinned, onCopyId, onTogglePin, actions }) => {
  const ArchiveIcon = archived ? IconArrowBackUp : IconArchive
  const PinIcon = pinned ? IconPinnedOff : IconPin
  return (
    <ActionMenu label="Chat actions" icon={<IconDots size={22} aria-hidden="true" />}>
      {onTogglePin ? (
        <Menu.Item leftSection={<PinIcon size={18} aria-hidden="true" />} onClick={onTogglePin}>
          {pinned ? 'Unpin chat' : 'Pin chat'}
        </Menu.Item>
      ) : null}
      <Menu.Item leftSection={<IconCopy size={18} aria-hidden="true" />} onClick={onCopyId}>
        Copy chat ID
      </Menu.Item>
      {actions && !archived ? (
        <>
          <Menu.Item leftSection={<IconPencil size={18} aria-hidden="true" />} onClick={actions.onRename}>
            Rename chat
          </Menu.Item>
          <Menu.Item
            leftSection={<IconFolder size={18} aria-hidden="true" />}
            rightSection={<IconChevronRight size={16} aria-hidden="true" />}
            onClick={actions.onMove}
          >
            {hasProject ? 'Move to project' : 'Add to project'}
          </Menu.Item>
          <Menu.Divider />
        </>
      ) : null}
      {actions ? (
        <>
          <Menu.Item
            data-destructive={archived ? undefined : true}
            leftSection={<ArchiveIcon size={18} aria-hidden="true" />}
            onClick={actions.onArchive}
          >
            {archived ? 'Restore chat' : 'Archive chat'}
          </Menu.Item>
          <Menu.Item
            data-destructive
            leftSection={<IconTrash size={18} aria-hidden="true" />}
            onClick={actions.onDelete}
          >
            Delete chat
          </Menu.Item>
        </>
      ) : null}
    </ActionMenu>
  )
}

export const ProjectMenu: FC<{ onRename: () => void; onRemove: () => void }> = ({ onRename, onRemove }) => (
  <ActionMenu label="Project actions" icon={<IconDots size={22} aria-hidden="true" />}>
    <Menu.Item leftSection={<IconPencil size={18} aria-hidden="true" />} onClick={onRename}>
      Rename project
    </Menu.Item>
    <Menu.Item data-destructive leftSection={<IconTrash size={18} aria-hidden="true" />} onClick={onRemove}>
      Remove project
    </Menu.Item>
  </ActionMenu>
)

type NameProps = {
  title: string
  label: string
  name?: string
  maxLength: number
  action: string
  error?: string
  busy: boolean
  inputProps?: Pick<TextInputProps, 'classNames' | 'size'>
  /** Projects whose working folder a new project can reuse. */
  folders?: { id: string; name: string; folder: string | null }[]
  onClose: () => void
  onSave: (name: string, folderFrom: string | null) => void
}

export const NameEditor: FC<NameProps> = (props) => {
  const { title, label, name, maxLength, action, error, busy, folders, onClose, onSave } = props
  const [value, setValue] = useState(name ?? '')
  const [folderFrom, setFolderFrom] = useState<string | null>(null)
  const trimmed = value.trim()
  const choices = folders?.filter(({ folder }) => folder) ?? []
  return (
    <Sheet
      title={title}
      onClose={onClose}
      onSubmit={(event) => {
        event.preventDefault()
        if (trimmed && !busy) onSave(trimmed, folderFrom)
      }}
      footer={
        <Button className="reader-button preview-sheet-action" type="submit" disabled={!trimmed || busy}>
          {action}
        </Button>
      }
    >
      <div className="preview-fields">
        <TextInput
          {...props.inputProps}
          data-autofocus
          label={label}
          value={value}
          onChange={(event) => setValue(event.currentTarget.value)}
          maxLength={maxLength}
          required
        />
        {choices.length ? (
          <div role="group" aria-label="Working folder">
            <p className="who">Working folder</p>
            <SheetOption selected={folderFrom === null} onClick={() => setFolderFrom(null)}>
              <span>None</span>
            </SheetOption>
            {choices.map((project) => (
              <SheetOption
                key={project.id}
                selected={folderFrom === project.id}
                onClick={() => setFolderFrom(project.id)}
              >
                <span>
                  {project.folder} · as in {project.name}
                </span>
              </SheetOption>
            ))}
          </div>
        ) : null}
        {error ? (
          <p className="composer-error" role="alert">
            {error}
          </p>
        ) : null}
      </div>
    </Sheet>
  )
}

type ConfirmProps = {
  title: string
  children: ReactNode
  action: string
  error?: string
  busy: boolean
  onClose: () => void
  onConfirm: () => void
}

export const Confirm: FC<ConfirmProps> = ({ title, children, action, error, busy, onClose, onConfirm }) => (
  <Sheet
    title={title}
    onClose={onClose}
    footer={
      <Button className="reader-button preview-sheet-action destructive-button" disabled={busy} onClick={onConfirm}>
        {action}
      </Button>
    }
  >
    <p>{children}</p>
    {error ? (
      <p className="composer-error" role="alert">
        {error}
      </p>
    ) : null}
  </Sheet>
)
