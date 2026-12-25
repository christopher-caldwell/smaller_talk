import { createFileRoute, notFound } from '@tanstack/react-router'

import { Monitor } from '@/features/monitor'
export const Route = createFileRoute('/chats/$chatId')({
  beforeLoad: ({ params }) => {
    if (!/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(params.chatId)) throw notFound()
  },
  component: function ChatRoute() {
    const { chatId } = Route.useParams()
    const { project, timing, message } = Route.useSearch()
    return <Monitor key={chatId} chat={chatId} project={project} timing={timing} message={message} />
  },
})
