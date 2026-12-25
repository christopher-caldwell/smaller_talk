import type { QueryClient } from '@tanstack/react-query'

import { session, setSession, type Update } from './reader'

// Each mounted route owns one connection. Retire it before rechecking the session.
export const subscribe = (
  client: QueryClient,
  chat: string | undefined,
  receive: (data: Update, reset: boolean) => boolean,
  status: (text: string) => void,
) => {
  let source: EventSource | undefined
  let timer: number | undefined
  let generation = 0
  let retry = 500
  const close = () => {
    generation++
    source?.close()
    source = undefined
    window.clearTimeout(timer)
  }
  const lost = async () => {
    close()
    const current = generation
    status('Reconnecting…')
    const paired = await client.fetchQuery({ ...session, staleTime: 0 }).catch(() => undefined)
    if (current !== generation || document.hidden) return
    // A change of rights closes the stream; the fetched session already reflects it.
    if (paired === false) return setSession(client, false)
    timer = window.setTimeout(connect, retry)
    retry = Math.min(10000, retry * 2)
  }
  const watchdog = () => {
    window.clearTimeout(timer)
    timer = window.setTimeout(lost, 35000)
  }
  const connect = () => {
    close()
    if (document.hidden) return
    const stream = new EventSource(chat ? `/api/stream?chat=${encodeURIComponent(chat)}` : '/api/stream')
    source = stream
    watchdog()
    for (const name of ['snapshot', 'update', 'ping', 'gone']) {
      stream.addEventListener(name, (event) => {
        if (stream !== source) return
        watchdog()
        if (name === 'ping') return
        if (name === 'gone') {
          close()
          receive({}, true)
          status('This chat is no longer available.')
          return
        }
        retry = 500
        status('')
        if (!receive(JSON.parse((event as MessageEvent).data), name === 'snapshot')) void lost()
      })
    }
    stream.onerror = () => {
      if (source === stream) void lost()
    }
  }
  const resume = (event: PageTransitionEvent) => {
    if (event.persisted) connect()
  }
  document.addEventListener('visibilitychange', connect)
  window.addEventListener('online', connect)
  window.addEventListener('pagehide', close)
  window.addEventListener('pageshow', resume)
  connect()
  return () => {
    close()
    document.removeEventListener('visibilitychange', connect)
    window.removeEventListener('online', connect)
    window.removeEventListener('pagehide', close)
    window.removeEventListener('pageshow', resume)
  }
}
