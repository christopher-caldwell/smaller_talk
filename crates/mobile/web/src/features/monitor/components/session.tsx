import './monitor.css'

import { useQuery } from '@tanstack/react-query'
import type { FC, PropsWithChildren } from 'react'

import { session } from '../api/reader'
import { Pairing } from './pairing'

export const Session: FC<PropsWithChildren> = ({ children }) => {
  const auth = useQuery(session)
  if (auth.data) return children
  return (
    <>
      <header>
        <h1>Smaller Talk</h1>
      </header>
      <main>
        {auth.isPending ? <p role="status">Connecting…</p> : null}
        {auth.isError ? <button onClick={() => auth.refetch()}>Retry connection</button> : null}
        {auth.data === false ? <Pairing /> : null}
      </main>
    </>
  )
}
