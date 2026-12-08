import { beforeEach, describe, expect, test, vi } from 'vitest'
import type { UpdateInfo, UpdateState } from '@/common/types/ipc'

const { apiMock, logEventMock, notifyMock } = vi.hoisted(() => ({
  apiMock: {
    updateStatus: vi.fn<() => Promise<UpdateState>>(),
    updateCheck: vi.fn<() => Promise<UpdateState>>(),
    updateInstall: vi.fn<() => Promise<void>>(),
    updateSkip: vi.fn<(version: string) => Promise<UpdateState>>(),
  },
  logEventMock: vi.fn(),
  notifyMock: vi.fn(),
}))

vi.mock('@/common/api/tauri', () => ({
  api: apiMock,
  onEvent: vi.fn(),
  errorText: (e: unknown) => (typeof e === 'string' ? e : e instanceof Error ? e.message : String(e)),
}))
vi.mock('@/common/api/eventLog', () => ({
  logEvent: logEventMock,
}))
vi.mock('@/common/api/notify', () => ({
  notify: notifyMock,
}))

import {
  downloadPackageLabel,
  downloadPercent,
  extractUpdateInfo,
  formatReleaseDate,
  isSafeExternalUrl,
  isUpdateBusy,
  packageKindDescription,
} from '../lib/format'
import { attachUpdateEvents } from '../useUpdateEvents'
import { useUpdateStore } from './updateStore'

function makeUpdate(over: Partial<UpdateInfo> = {}): UpdateInfo {
  return {
    currentVersion: '0.5.3',
    version: '0.6.0',
    pubDate: '2026-12-08T10:00:00Z',
    notes: '## Что нового\n- Автообновление',
    releaseUrl: 'https://github.com/Tomato1337/smart-subtitles/releases/tag/v0.6.0',
    mode: 'selfUpdate',
    packageKind: null,
    downloadUrl: null,
    installCommand: null,
    skipped: false,
    ...over,
  }
}

function makeState(over: Partial<UpdateState> = {}): UpdateState {
  return {
    status: 'idle',
    currentVersion: '0.5.3',
    mode: 'selfUpdate',
    packageKind: null,
    ...over,
  } as UpdateState
}

async function flushMicrotasks() {
  await Promise.resolve()
  await Promise.resolve()
}

beforeEach(() => {
  apiMock.updateStatus.mockReset()
  apiMock.updateCheck.mockReset()
  apiMock.updateInstall.mockReset()
  apiMock.updateSkip.mockReset()
  logEventMock.mockReset()
  notifyMock.mockReset()
  useUpdateStore.setState({
    state: null,
    dialogOpen: false,
    bannerDismissedVersion: null,
  })
})

describe('Updates format helpers', () => {
  test('downloadPercent clamps values and returns null for unknown total', () => {
    expect(downloadPercent(0, null)).toBeNull()
    expect(downloadPercent(50, 0)).toBeNull()
    expect(downloadPercent(50, -10)).toBeNull()
    expect(downloadPercent(0, 100)).toBe(0)
    expect(downloadPercent(50, 100)).toBe(50)
    expect(downloadPercent(150, 100)).toBe(100)
    expect(downloadPercent(-5, 100)).toBe(0)
  })

  test('formatReleaseDate formats valid ISO dates in Russian and rejects invalid values', () => {
    expect(formatReleaseDate(null)).toBeNull()
    expect(formatReleaseDate('')).toBeNull()
    expect(formatReleaseDate('not-a-date')).toBeNull()
    const formatted = formatReleaseDate('2026-12-08T10:00:00Z')
    expect(formatted).toContain('2026')
  })

  test('packageKindDescription and downloadPackageLabel cover all Linux package kinds', () => {
    expect(packageKindDescription('rpm')).toContain('dnf')
    expect(packageKindDescription('deb')).toContain('apt')
    expect(packageKindDescription('arch')).toContain('pacman')
    expect(packageKindDescription('unknown')).toContain('GitHub')
    expect(packageKindDescription(null)).toContain('GitHub')

    expect(downloadPackageLabel('rpm')).toBe('Скачать пакет (.rpm)')
    expect(downloadPackageLabel('deb')).toBe('Скачать пакет (.deb)')
    expect(downloadPackageLabel('arch')).toBe('Скачать пакет (.pkg.tar.zst)')
    expect(downloadPackageLabel('unknown')).toBe('Скачать обновление')
  })

  test('isSafeExternalUrl allows only https URLs', () => {
    expect(isSafeExternalUrl('https://github.com/Tomato1337/smart-subtitles')).toBe(true)
    expect(isSafeExternalUrl('http://example.com')).toBe(false)
    expect(isSafeExternalUrl('javascript:alert(1)')).toBe(false)
    expect(isSafeExternalUrl(undefined)).toBe(false)
  })

  test('extractUpdateInfo and isUpdateBusy inspect all state variants', () => {
    const info = makeUpdate()
    expect(extractUpdateInfo(null)).toBeNull()
    expect(extractUpdateInfo(makeState({ status: 'idle' }))).toBeNull()
    expect(extractUpdateInfo({ status: 'available', currentVersion: '0.5.3', mode: 'selfUpdate', packageKind: null, update: info, checkedAt: 1 })).toEqual(info)
    expect(extractUpdateInfo({ status: 'error', currentVersion: '0.5.3', mode: 'selfUpdate', packageKind: null, message: 'err', update: info, checkedAt: 1 })).toEqual(info)
    expect(isUpdateBusy({ status: 'downloading', currentVersion: '0.5.3', mode: 'selfUpdate', packageKind: null, update: info, downloaded: 10, total: 100 })).toBe(true)
    expect(isUpdateBusy({ status: 'installing', currentVersion: '0.5.3', mode: 'selfUpdate', packageKind: null, update: info })).toBe(true)
    expect(isUpdateBusy({ status: 'available', currentVersion: '0.5.3', mode: 'selfUpdate', packageKind: null, update: info, checkedAt: 1 })).toBe(false)
  })
})

describe('useUpdateStore', () => {
  test('hydrate loads status and ignores failures gracefully', async () => {
    const idle = makeState({ status: 'idle' })
    apiMock.updateStatus.mockResolvedValueOnce(idle)

    const result = await useUpdateStore.getState().hydrate()
    expect(result).toEqual(idle)
    expect(useUpdateStore.getState().state).toEqual(idle)

    apiMock.updateStatus.mockRejectedValueOnce('no updater')
    const failed = await useUpdateStore.getState().hydrate()
    expect(failed).toBeNull()
    expect(logEventMock).toHaveBeenCalledWith('updates hydrate fail: no updater')
  })

  test('check sets optimistic checking state, opens dialog only when requested and available', async () => {
    const info = makeUpdate()
    const available: UpdateState = {
      status: 'available',
      currentVersion: '0.5.3',
      mode: 'selfUpdate',
      packageKind: null,
      update: info,
      checkedAt: 100,
    }
    let resolveCheck!: (s: UpdateState) => void
    apiMock.updateCheck.mockImplementationOnce(() => new Promise((r) => { resolveCheck = r }))

    useUpdateStore.setState({ state: makeState({ status: 'idle' }) })
    const promise = useUpdateStore.getState().check(true)
    expect(useUpdateStore.getState().state?.status).toBe('checking')

    // Second check while already checking is ignored.
    await useUpdateStore.getState().check(true)
    expect(apiMock.updateCheck).toHaveBeenCalledTimes(1)

    resolveCheck(available)
    await promise
    expect(useUpdateStore.getState().state).toEqual(available)
    expect(useUpdateStore.getState().dialogOpen).toBe(true)
  })

  test('check does not open dialog when upToDate or openOnAvailable is false, and clears dismissed banner on upToDate', async () => {
    const upToDate: UpdateState = {
      status: 'upToDate',
      currentVersion: '0.5.3',
      mode: 'selfUpdate',
      packageKind: null,
      checkedAt: 200,
    }
    useUpdateStore.setState({ bannerDismissedVersion: '0.6.0' })
    apiMock.updateCheck.mockResolvedValueOnce(upToDate)

    await useUpdateStore.getState().check(true)
    expect(useUpdateStore.getState().state).toEqual(upToDate)
    expect(useUpdateStore.getState().dialogOpen).toBe(false)
    expect(useUpdateStore.getState().bannerDismissedVersion).toBeNull()
  })

  test('check converts IPC rejection into error state preserving prior update info', async () => {
    const info = makeUpdate()
    useUpdateStore.setState({
      state: {
        status: 'available',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: info,
        checkedAt: 10,
      },
    })
    apiMock.updateCheck.mockRejectedValueOnce(new Error('network timeout'))

    const err = await useUpdateStore.getState().check(true)
    expect(err?.status).toBe('error')
    if (err?.status === 'error') {
      expect(err.message).toBe('network timeout')
      expect(err.update).toEqual(info)
    }
    expect(useUpdateStore.getState().dialogOpen).toBe(false)
  })

  test('install invokes updateInstall, skips duplicates while busy, and captures rejections as error state', async () => {
    const info = makeUpdate()
    useUpdateStore.setState({
      state: {
        status: 'downloading',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: info,
        downloaded: 100,
        total: 1000,
      },
    })
    await useUpdateStore.getState().install()
    expect(apiMock.updateInstall).not.toHaveBeenCalled()

    useUpdateStore.setState({
      state: {
        status: 'available',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: info,
        checkedAt: 10,
      },
    })
    apiMock.updateInstall.mockRejectedValueOnce('signature mismatch')
    await useUpdateStore.getState().install()
    const after = useUpdateStore.getState().state
    expect(after?.status).toBe('error')
    if (after?.status === 'error') {
      expect(after.message).toBe('signature mismatch')
      expect(after.update).toEqual(info)
    }
  })

  test('skip calls updateSkip, updates state, closes dialog and dismisses banner', async () => {
    const skippedInfo = makeUpdate({ skipped: true })
    const skippedState: UpdateState = {
      status: 'available',
      currentVersion: '0.5.3',
      mode: 'selfUpdate',
      packageKind: null,
      update: skippedInfo,
      checkedAt: 50,
    }
    useUpdateStore.setState({ dialogOpen: true })
    apiMock.updateSkip.mockResolvedValueOnce(skippedState)

    const next = await useUpdateStore.getState().skip('0.6.0')
    expect(apiMock.updateSkip).toHaveBeenCalledWith('0.6.0')
    expect(next).toEqual(skippedState)
    expect(useUpdateStore.getState().dialogOpen).toBe(false)
    expect(useUpdateStore.getState().bannerDismissedVersion).toBe('0.6.0')
  })

  test('skip notifies on error without closing dialog', async () => {
    useUpdateStore.setState({ dialogOpen: true })
    apiMock.updateSkip.mockRejectedValueOnce('disk full')

    const next = await useUpdateStore.getState().skip('0.6.0')
    expect(next).toBeNull()
    expect(notifyMock).toHaveBeenCalledWith('error', 'disk full')
    expect(useUpdateStore.getState().dialogOpen).toBe(true)
  })

  test('dismissBanner stores current available version only', () => {
    useUpdateStore.getState().dismissBanner()
    expect(useUpdateStore.getState().bannerDismissedVersion).toBeNull()

    useUpdateStore.setState({
      state: {
        status: 'available',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: makeUpdate({ version: '0.7.0' }),
        checkedAt: 1,
      },
    })
    useUpdateStore.getState().dismissBanner()
    expect(useUpdateStore.getState().bannerDismissedVersion).toBe('0.7.0')
  })
})

describe('attachUpdateEvents', () => {
  test('hydrates initial status and lets live update:state override stale hydrate response', async () => {
    let listener: ((s: UpdateState) => void) | null = null
    const unlisten = vi.fn()
    let resolveHydrate!: (s: UpdateState) => void
    const applied: UpdateState[] = []

    const stop = attachUpdateEvents({
      onEvent: (async (_name, cb) => {
        listener = cb as (s: UpdateState) => void
        return unlisten
      }) as typeof import('@/common/api/tauri').onEvent,
      updateStatus: () => new Promise((r) => { resolveHydrate = r }),
      applyState: (s) => applied.push(s),
      log: logEventMock,
    })

    const live: UpdateState = {
      status: 'upToDate',
      currentVersion: '0.5.3',
      mode: 'selfUpdate',
      packageKind: null,
      checkedAt: 99,
    }
    listener!(live)
    resolveHydrate(makeState({ status: 'idle' }))
    await flushMicrotasks()

    expect(applied).toEqual([live])

    stop()
    await flushMicrotasks()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })
})
