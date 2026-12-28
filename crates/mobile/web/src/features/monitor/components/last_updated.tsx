const displayDate = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' })
const relativeDate = new Intl.RelativeTimeFormat(undefined, { numeric: 'always' })
const ageUnits = [
  ['year', 365 * 86400],
  ['month', 30 * 86400],
  ['week', 7 * 86400],
  ['day', 86400],
  ['hour', 3600],
  ['minute', 60],
] as const

export function TimeAgo({ at, now }: { at: number; now: number }) {
  const date = new Date(at)
  const elapsed = (now - at) / 1000
  const unit = ageUnits.find(([, seconds]) => elapsed >= seconds)
  const label = unit ? relativeDate.format(-Math.floor(elapsed / unit[1]), unit[0]) : 'Just now'
  return (
    <time dateTime={date.toISOString()} title={displayDate.format(date)}>
      {label}
    </time>
  )
}

export function LastUpdated({ at }: { at: number }) {
  const date = new Date(at)
  return (
    <>
      Updated <time dateTime={date.toISOString()}>{displayDate.format(date)}</time>
    </>
  )
}
