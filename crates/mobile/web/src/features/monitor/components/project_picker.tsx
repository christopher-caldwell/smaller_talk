import { TextInput } from '@mantine/core'
import { IconFolder, IconFolderOff, IconSearch } from '@tabler/icons-react'
import { type FC, useState } from 'react'

import type { Overview } from '../api/reader'
import { Sheet, SheetOption } from './sheet'

type Props = {
  project: string | null
  projects: Overview['projects']
  onClose: () => void
  onSelect: (project: string | null) => void
}

export const ProjectPicker: FC<Props> = ({ project, projects, onClose, onSelect }) => {
  const [search, setSearch] = useState('')
  const query = search.trim().toLowerCase()
  const options = [{ id: null, name: 'No project' }, ...projects].filter(({ name }) =>
    name.toLowerCase().includes(query),
  )
  return (
    <Sheet
      title={project ? 'Move to project' : 'Add to project'}
      onClose={onClose}
      contentKey={query}
      footer={
        <TextInput
          classNames={{ input: 'preview-picker-search' }}
          aria-label="Search projects"
          placeholder="Search projects"
          type="search"
          value={search}
          leftSection={<IconSearch size={18} aria-hidden="true" />}
          onChange={(event) => setSearch(event.currentTarget.value)}
        />
      }
    >
      {options.length ? (
        <div role="group" aria-label="Projects">
          {options.map(({ id, name }) => {
            const Icon = id ? IconFolder : IconFolderOff
            return (
              <SheetOption key={id ?? 'none'} selected={id === project} onClick={() => onSelect(id)}>
                <Icon size={18} aria-hidden="true" />
                <span>{name}</span>
              </SheetOption>
            )
          })}
        </div>
      ) : (
        <p className="preview-picker-empty" role="status">
          No matching projects.
        </p>
      )}
    </Sheet>
  )
}
