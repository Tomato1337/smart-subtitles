import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { beforeEach, describe, expect, test, vi } from 'vitest'
import type { StateCreator } from 'zustand/vanilla'
import type { SessionState, UpdateInfo, UpdateState } from '@/common/types/ipc'

const { apiMock, notifyMock, toastMock, captured } = vi.hoisted(() => ({
  apiMock: {
    updateStatus: vi.fn<() => Promise<UpdateState>>(),
    updateCheck: vi.fn<() => Promise<UpdateState>>(),
    updateInstall: vi.fn<() => Promise<void>>(),
    updateSkip: vi.fn<(version: string) => Promise<UpdateState>>(),
    openUrl: vi.fn<(url: string) => Promise<void>>(),
  },
  notifyMock: vi.fn(),
  toastMock: vi.fn(),
  captured: {
    dialogOnClose: null as (() => void) | null,
    dialogDismissible: null as boolean | null,
    buttons: new Map<string, { onClick?: () => void; disabled?: boolean }>(),
    iconButtons: new Map<string, { onClick?: () => void; icon?: string }>(),
  },
}))

vi.mock('zustand', async () => {
  const { createStore } = await vi.importActual<typeof import('zustand/vanilla')>('zustand/vanilla')
  return {
    create: (initializer: StateCreator<unknown>) => {
      const store = createStore(initializer)
      const useBound = (selector: (state: unknown) => unknown = (s) => s) => selector(store.getState())
      return Object.assign(useBound, store)
    },
  }
})
vi.mock('@/common/api/tauri', () => ({
  api: apiMock,
  onEvent: vi.fn(),
  errorText: (e: unknown) => (typeof e === 'string' ? e : e instanceof Error ? e.message : String(e)),
}))
vi.mock('@/common/api/eventLog', () => ({
  logEvent: vi.fn(),
}))
vi.mock('@/common/api/notify', () => ({
  notify: notifyMock,
}))
vi.mock('@tomato1337/m3e-react', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@tomato1337/m3e-react')>()
  return {
    ...actual,
    Presence: ({ children }: { children?: ReactNode }) => children ?? null,
    Dialog: ({
      onClose,
      dismissible,
      className,
      children,
    }: {
      onClose?: () => void
      dismissible?: boolean
      className?: string
      children?: ReactNode
    }) => {
      captured.dialogOnClose = onClose ?? null
      captured.dialogDismissible = dismissible ?? false
      return <dialog open className={className}>{children}</dialog>
    },
    Button: ({
      onClick,
      disabled,
      children,
    }: {
      onClick?: () => void
      disabled?: boolean
      children?: ReactNode
    }) => {
      if (typeof children === 'string') {
        captured.buttons.set(children, { onClick, disabled })
      }
      return (
        <button type="button" disabled={disabled}>
          {children}
        </button>
      )
    },
    IconButton: ({ icon, label, onClick }: { icon: string; label: string; onClick?: () => void }) => {
      captured.iconButtons.set(label, { onClick, icon })
      return (
        <button type="button" aria-label={label}>
          {icon}
        </button>
      )
    },
    Icon: ({ name }: { name: string }) => <span data-icon={name} />,
    Spinner: ({ label }: { label?: string }) => <span data-spinner={label ?? ''} />,
    StatusChip: ({ children }: { children?: ReactNode }) => <span data-status-chip="">{children}</span>,
    toast: toastMock,
  }
})

import { useSessionStore } from '@/modules/Session'
import { useUpdateStore } from '../store/updateStore'
import { UpdateBanner } from './UpdateBanner'
import { UpdateDialog } from './UpdateDialog'

function makeUpdate(over: Partial<UpdateInfo> = {}): UpdateInfo {
  return {
    currentVersion: '0.5.3',
    version: '0.6.0',
    pubDate: '2026-12-08T10:00:00Z',
    notes: '## Новое\n- Автообновление\n\n![tracker](https://evil.example/pixel.png)\n\n[Список изменений](https://github.com/Tomato1337/smart-subtitles/releases/tag/v0.6.0)\n[Плохая ссылка](http://insecure.example/x)',
    releaseUrl: 'https://github.com/Tomato1337/smart-subtitles/releases/tag/v0.6.0',
    mode: 'selfUpdate',
    packageKind: null,
    downloadUrl: null,
    installCommand: null,
    skipped: false,
    ...over,
  }
}

function resetCaptured() {
  captured.dialogOnClose = null
  captured.dialogDismissible = null
  captured.buttons.clear()
  captured.iconButtons.clear()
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
  apiMock.openUrl.mockReset()
  apiMock.openUrl.mockResolvedValue(undefined)
  notifyMock.mockReset()
  toastMock.mockReset()
  resetCaptured()
  useUpdateStore.setState({
    state: null,
    dialogOpen: false,
    bannerDismissedVersion: null,
  })
  useSessionStore.setState({ session: null, loading: null })
})

describe('UpdateBanner', () => {
  test('renders nothing for idle/upToDate/error/skipped and shows for available update', () => {
    expect(renderToStaticMarkup(<UpdateBanner />)).toBe('')

    useUpdateStore.setState({
      state: { status: 'upToDate', currentVersion: '0.5.3', mode: 'selfUpdate', packageKind: null, checkedAt: 1 },
    })
    expect(renderToStaticMarkup(<UpdateBanner />)).toBe('')

    useUpdateStore.setState({
      state: {
        status: 'available',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: makeUpdate({ skipped: true }),
        checkedAt: 1,
      },
    })
    expect(renderToStaticMarkup(<UpdateBanner />)).toBe('')

    useUpdateStore.setState({
      state: {
        status: 'available',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: makeUpdate(),
        checkedAt: 1,
      },
    })
    const html = renderToStaticMarkup(<UpdateBanner />)
    expect(html).toContain('m3e-motion-pop')
    expect(html).toContain('data-icon="system_update"')
    expect(html).toContain('Доступно обновление v0.6.0')
    expect(html).toContain('Текущая версия v0.5.3')
    expect(captured.buttons.has('Обновить')).toBe(true)
    expect(captured.iconButtons.has('Позже')).toBe(true)

    captured.buttons.get('Обновить')!.onClick!()
    expect(useUpdateStore.getState().dialogOpen).toBe(true)

    captured.iconButtons.get('Позже')!.onClick!()
    expect(useUpdateStore.getState().bannerDismissedVersion).toBe('0.6.0')
    expect(renderToStaticMarkup(<UpdateBanner />)).toBe('')
  })

  test('stays visible with live progress during downloading and installing', () => {
    useUpdateStore.setState({
      state: {
        status: 'downloading',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: makeUpdate(),
        downloaded: 5 * 1024 * 1024,
        total: 10 * 1024 * 1024,
      },
      bannerDismissedVersion: '0.6.0',
    })
    const downloadingHtml = renderToStaticMarkup(<UpdateBanner />)
    expect(downloadingHtml).toContain('Загружаю обновление v0.6.0')
    expect(downloadingHtml).toContain('50%')
    expect(captured.buttons.has('Подробнее')).toBe(true)
    expect(captured.iconButtons.has('Позже')).toBe(false)

    resetCaptured()
    useUpdateStore.setState({
      state: {
        status: 'installing',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: makeUpdate(),
      },
    })
    const installingHtml = renderToStaticMarkup(<UpdateBanner />)
    expect(installingHtml).toContain('Устанавливаю обновление v0.6.0')
    expect(captured.buttons.has('Подробнее')).toBe(true)
  })
})

describe('UpdateDialog', () => {
  test('renders selfUpdate available state with markdown sanitization, active session warning, and actions', async () => {
    const update = makeUpdate()
    useSessionStore.setState({
      session: { sessionId: 's1' } as SessionState,
    })
    useUpdateStore.setState({
      dialogOpen: true,
      state: {
        status: 'available',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update,
        checkedAt: 1,
      },
    })
    apiMock.updateInstall.mockResolvedValueOnce(undefined)
    apiMock.updateSkip.mockResolvedValueOnce({
      status: 'available',
      currentVersion: '0.5.3',
      mode: 'selfUpdate',
      packageKind: null,
      update: makeUpdate({ skipped: true }),
      checkedAt: 2,
    })

    const html = renderToStaticMarkup(<UpdateDialog />)
    expect(html).toContain('Обновление Smart Subtitles')
    expect(html).toContain('v0.5.3 → v0.6.0')
    expect(html).toContain('<dialog open="" class="stats-scroll max-h-[90vh]')
    expect(html).toContain('max-h-[min(280px,28vh)] overflow-y-auto')
    expect(html).toContain('Автообновление')
    expect(html).not.toContain('<img')
    expect(html).toContain('data-external-href="https://github.com/Tomato1337/smart-subtitles/releases/tag/v0.6.0"')
    expect(html).not.toContain('data-external-href="http://insecure.example/x"')
    expect(html).toContain('После установки приложение перезапустится.')
    expect(html).toContain('Текущее воспроизведение будет остановлено.')
    expect(captured.dialogDismissible).toBe(true)

    captured.buttons.get('Установить и перезапустить')!.onClick!()
    expect(apiMock.updateInstall).toHaveBeenCalledTimes(1)

    captured.buttons.get('Открыть на GitHub')!.onClick!()
    expect(apiMock.openUrl).toHaveBeenCalledWith(update.releaseUrl)

    captured.buttons.get('Пропустить версию')!.onClick!()
    await flushMicrotasks()
    expect(apiMock.updateSkip).toHaveBeenCalledWith('0.6.0')
    expect(useUpdateStore.getState().dialogOpen).toBe(false)
  })

  test('shows fallback notes text and skipped chip when update is skipped with empty notes', () => {
    useUpdateStore.setState({
      dialogOpen: true,
      state: {
        status: 'available',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: makeUpdate({ notes: '   ', skipped: true }),
        checkedAt: 1,
      },
    })
    const html = renderToStaticMarkup(<UpdateDialog />)
    expect(html).toContain('Описание изменений доступно на странице релиза GitHub.')
    expect(html).toContain('Версия пропущена')
    expect(captured.buttons.has('Пропустить версию')).toBe(false)
    expect(captured.buttons.has('Установить и перезапустить')).toBe(true)
  })

  test('locks dialog dismissal and shows determinate/indeterminate download progress and installing state', () => {
    useUpdateStore.setState({
      dialogOpen: true,
      state: {
        status: 'downloading',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: makeUpdate(),
        downloaded: 25 * 1024 * 1024,
        total: 50 * 1024 * 1024,
      },
    })

    const html = renderToStaticMarkup(<UpdateDialog />)
    expect(html).toContain('role="progressbar"')
    expect(html).toContain('aria-valuenow="50"')
    expect(html).toContain('motion-reduce:transition-none')
    expect(html).toContain('50%')
    expect(captured.dialogDismissible).toBe(false)
    expect(captured.buttons.get('Установить и перезапустить')?.disabled).toBe(true)
    expect(captured.buttons.get('Позже')?.disabled).toBe(true)
    expect(captured.buttons.get('Пропустить версию')?.disabled).toBe(true)

    captured.dialogOnClose!()
    expect(useUpdateStore.getState().dialogOpen).toBe(true)

    resetCaptured()
    useUpdateStore.setState({
      dialogOpen: true,
      state: {
        status: 'installing',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        update: makeUpdate(),
      },
    })
    const installingHtml = renderToStaticMarkup(<UpdateDialog />)
    expect(installingHtml).toContain('Устанавливаю обновление и перезапускаю…')
    expect(captured.dialogDismissible).toBe(false)
    captured.dialogOnClose!()
    expect(useUpdateStore.getState().dialogOpen).toBe(true)
  })

  test('renders externalPackage mode for rpm, deb, arch, and unknown with copyable command and openUrl', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    vi.stubGlobal('navigator', { clipboard: { writeText } })

    try {
      const cases = [
        {
          kind: 'rpm' as const,
          expectText: 'RPM-пакета (Fedora/openSUSE)',
          button: 'Скачать пакет (.rpm)',
          cmd: 'sudo dnf install ./smart-subtitle-0.6.0-1.x86_64.rpm',
          url: 'https://github.com/Tomato1337/smart-subtitles/releases/download/v0.6.0/smart-subtitle-0.6.0-1.x86_64.rpm',
        },
        {
          kind: 'deb' as const,
          expectText: 'DEB-пакета (Debian/Ubuntu)',
          button: 'Скачать пакет (.deb)',
          cmd: 'sudo apt install ./smart-subtitle_0.6.0_amd64.deb',
          url: 'https://github.com/Tomato1337/smart-subtitles/releases/download/v0.6.0/smart-subtitle_0.6.0_amd64.deb',
        },
        {
          kind: 'arch' as const,
          expectText: 'пакета Arch Linux',
          button: 'Скачать пакет (.pkg.tar.zst)',
          cmd: 'sudo pacman -U ./smart-subtitle-0.6.0-1-x86_64.pkg.tar.zst',
          url: 'https://github.com/Tomato1337/smart-subtitles/releases/download/v0.6.0/smart-subtitle-0.6.0-1-x86_64.pkg.tar.zst',
        },
      ]

      for (const c of cases) {
        resetCaptured()
        apiMock.openUrl.mockClear()
        writeText.mockClear()
        toastMock.mockClear()

        useUpdateStore.setState({
          dialogOpen: true,
          state: {
            status: 'available',
            currentVersion: '0.5.3',
            mode: 'externalPackage',
            packageKind: c.kind,
            update: makeUpdate({
              mode: 'externalPackage',
              packageKind: c.kind,
              downloadUrl: c.url,
              installCommand: c.cmd,
            }),
            checkedAt: 1,
          },
        })

        const html = renderToStaticMarkup(<UpdateDialog />)
        expect(html).toContain(c.expectText)
        expect(html).toContain(c.cmd)
        expect(captured.buttons.has(c.button)).toBe(true)

        captured.buttons.get(c.button)!.onClick!()
        expect(apiMock.openUrl).toHaveBeenCalledWith(c.url)

        captured.buttons.get('Скопировать')!.onClick!()
        await flushMicrotasks()
        expect(writeText).toHaveBeenCalledWith(c.cmd)
        expect(toastMock).toHaveBeenCalledWith('Команда скопирована')
      }

      // Unknown external build without downloadUrl or installCommand.
      resetCaptured()
      useUpdateStore.setState({
        dialogOpen: true,
        state: {
          status: 'available',
          currentVersion: '0.5.3',
          mode: 'externalPackage',
          packageKind: 'unknown',
          update: makeUpdate({
            mode: 'externalPackage',
            packageKind: 'unknown',
            downloadUrl: null,
            installCommand: null,
          }),
          checkedAt: 1,
        },
      })
      const unknownHtml = renderToStaticMarkup(<UpdateDialog />)
      expect(unknownHtml).toContain('Эта сборка не поддерживает автоматическую замену файла')
      expect(captured.buttons.has('Скопировать')).toBe(false)
      expect(captured.buttons.has('Открыть на GitHub')).toBe(true)
    } finally {
      vi.unstubAllGlobals()
    }
  })

  test('renders error state with retry (install when selfUpdate has update, check otherwise) and GitHub link', () => {
    const update = makeUpdate()
    apiMock.updateInstall.mockResolvedValueOnce(undefined)
    useUpdateStore.setState({
      dialogOpen: true,
      state: {
        status: 'error',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        message: 'Подпись не совпала',
        update,
        checkedAt: 1,
      },
    })

    const htmlWithUpdate = renderToStaticMarkup(<UpdateDialog />)
    expect(htmlWithUpdate).toContain('role="alert"')
    expect(htmlWithUpdate).toContain('Подпись не совпала')
    expect(captured.buttons.has('Открыть на GitHub')).toBe(true)

    captured.buttons.get('Повторить')!.onClick!()
    expect(apiMock.updateInstall).toHaveBeenCalledTimes(1)

    resetCaptured()
    apiMock.updateCheck.mockResolvedValueOnce({
      status: 'upToDate',
      currentVersion: '0.5.3',
      mode: 'selfUpdate',
      packageKind: null,
      checkedAt: 2,
    })
    useUpdateStore.setState({
      dialogOpen: true,
      state: {
        status: 'error',
        currentVersion: '0.5.3',
        mode: 'selfUpdate',
        packageKind: null,
        message: 'Нет соединения с GitHub',
        update: null,
        checkedAt: 1,
      },
    })
    const htmlCheckErr = renderToStaticMarkup(<UpdateDialog />)
    expect(htmlCheckErr).toContain('Нет соединения с GitHub')
    expect(captured.buttons.has('Открыть на GitHub')).toBe(false)

    captured.buttons.get('Повторить')!.onClick!()
    expect(apiMock.updateCheck).toHaveBeenCalledTimes(1)
  })
})
