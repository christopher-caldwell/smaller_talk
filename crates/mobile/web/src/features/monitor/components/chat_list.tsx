import { TextInput, UnstyledButton } from '@mantine/core'
import { useDebouncedValue } from '@mantine/hooks'
import {
  IconArchive,
  IconBell,
  IconBolt,
  IconChevronRight,
  IconFolder,
  IconMessageCircle,
  IconPlus,
  IconSearch,
} from '@tabler/icons-react'
import { useQuery } from '@tanstack/react-query'
import { Link, useElementScrollRestoration } from '@tanstack/react-router'
import { type FC, useLayoutEffect, useRef, useState } from 'react'

import { search as searchMessages } from '../api/control'
import type { Chat, Manage, Overview } from '../api/reader'
import { archivedProject, readReplies } from '../hooks/read_replies'
import { describeChatStatus } from './chat_status'

const activeStatuses = new Set([
  'starting',
  'connecting',
  'working',
  'thinking',
  'responding',
  'compacting',
  'waiting',
  'stopping',
])
const priorityIcons = [IconBell, IconMessageCircle, IconBolt]
type Row = { chat: Chat; unread: boolean; priority: number }

const priority = (chat: Chat, unread: boolean) => {
  if (chat.attention) return 0
  if (unread) return 1
  if (chat.queued || activeStatuses.has(chat.status)) return 2
  return 3
}

const ChatRows: FC<{ rows: Row[]; project?: string }> = ({ rows, project }) => (
  <ul className="menu-rows chat-rows" role="list">
    {rows.map(({ chat, unread, priority: rank }) => {
      const description = [unread ? 'Unread' : '', describeChatStatus(chat)].filter(Boolean).join(' · ')
      const Icon = priorityIcons[rank]
      return (
        <li key={chat.id}>
          <Link
            className={chat.attention ? 'row attention' : 'row'}
            to="/chats/$chatId"
            params={{ chatId: chat.id }}
            search={(prev) => ({ timing: prev.timing, project })}
            state={{ directoryParent: project ?? '/' }}
          >
            {Icon ? (
              <span className={`menu-icon priority-icon-${rank}`}>
                <Icon size={18} aria-hidden="true" />
              </span>
            ) : null}
            <span className="menu-row-text">
              <span className="row-title">{chat.title}</span>
              {description ? <small>{description}</small> : null}
            </span>
            <IconChevronRight className="row-chevron" size={17} aria-hidden="true" />
          </Link>
        </li>
      )
    })}
  </ul>
)

type Props = Overview & {
  project?: string
  control: boolean
  archived?: Manage['archived']
  onNewProject?: () => void
}

export const ChatList: FC<Props> = ({ projects, chats, project, control, archived, onNewProject }) => {
  const [search, setSearch] = useState('')
  const seen = readReplies()
  const viewport = useRef<HTMLElement>(null)
  const scrollId = project ? `project-chats-${project}` : 'home-chats'
  const scrollEntry = useElementScrollRestoration({ id: scrollId, getKey: (location) => location.href })
  useLayoutEffect(() => {
    if (viewport.current && scrollEntry) viewport.current.scrollTop = scrollEntry.scrollY
  }, [scrollEntry])

  const query = search.trim().toLowerCase()
  const names = new Map(projects.map(({ id, name }) => [id, name]))
  const priorityRows: Row[] = []
  const byProject = new Map<string, Row[]>()
  const viewingArchive = project === archivedProject
  const past: Chat[] = (archived ?? []).map((chat) => ({ ...chat, status: 'idle', queued: 0, attention: false }))
  for (const chat of viewingArchive ? past : chats) {
    const name = chat.project ? names.get(chat.project) : undefined
    let group = name && chat.project ? chat.project : 'other'
    if (viewingArchive) group = archivedProject
    if (project && group !== project) continue
    if (query && !chat.title.toLowerCase().includes(query) && !name?.toLowerCase().includes(query)) continue
    const unread = !viewingArchive && seen !== null && !!chat.lastReply && seen[chat.id] !== chat.lastReply
    const rank = viewingArchive ? 3 : priority(chat, unread)
    const row = { chat, unread, priority: rank }
    if (rank < 3) {
      if (!project) priorityRows.push(row)
      continue
    }
    const rows = byProject.get(group) ?? []
    rows.push(row)
    byProject.set(group, rows)
  }
  priorityRows.sort((a, b) => a.priority - b.priority)
  const groups = [...projects]
  if (chats.some((chat) => !chat.project || !names.has(chat.project))) groups.push({ id: 'other', name: 'Other chats' })
  const projectRows = project ? byProject.get(project) : undefined
  const showMenu = !project && !query && (groups.length > 0 || control)
  const [words] = useDebouncedValue(search.trim(), 300)
  const found = useQuery({
    queryKey: ['search', words],
    queryFn: () => searchMessages(words),
    enabled: control && !project && words.length > 1,
  })
  const hits = query && !project ? (found.data?.hits.filter((hit) => hit.message) ?? []) : []
  const showSearchResults = !project && !!query
  const matches = byProject.size > 0 || priorityRows.length > 0 || hits.length > 0
  const emptyText = query ? 'No matching chats.' : 'No chats here.'

  return (
    <div className="chat-directory">
      <main className="chat-index" ref={viewport} data-scroll-restoration-id={scrollId}>
        <div id="list" aria-label={project ? 'Project chats' : 'Chat directory'}>
          {priorityRows.length ? (
            <section className="directory-section priority-chats" aria-labelledby="priority-heading">
              <h2 id="priority-heading">Priority</h2>
              <ChatRows rows={priorityRows} />
            </section>
          ) : null}
          {showMenu ? (
            <section className="directory-section" aria-labelledby="projects-heading">
              <div className="directory-section-heading">
                <h2 id="projects-heading">Projects</h2>
                {onNewProject ? (
                  <UnstyledButton className="new-project" onClick={onNewProject}>
                    <IconPlus size={17} aria-hidden="true" /> New project
                  </UnstyledButton>
                ) : null}
              </div>
              <ul className="menu-rows project-menu" role="list">
                {groups.map(({ id, name }) => (
                  <li key={id}>
                    <Link
                      className="row project-link"
                      to="/"
                      search={(prev) => ({ timing: prev.timing, project: id })}
                      state={{ directoryParent: '/' }}
                      viewTransition={{ types: ['project-forward'] }}
                    >
                      <span className="menu-icon project-icon">
                        <IconFolder size={18} aria-hidden="true" />
                      </span>
                      <span className="menu-row-text row-title">{name}</span>
                      <small className="project-count">
                        {byProject.get(id)?.length ?? 0}
                        <span className="screen-reader-only"> chats</span>
                      </small>
                      <IconChevronRight className="row-chevron" size={17} aria-hidden="true" />
                    </Link>
                  </li>
                ))}
                {control ? (
                  <li>
                    <Link
                      className="row"
                      to="/"
                      search={(prev) => ({ timing: prev.timing, project: archivedProject })}
                      state={{ directoryParent: '/' }}
                      viewTransition={{ types: ['project-forward'] }}
                    >
                      <span className="menu-icon project-icon">
                        <IconArchive size={18} aria-hidden="true" />
                      </span>
                      <span className="menu-row-text row-title">Archived chats</span>
                      <small>
                        {past.length}
                        <span className="screen-reader-only"> chats</span>
                      </small>
                      <IconChevronRight className="row-chevron" size={17} aria-hidden="true" />
                    </Link>
                  </li>
                ) : null}
              </ul>
            </section>
          ) : null}
          {projectRows ? <ChatRows rows={projectRows} project={project} /> : null}
          {showSearchResults
            ? groups.map(({ id, name }) => {
                const rows = byProject.get(id)
                return rows ? (
                  <section className="directory-section" key={id}>
                    <h2>{name}</h2>
                    <ChatRows rows={rows} />
                  </section>
                ) : null
              })
            : null}
          {hits.length ? (
            <section className="directory-section" aria-labelledby="messages-heading">
              <h2 id="messages-heading">Messages</h2>
              <ul className="menu-rows chat-rows" role="list">
                {hits.map((hit) => (
                  <li key={hit.chat}>
                    <Link
                      className="row"
                      to="/chats/$chatId"
                      params={{ chatId: hit.chat }}
                      search={(prev) => ({ timing: prev.timing, message: hit.message ?? undefined })}
                      state={{ directoryParent: '/' }}
                    >
                      <span className="menu-row-text">
                        <span className="row-title">{hit.title}</span>
                        <small>{hit.excerpt}</small>
                      </span>
                      <IconChevronRight className="row-chevron" size={17} aria-hidden="true" />
                    </Link>
                  </li>
                ))}
              </ul>
            </section>
          ) : null}
          {found.isError ? <p role="alert">{found.error.message}</p> : null}
          {!matches && !showMenu ? (
            <p className="no-chat-matches" role="status">
              {emptyText}
            </p>
          ) : null}
        </div>
      </main>
      <footer className="directory-dock">
        <div className="directory-dock-inner">
          <TextInput
            className="chat-search"
            classNames={{ input: 'chat-search-input' }}
            type="search"
            enterKeyHint="search"
            autoComplete="off"
            aria-label={project ? 'Search project chats' : 'Search chats'}
            placeholder={project ? 'Search project chats' : 'Search chats and projects'}
            leftSection={<IconSearch size={19} aria-hidden="true" />}
            value={search}
            onChange={(event) => {
              setSearch(event.currentTarget.value)
              viewport.current?.scrollTo({ top: 0 })
            }}
          />
        </div>
      </footer>
    </div>
  )
}
