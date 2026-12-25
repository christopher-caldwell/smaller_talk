import './monitor.css'

import { Button } from '@mantine/core'
import { useQuery } from '@tanstack/react-query'
import { type FC, type PropsWithChildren, useEffect } from 'react'

import { session } from '../api/reader'
import { clearDrafts } from '../hooks/drafts'
import { Pairing } from './pairing'

export const Session: FC<PropsWithChildren> = ({ children }) => {
  const auth = useQuery(session)
  const unpaired = auth.data === false
  // A phone the Mac no longer trusts keeps nothing typed for it.
  useEffect(() => {
    if (unpaired) clearDrafts()
  }, [unpaired])
  if (auth.data) return children
  return (
    <>
      <header className="pairing-header">
        <h1>Smaller Talk</h1>
      </header>
      <main className="pairing-main">
        {auth.isPending ? <p role="status">Connecting…</p> : null}
        {auth.isError ? (
          <Button className="reader-button" onClick={() => auth.refetch()}>
            Retry connection
          </Button>
        ) : null}
        {auth.data === false ? <Pairing /> : null}
      </main>
    </>
  )
}
