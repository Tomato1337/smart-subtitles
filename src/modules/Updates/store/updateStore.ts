import { create } from 'zustand'
import { logEvent } from '@/common/api/eventLog'
import { notify } from '@/common/api/notify'
import { api, errorText } from '@/common/api/tauri'
import type { UpdateState } from '@/common/types/ipc'
import { extractUpdateInfo, isUpdateBusy } from '../lib/format'

type UpdateStore = {
  state: UpdateState | null
  dialogOpen: boolean
  bannerDismissedVersion: string | null
  hydrate: () => Promise<UpdateState | null>
  applyState: (next: UpdateState) => void
  check: (openOnAvailable?: boolean) => Promise<UpdateState | null>
  install: () => Promise<void>
  skip: (version: string) => Promise<UpdateState | null>
  openDialog: () => void
  closeDialog: () => void
  dismissBanner: () => void
}

function nowSec(): number {
  return Math.floor(Date.now() / 1000)
}

export const useUpdateStore = create<UpdateStore>((set, get) => ({
  state: null,
  dialogOpen: false,
  bannerDismissedVersion: null,

  hydrate: async () => {
    try {
      const next = await api.updateStatus()
      get().applyState(next)
      return next
    } catch (e) {
      logEvent(`updates hydrate fail: ${errorText(e)}`)
      return null
    }
  },

  applyState: (next) =>
    set((prev) => ({
      state: next,
      bannerDismissedVersion: next.status === 'upToDate' ? null : prev.bannerDismissedVersion,
    })),

  check: async (openOnAvailable = false) => {
    const prev = get().state
    if (prev && (prev.status === 'checking' || isUpdateBusy(prev))) {
      return prev
    }
    if (prev) {
      set({
        state: {
          status: 'checking',
          currentVersion: prev.currentVersion,
          mode: prev.mode,
          packageKind: prev.packageKind,
        },
      })
    }
    try {
      const next = await api.updateCheck()
      get().applyState(next)
      if (openOnAvailable && next.status === 'available') {
        set({ dialogOpen: true })
      }
      return next
    } catch (e) {
      const errState: UpdateState = {
        status: 'error',
        currentVersion: prev?.currentVersion ?? '',
        mode: prev?.mode ?? 'selfUpdate',
        packageKind: prev?.packageKind ?? null,
        message: errorText(e),
        update: extractUpdateInfo(prev),
        checkedAt: nowSec(),
      }
      set({ state: errState })
      return errState
    }
  },

  install: async () => {
    const prev = get().state
    if (isUpdateBusy(prev)) return
    try {
      await api.updateInstall()
    } catch (e) {
      const errState: UpdateState = {
        status: 'error',
        currentVersion: prev?.currentVersion ?? '',
        mode: prev?.mode ?? 'selfUpdate',
        packageKind: prev?.packageKind ?? null,
        message: errorText(e),
        update: extractUpdateInfo(prev),
        checkedAt: nowSec(),
      }
      set({ state: errState })
    }
  },

  skip: async (version) => {
    try {
      const next = await api.updateSkip(version)
      get().applyState(next)
      set({ dialogOpen: false, bannerDismissedVersion: version })
      return next
    } catch (e) {
      notify('error', errorText(e))
      return null
    }
  },

  openDialog: () => set({ dialogOpen: true }),
  closeDialog: () => set({ dialogOpen: false }),
  dismissBanner: () => {
    const cur = get().state
    if (cur?.status === 'available') {
      set({ bannerDismissedVersion: cur.update.version })
    }
  },
}))
