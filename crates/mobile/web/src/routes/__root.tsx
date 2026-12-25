import { createRootRoute, Outlet } from '@tanstack/react-router'

import { Session } from '@/features/monitor'
export const Route = createRootRoute({
  validateSearch: (search: Record<string, unknown>): { timing?: boolean; project?: string; message?: string } => ({
    timing: search.timing === undefined ? undefined : true,
    project: typeof search.project === 'string' ? search.project : undefined,
    message: typeof search.message === 'string' ? search.message : undefined,
  }),
  component: () => (
    <Session>
      <Outlet />
    </Session>
  ),
})
