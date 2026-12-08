import { useEffect } from 'react'
import { logEvent } from '@/common/api/eventLog'
import { api, errorText, onEvent } from '@/common/api/tauri'
import type { UpdateState } from '@/common/types/ipc'
import { useUpdateStore } from './store/updateStore'

type UpdateBridgeDeps = {
  onEvent: typeof onEvent
  updateStatus: () => Promise<UpdateState>
  applyState: (next: UpdateState) => void
  log: (line: string) => void
}

/** Subscribes to `update:state` and hydrates initial status unless a live event already arrived. */
export function attachUpdateEvents({ onEvent: subscribe, updateStatus, applyState, log }: UpdateBridgeDeps): () => void {
  let alive = true
  let liveEventSeen = false

  const un = subscribe('update:state', (next) => {
    if (!alive) return
    liveEventSeen = true
    applyState(next)
  })

  void updateStatus()
    .then((next) => {
      if (!alive || liveEventSeen) return
      applyState(next)
    })
    .catch((e) => {
      if (!alive) return
      log(`updates hydrate fail: ${errorText(e)}`)
    })

  return () => {
    alive = false
    void un.then((f) => f()).catch(() => {})
  }
}

/** Bridges backend auto-update events into the Updates store; safe no-op outside Tauri. */
export function useUpdateEvents() {
  useEffect(() => {
    if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return
    const { applyState } = useUpdateStore.getState()
    return attachUpdateEvents({
      onEvent,
      updateStatus: api.updateStatus,
      applyState,
      log: logEvent,
    })
  }, [])
}
