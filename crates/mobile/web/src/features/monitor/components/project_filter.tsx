import '@mantine/core/styles/InlineInput.css'
import '@mantine/core/styles/Switch.css'

import { Button, Switch } from '@mantine/core'
import type { FC } from 'react'

import type { Overview } from '../api/reader'
import { Sheet } from './sheet'

type Props = {
  projects: Overview['projects']
  hidden: string[]
  onChange: (hidden: string[]) => void
  onClose: () => void
}

export const ProjectFilter: FC<Props> = ({ projects, hidden, onChange, onClose }) => (
  <Sheet
    title="Filter projects"
    onClose={onClose}
    footer={
      <div className="project-filter-actions">
        <Button className="reader-button quiet-button preview-sheet-action" onClick={() => onChange([])}>
          Show all
        </Button>
        <Button
          className="reader-button quiet-button preview-sheet-action"
          onClick={() => onChange(projects.map(({ id }) => id))}
        >
          Hide all
        </Button>
      </div>
    }
  >
    <div role="group" aria-label="Project visibility" className="project-filter-list">
      {projects.map(({ id, name }) => (
        <Switch
          key={id}
          label={name}
          labelPosition="left"
          size="md"
          color="green"
          classNames={{ body: 'project-filter-row', labelWrapper: 'project-filter-label' }}
          checked={!hidden.includes(id)}
          onChange={(event) =>
            onChange(event.currentTarget.checked ? hidden.filter((item) => item !== id) : [...hidden, id])
          }
        />
      ))}
    </div>
  </Sheet>
)
