import { UnstyledButton } from '@mantine/core'
import { useClipboard, useLocalStorage } from '@mantine/hooks'
import { IconChevronLeft, IconFolder, IconPlus } from '@tabler/icons-react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useLocation, useRouter } from '@tanstack/react-router'
import { type FC, type MouseEvent, useEffect, useLayoutEffect, useRef, useState } from 'react'

import { archivedChat, chatAction, manage as manageQuery, projectAction } from '../api/control'
import { type Detail, type Page, session } from '../api/reader'
import { type NewChat, readNewChat, writeDraft, writeNewChat } from '../hooks/drafts'
import { archivedProject, markReplyRead } from '../hooks/read_replies'
import { useMonitor } from '../hooks/use_monitor'
import { ChatList } from './chat_list'
import { describeChatStatus } from './chat_status'
import { ChatMenu, Confirm, NameEditor, ProjectMenu } from './controls'
import { Conversation } from './conversation'
import { Dock } from './dock'
import { LastUpdated } from './last_updated'
import { ProjectPicker } from './project_picker'

const emptyHistory: Page = { messages: [], older: null }
const blank = (title: string): Detail => ({ title, status: 'idle', queued: 0, paused: null, pending: [] })

type Editor = 'rename-chat' | 'move-chat' | 'delete-chat' | 'new-project' | 'rename-project' | 'remove-project'
type Props = { chat?: string; project?: string; timing?: boolean; message?: string }
export const Monitor: FC<Props> = ({ chat, project, timing, message }) => {
  const paired = useQuery(session).data
  const control = !!paired && paired.control
  const client = useQueryClient()
  const [editor, setEditor] = useState<Editor>()
  const [newChat, setNewChat] = useState(readNewChat)
  const chatIdClipboard = useClipboard()
  const [pinnedChats, setPinnedChats] = useLocalStorage<string[]>({
    key: 'smaller-talk:pinned-chats',
    defaultValue: [],
    getInitialValueInEffect: false,
  })
  const reader = useRef<HTMLDivElement>(null)
  useLayoutEffect(() => {
    const element = reader.current
    const viewport = window.visualViewport
    if (chat || !element || !viewport) return
    function fit() {
      if (!element || !viewport) return
      if (viewport.scale !== 1) {
        element.style.removeProperty('--directory-height')
        element.style.removeProperty('--directory-top')
        return
      }
      element.style.setProperty('--directory-height', `${viewport.height}px`)
      element.style.setProperty('--directory-top', `${viewport.offsetTop}px`)
    }
    fit()
    viewport.addEventListener('resize', fit)
    viewport.addEventListener('scroll', fit)
    return () => {
      viewport.removeEventListener('resize', fit)
      viewport.removeEventListener('scroll', fit)
      element.style.removeProperty('--directory-height')
      element.style.removeProperty('--directory-top')
    }
  }, [chat])
  const unsent = control && chat && newChat?.id === chat ? newChat : undefined
  const archived = control && !!chat && project === archivedProject
  const projectView = !chat && !!project
  const router = useRouter()
  const directoryParent = useLocation({ select: (location) => location.state.directoryParent })
  const { screen, status } = useMonitor(chat, timing, !unsent && !archived)
  const past = useQuery({
    queryKey: ['archived', chat],
    queryFn: () => archivedChat(chat!),
    enabled: archived,
    gcTime: 0,
  })
  // A chat screen has no list stream, so it reads the projects itself.
  const read = useQuery({ ...manageQuery, enabled: control && !!chat })
  const manage = chat ? read.data : screen.manage
  const overview = screen.list
  const projects = (control ? manage?.projects : undefined) ?? overview?.projects ?? []

  let detail = screen.state
  let history = screen.history
  if (unsent) {
    detail = blank('New chat')
    history = emptyHistory
  } else if (archived) {
    detail = past.data ? { ...blank(past.data.title), updatedAt: past.data.updatedAt } : undefined
    history = past.data ? { messages: past.data.messages, older: null } : undefined
  }
  const lastReply = detail?.lastReply
  const savedChat = chat && detail && !unsent ? chat : undefined
  useEffect(() => {
    if (chat && lastReply !== undefined && !document.hidden) markReplyRead(chat, lastReply)
  }, [chat, lastReply])

  const description = detail && (detail.status !== 'idle' || detail.queued > 0) ? describeChatStatus(detail) : ''
  let chatStatus = unsent || archived ? (past.error?.message ?? '') : status || description
  if (chatIdClipboard.copied) chatStatus = 'Chat ID copied'
  if (chatIdClipboard.error) chatStatus = 'Couldn’t copy chat ID'
  const namedProject = projects.find(({ id }) => id === project)
  const projectName = project === 'other' ? 'Other chats' : namedProject?.name
  const chatProject = unsent ? unsent.project : (screen.control?.project ?? detail?.project ?? null)
  let title = 'Smaller Talk'
  if (chat) title = detail?.title ?? 'Chat'
  else if (projectView) title = project === archivedProject ? 'Archived chats' : (projectName ?? 'Project')
  const readerClass = chat ? 'reader reader-conversation' : 'reader reader-home'
  const parentProject = chat ? project : undefined
  const search = { timing: timing || undefined }

  function goBack(event: MouseEvent<HTMLAnchorElement>) {
    const modifiedClick = event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.button !== 0
    if (modifiedClick || directoryParent !== (parentProject ?? '/') || !router.history.canGoBack()) return
    event.preventDefault()
    router.history.back()
  }
  function saveUnsent(next: NewChat | null) {
    writeNewChat(next)
    setNewChat(next)
  }
  function startNewChat() {
    const current = readNewChat()
    const next = {
      id: current?.id ?? crypto.randomUUID(),
      choice: current?.choice ?? null,
      project: namedProject?.id ?? null,
    }
    saveUnsent(next)
    void router.navigate({
      to: '/chats/$chatId',
      params: { chatId: next.id },
      search: { ...search, project },
      state: { directoryParent: project ?? '/' },
    })
  }
  const goHome = (project?: string) => router.navigate({ to: '/', search: { ...search, project }, replace: true })

  const act = useMutation({
    mutationFn: async (run: () => Promise<unknown>) => run(),
    onSuccess: () => {
      setEditor(undefined)
      void client.invalidateQueries({ queryKey: ['manage'] })
    },
  })
  function open(next: Editor) {
    act.reset()
    setEditor(next)
  }
  const closeEditor = () => setEditor(undefined)
  const error = act.error?.message

  return (
    <div ref={reader} className={`${readerClass}${projectView ? ' reader-project' : ''}`}>
      <header className="reader-header">
        <div className="reader-header-inner">
          {chat || projectView ? (
            <Link
              id="back"
              to="/"
              search={(prev) => ({ timing: prev.timing, project: parentProject })}
              aria-label={chat ? 'Chats' : 'Home'}
              onClick={goBack}
              replace
            >
              <IconChevronLeft size={21} aria-hidden="true" />
            </Link>
          ) : null}
          <div className="reader-heading">
            <h1 id="title">{title}</h1>
            {chat && detail?.updatedAt !== undefined ? (
              <p className="chat-updated">
                <LastUpdated at={detail.updatedAt} />
              </p>
            ) : null}
            <p id="status" role="status">
              {unsent ? (projects.find(({ id }) => id === unsent.project)?.name ?? '') : ''}
              {chatStatus}
              {!editor && error ? error : ''}
            </p>
          </div>
          {control || savedChat ? (
            <div className="preview-header-actions">
              {unsent ? (
                <UnstyledButton
                  className="preview-icon-button"
                  aria-label="Add to project"
                  onClick={() => open('move-chat')}
                >
                  <IconFolder size={21} aria-hidden="true" />
                </UnstyledButton>
              ) : null}
              {savedChat ? (
                <ChatMenu
                  archived={archived}
                  hasProject={!!chatProject}
                  pinned={pinnedChats.includes(savedChat)}
                  onCopyId={() => chatIdClipboard.copy(savedChat)}
                  onTogglePin={
                    archived
                      ? undefined
                      : () =>
                          setPinnedChats((current) =>
                            current.includes(savedChat)
                              ? current.filter((id) => id !== savedChat)
                              : [savedChat, ...current],
                          )
                  }
                  actions={
                    control
                      ? {
                          onRename: () => open('rename-chat'),
                          onMove: () => open('move-chat'),
                          onDelete: () => open('delete-chat'),
                          onArchive: () =>
                            act.mutate(async () => {
                              await chatAction(savedChat, { action: 'archive', archived: !archived })
                              await goHome(archived ? undefined : project)
                            }),
                        }
                      : undefined
                  }
                />
              ) : null}
              {projectView && namedProject ? (
                <ProjectMenu onRename={() => open('rename-project')} onRemove={() => open('remove-project')} />
              ) : null}
              {!chat && project !== archivedProject ? (
                <UnstyledButton id="new-chat" aria-label="New chat" onClick={startNewChat}>
                  <IconPlus size={16} aria-hidden="true" />
                </UnstyledButton>
              ) : null}
            </div>
          ) : null}
        </div>
      </header>
      {chat && detail && history ? (
        <Conversation
          key={`${screen.revision ?? 0}-${message ?? ''}`}
          chat={chat}
          detail={detail}
          history={history}
          live={screen.live}
          timing={screen.timing}
          control={control ? screen.control : undefined}
          files={control && !unsent}
          target={message}
          readOnly={archived ? 'Restore this chat to continue it' : undefined}
          dock={
            control && !archived ? (
              <Dock
                chat={chat}
                unsent={unsent}
                onUnsent={saveUnsent}
                onStarted={() => saveUnsent(null)}
                control={screen.control}
              />
            ) : undefined
          }
        />
      ) : null}
      {!chat && overview ? (
        <ChatList
          key={project ?? 'home'}
          {...overview}
          projects={projects}
          project={project}
          control={control}
          pinnedChats={pinnedChats}
          archived={screen.manage?.archived}
          onNewProject={control ? () => open('new-project') : undefined}
        />
      ) : null}
      {editor === 'new-project' || (editor === 'rename-project' && namedProject) ? (
        <NameEditor
          title={editor === 'new-project' ? 'New project' : 'Rename project'}
          label="Project name"
          inputProps={{ size: 'md' }}
          maxLength={100}
          action={editor === 'new-project' ? 'Create project' : 'Save name'}
          name={editor === 'new-project' ? '' : namedProject?.name}
          folders={editor === 'new-project' ? screen.manage?.projects : undefined}
          error={error}
          busy={act.isPending}
          onClose={closeEditor}
          onSave={(name, folderFrom) => {
            const creating = editor === 'new-project'
            const id = creating ? crypto.randomUUID() : namedProject!.id
            act.mutate(async () => {
              await projectAction(
                creating ? { action: 'create', id, name, folder_from: folderFrom } : { action: 'rename', id, name },
              )
              if (creating)
                await router.navigate({
                  to: '/',
                  search: { ...search, project: id },
                  state: { directoryParent: '/' },
                  viewTransition: { types: ['project-forward'] },
                })
            })
          }}
        />
      ) : null}
      {editor === 'remove-project' && namedProject ? (
        <Confirm
          title="Remove project"
          action="Remove project"
          error={error}
          busy={act.isPending}
          onClose={closeEditor}
          onConfirm={() =>
            act.mutate(async () => {
              await projectAction({ action: 'remove', id: namedProject.id })
              await goHome()
            })
          }
        >
          Remove “{namedProject.name}”? Its chats are kept and become unassigned.
        </Confirm>
      ) : null}
      {editor === 'rename-chat' && chat && detail ? (
        <NameEditor
          title="Rename chat"
          label="Chat name"
          inputProps={{ classNames: { input: 'preview-chat-name-input' } }}
          name={detail.title}
          maxLength={200}
          action="Save name"
          error={error}
          busy={act.isPending}
          onClose={closeEditor}
          onSave={(title) => act.mutate(() => chatAction(chat, { action: 'rename', title }))}
        />
      ) : null}
      {editor === 'delete-chat' && chat ? (
        <Confirm
          title="Delete chat"
          action="Delete chat"
          error={error}
          busy={act.isPending}
          onClose={closeEditor}
          onConfirm={() =>
            act.mutate(async () => {
              await chatAction(chat, { action: 'delete' })
              writeDraft(chat, { text: '', files: [] })
              await goHome(project)
            })
          }
        >
          Delete this chat and its messages from your Mac? This can’t be undone.
        </Confirm>
      ) : null}
      {editor === 'move-chat' && chat ? (
        <ProjectPicker
          project={chatProject}
          projects={projects}
          onClose={closeEditor}
          onSelect={(next) => {
            if (!unsent) return act.mutate(() => chatAction(chat, { action: 'assign', project: next }))
            saveUnsent({ ...unsent, project: next })
            closeEditor()
          }}
        />
      ) : null}
    </div>
  )
}
