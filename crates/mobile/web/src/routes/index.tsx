import { createFileRoute, redirect } from '@tanstack/react-router'

import { Monitor } from '@/features/monitor'
export const Route = createFileRoute('/')({
  beforeLoad: ({ location, search }) => {
    const chatId = new URLSearchParams(location.hash).get('chat')
    if (chatId) throw redirect({ to: '/chats/$chatId', params: { chatId }, search, replace: true })
  },
  component: function DirectoryRoute() {
    const { project } = Route.useSearch()
    return <Monitor project={project} />
  },
})
