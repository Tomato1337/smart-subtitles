import { useCallback, useEffect, useState, type ReactNode } from 'react'
import type { SessionState } from '@/common/types/ipc'
import { PlayerContext, useNativePlayer, useStreamingPlayer } from './usePlayerController'

function StreamingHost({ session, children }: { session: SessionState; children: ReactNode }) {
  const controller = useStreamingPlayer(session)
  return <PlayerContext.Provider value={controller}>{children}</PlayerContext.Provider>
}

function NativeHost({ session, onFallback, children }: { session: SessionState; onFallback: () => void; children: ReactNode }) {
  const controller = useNativePlayer(session, onFallback)
  return <PlayerContext.Provider value={controller}>{children}</PlayerContext.Provider>
}

export function PlayerProvider({ session, children }: { session: SessionState; children: ReactNode }) {
  const [forceMse, setForceMse] = useState(false)
  useEffect(() => { setForceMse(false) }, [session.sessionId])
  const fallback = useCallback(() => setForceMse(true), [])

  if (session.videoBackend === 'mpv' && !forceMse) {
    return (
      <NativeHost session={session} onFallback={fallback}>
        {children}
      </NativeHost>
    )
  }
  return <StreamingHost session={session}>{children}</StreamingHost>
}
