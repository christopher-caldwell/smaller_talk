import { createRootRoute, Outlet } from '@tanstack/react-router'

import { Session } from '@/features/monitor'
export const Route = createRootRoute({
  validateSearch: (search: Record<string, unknown>) => ({ timing: search.timing === undefined ? undefined : true }),
  component: () => (
    <Session>
      <Outlet />
    </Session>
  ),
})
