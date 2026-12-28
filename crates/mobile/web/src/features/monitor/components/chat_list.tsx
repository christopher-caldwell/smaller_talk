import { TextInput, UnstyledButton } from '@mantine/core'
import { useDebouncedValue, useLocalStorage } from '@mantine/hooks'
import {
  IconArchive,
  IconBell,
  IconBolt,
  IconChevronRight,
  IconFilter,
  IconFolder,
  IconLink,
  IconMessageCircle,
  IconPlus,
  IconSearch,
} from '@tabler/icons-react'
import { useQuery } from '@tanstack/react-query'
import { Link, useElementScrollRestoration } from '@tanstack/react-router'
import { type FC, useEffect, useLayoutEffect, useRef, useState } from 'react'

import { search as searchMessages } from '../api/control'
import type { Chat, Manage, Overview } from '../api/reader'
import { archivedProject, readReplies } from '../hooks/read_replies'
import { describeChatStatus } from './chat_status'
import { TimeAgo } from './last_updated'
import { ProjectFilter } from './project_filter'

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
const recentLimit = 5
type Row = { chat: Chat; unread: boolean; priority: number; depth?: number }

const priority = (chat: Chat, unread: boolean) => {
  if (chat.attention) return 0
  if (unread) return 1
  if (chat.queued || activeStatuses.has(chat.status)) return 2
  return 3
}

function nestLinkedChats(rows: Row[]): Row[] {
  const ids = new Set(rows.map(({ chat }) => chat.id))
  const children = new Map<string, Row[]>()
  const roots: Row[] = []
  for (const row of rows) {
    const { id, parent } = row.chat
    if (parent && parent !== id && ids.has(parent)) {
      const siblings = children.get(parent) ?? []
      siblings.push(row)
      children.set(parent, siblings)
    } else {
      roots.push(row)
    }
  }
  const ordered: Row[] = []
  const shown = new Set<string>()
  function append(row: Row, depth = 0) {
    if (shown.has(row.chat.id)) return
    shown.add(row.chat.id)
    ordered.push({ ...row, depth: Math.min(depth, 2) })
    for (const child of children.get(row.chat.id) ?? []) append(child, depth + 1)
  }
  for (const row of roots) append(row)
  // Still list every chat if stored links contain a cycle.
  for (const row of rows) append(row)
  return ordered
}

const ChatRows: FC<{ rows: Row[]; now: number; project?: string; projectNames?: ReadonlyMap<string, string> }> = ({
  rows,
  now,
  project,
  projectNames,
}) => (
  <ul className="menu-rows chat-rows" role="list">
    {rows.map(({ chat, unread, priority: rank, depth }) => {
      const description = [unread ? 'Unread' : '', describeChatStatus(chat)].filter(Boolean).join(' · ')
      const Icon = priorityIcons[rank]
      const projectName = chat.project ? projectNames?.get(chat.project) : undefined
      const updatedAt = chat.updatedAt
      return (
        <li key={chat.id}>
          <Link
            className={chat.attention ? 'row attention' : 'row'}
            data-link-depth={depth || undefined}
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
            {chat.parent ? (
              <span className="linked-chat-icon">
                <IconLink size={17} aria-hidden="true" />
                <span className="screen-reader-only">Linked chat</span>
              </span>
            ) : null}
            <span className="menu-row-text">
              <span className="row-title">{chat.title}</span>
              {description ? <small>{description}</small> : null}
              {projectName || updatedAt !== undefined ? (
                <small>
                  {projectName}
                  {projectName && updatedAt !== undefined ? ' • ' : null}
                  {updatedAt !== undefined ? <TimeAgo at={updatedAt} now={now} /> : null}
                </small>
              ) : null}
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
  pinnedChats: string[]
  archived?: Manage['archived']
  onNewProject?: () => void
}

export const ChatList: FC<Props> = ({ projects, chats, project, control, pinnedChats, archived, onNewProject }) => {
  const [search, setSearch] = useState('')
  const [filterOpen, setFilterOpen] = useState(false)
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 30_000)
    return () => window.clearInterval(timer)
  }, [])
  const [hiddenProjects, setHiddenProjects] = useLocalStorage<string[]>({
    key: 'smaller-talk:hidden-projects',
    defaultValue: [],
    getInitialValueInEffect: false,
  })
  const seen = readReplies()
  const viewport = useRef<HTMLElement>(null)
  const scrollId = project ? `project-chats-${project}` : 'home-chats'
  const scrollEntry = useElementScrollRestoration({ id: scrollId, getKey: (location) => location.href })
  useLayoutEffect(() => {
    if (viewport.current && scrollEntry) viewport.current.scrollTop = scrollEntry.scrollY
  }, [scrollEntry])

  const query = search.trim().toLowerCase()
  const names = new Map(projects.map(({ id, name }) => [id, name]))
  const hidden = new Set(hiddenProjects)
  const pinned = new Set(pinnedChats)
  const priorityRows: Row[] = []
  const pinnedRows = new Map<string, Row>()
  const recentRows: Row[] = []
  const byProject = new Map<string, Row[]>()
  const viewingArchive = project === archivedProject
  const past: Chat[] = (archived ?? []).map((chat) => ({ ...chat, status: 'idle', queued: 0, attention: false }))
  for (const chat of viewingArchive ? past : chats) {
    const name = chat.project ? names.get(chat.project) : undefined
    let group = name && chat.project ? chat.project : 'other'
    if (viewingArchive) group = archivedProject
    if (project && group !== project) continue
    if (!project && chat.project && hidden.has(chat.project)) continue
    if (query && !chat.title.toLowerCase().includes(query) && !name?.toLowerCase().includes(query)) continue
    const unread = !viewingArchive && seen !== null && !!chat.lastReply && seen[chat.id] !== chat.lastReply
    const rank = viewingArchive ? 3 : priority(chat, unread)
    const row = { chat, unread, priority: rank }
    const isPinned = !project && !query && pinned.has(chat.id)
    if (isPinned) pinnedRows.set(chat.id, row)
    if (!project && !chat.parent && !isPinned && rank < 3) {
      priorityRows.push(row)
      if (query) continue
    }
    if (!project && !query && !chat.parent && !isPinned && rank === 3 && recentRows.length < recentLimit) {
      recentRows.push(row)
    }
    const rows = byProject.get(group) ?? []
    rows.push(row)
    byProject.set(group, rows)
  }
  priorityRows.sort((a, b) => a.priority - b.priority)
  const orderedPins = [...pinned].map((id) => pinnedRows.get(id)).filter((row) => row !== undefined)
  const groups = [...projects]
  if (chats.some((chat) => !chat.project || !names.has(chat.project))) groups.push({ id: 'other', name: 'Other chats' })
  const visibleGroups = groups.filter(({ id }) => !hidden.has(id))
  const projectRows = project ? byProject.get(project) : undefined
  const showMenu = !project && !query && (groups.length > 0 || control)
  const filtering = projects.some(({ id }) => hidden.has(id))
  const [words] = useDebouncedValue(search.trim(), 300)
  const found = useQuery({
    queryKey: ['search', words, hiddenProjects],
    queryFn: () => searchMessages(words, hiddenProjects),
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
              <ChatRows rows={priorityRows} now={now} />
            </section>
          ) : null}
          {orderedPins.length ? (
            <section className="directory-section" aria-labelledby="pinned-heading">
              <h2 id="pinned-heading">Pinned</h2>
              <ChatRows rows={orderedPins} now={now} projectNames={names} />
            </section>
          ) : null}
          {recentRows.length ? (
            <section className="directory-section" aria-labelledby="recent-heading">
              <h2 id="recent-heading">Recent</h2>
              <ChatRows rows={recentRows} now={now} projectNames={names} />
            </section>
          ) : null}
          {showMenu ? (
            <section className="directory-section" aria-labelledby="projects-heading">
              <div className="directory-section-heading">
                <h2 id="projects-heading">Projects</h2>
                <div className="directory-section-actions">
                  {projects.length ? (
                    <UnstyledButton
                      className="project-filter-button"
                      data-filtered={filtering || undefined}
                      aria-label="Filter projects"
                      aria-haspopup="dialog"
                      onClick={() => setFilterOpen(true)}
                    >
                      <IconFilter size={19} aria-hidden="true" />
                    </UnstyledButton>
                  ) : null}
                  {onNewProject ? (
                    <UnstyledButton className="new-project" onClick={onNewProject}>
                      <IconPlus size={17} aria-hidden="true" /> New project
                    </UnstyledButton>
                  ) : null}
                </div>
              </div>
              <ul className="menu-rows project-menu" role="list">
                {visibleGroups.map(({ id, name }) => (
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
          {projectRows ? <ChatRows rows={nestLinkedChats(projectRows)} now={now} project={project} /> : null}
          {showSearchResults
            ? groups.map(({ id, name }) => {
                const rows = byProject.get(id)
                return rows ? (
                  <section className="directory-section" key={id}>
                    <h2>{name}</h2>
                    <ChatRows rows={rows} now={now} />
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
      {filterOpen ? (
        <ProjectFilter
          projects={projects}
          hidden={hiddenProjects}
          onChange={setHiddenProjects}
          onClose={() => setFilterOpen(false)}
        />
      ) : null}
    </div>
  )
}
