const labels: Record<string, string> = {
  starting: 'Starting…',
  connecting: 'Connecting tools…',
  working: 'Working…',
  thinking: 'Thinking…',
  responding: 'Responding…',
  compacting: 'Compacting…',
  waiting: 'Waiting for you',
  stopping: 'Stopping…',
  paused: 'Queue paused',
  failed: 'The last response failed',
  stopped: 'The last response was stopped',
}
export const describeChatStatus = (item: { status: string; queued: number; attention?: boolean }) =>
  [labels[item.status], item.queued ? `${item.queued} queued` : '', item.attention ? 'Needs you' : '']
    .filter(Boolean)
    .join(' · ')
