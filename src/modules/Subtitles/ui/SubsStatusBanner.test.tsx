import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { StateCreator } from 'zustand/vanilla'
import type { EmbeddedState } from '@/common/types/ipc'
import { formatEmbeddedFailure } from '../lib/embeddedBanner'

const { invokeMock, captured } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  captured: {
    buttons: new Map<string, () => void>(),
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

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}))

vi.mock('@/common/api/eventLog', () => ({
  logEvent: vi.fn(),
}))

vi.mock('@tomato1337/m3e-react', () => ({
  Presence: ({ children }: { children?: ReactNode }) => children ?? null,
  IconButton: () => null,
  Button: ({ onClick, children }: { onClick?: () => void; children?: ReactNode }) => {
    if (typeof children === 'string' && onClick) captured.buttons.set(children, onClick)
    return <button type="button">{children}</button>
  },
}))

vi.mock('@/modules/Hotkeys', () => ({
  keyLabel: (c: string) => c,
  useHotkeysStore: (sel: (s: { bindings: Record<string, string> }) => unknown) =>
    sel({ bindings: { offsetMinus: 'Minus', offsetPlus: 'Equal' } }),
}))

vi.mock('@/modules/Player', () => ({
  usePlaybackStore: (sel: (s: { duration: number }) => unknown) => sel({ duration: 3000 }),
}))

import { useSubsStore } from '../store/subsStore'
import { SubsLoadLine } from './SubsLoadLine'
import { SubsStatusBanner } from './SubsStatusBanner'

const embedded = (p: Partial<EmbeddedState> = {}): EmbeddedState => ({
  phase: 'failed',
  track: 'ENG',
  totalCues: 477,
  loadedCues: 280,
  loadedUntil: 1561,
  headUntil: 600,
  estBytes: 0,
  headBytes: 0,
  pieceBytes: 4 * 1024 * 1024,
  message: 'TorrServer вернул пустые данные (нули) — не хватает кеша',
  ...p,
})

function renderBanner(mediaId = 'm1', onChoose: () => void = () => {}) {
  captured.buttons.clear()
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return renderToStaticMarkup(
    <QueryClientProvider client={qc}>
      <SubsStatusBanner mediaId={mediaId} llmEnabled onChoose={onChoose} />
    </QueryClientProvider>,
  )
}

beforeEach(() => {
  invokeMock.mockReset()
  invokeMock.mockResolvedValue(undefined)
  captured.buttons.clear()
})

afterEach(() => {
  useSubsStore.getState().reset('m1', 0)
})

describe('formatEmbeddedFailure', () => {
  it('formats partial load with loaded count, total, timecode and Докачать action', () => {
    const view = formatEmbeddedFailure(embedded())
    expect(view.headline).toBe('Загружена только часть субтитров (280/477, до 26:01)')
    expect(view.detail).toBe('TorrServer вернул пустые данные (нули) — не хватает кеша')
    expect(view.actionLabel).toBe('Докачать')
  })

  it('formats zero-cue failure with Повторить action and strips legacy prefix', () => {
    const view = formatEmbeddedFailure(
      embedded({ loadedCues: 0, totalCues: 516, loadedUntil: 0, message: 'загрузка прервана: блок субтитров не найден' }),
    )
    expect(view.headline).toBe('Не удалось загрузить встроенные субтитры')
    expect(view.detail).toBe('блок субтитров не найден')
    expect(view.actionLabel).toBe('Повторить')
  })
})

describe('SubsStatusBanner and SubsLoadLine on embedded failure', () => {
  it('renders persistent partial failure banner and wires Докачать + Выбрать другие…', async () => {
    const st = useSubsStore.getState()
    st.reset('m1', 0)
    st.setStatus({ mediaId: 'm1', state: 'ready', source: 'embedded', exact: true })
    st.setEmbedded(embedded())

    const onChoose = vi.fn()
    const html = renderBanner('m1', onChoose)
    expect(html).toContain('Загружена только часть субтитров (280/477, до 26:01)')
    expect(html).toContain('TorrServer вернул пустые данные (нули)')
    expect(html).toContain('Докачать')
    expect(html).toContain('Выбрать другие…')

    captured.buttons.get('Докачать')?.()
    await Promise.resolve()
    expect(invokeMock).toHaveBeenCalledWith('subs_embedded_retry', { mediaId: 'm1' })

    captured.buttons.get('Выбрать другие…')?.()
    expect(onChoose).toHaveBeenCalledTimes(1)

    const lineHtml = renderToStaticMarkup(<SubsLoadLine />)
    expect(lineHtml).toContain('Загружена часть субтитров')
    expect(lineHtml).toContain('--app-warning')
  })

  it('renders full failure banner without duplicate not-found banner when 0 cues loaded', () => {
    const st = useSubsStore.getState()
    st.reset('m1', 0)
    st.setStatus({ mediaId: 'm1', state: 'none' })
    st.setEmbedded(embedded({ loadedCues: 0, totalCues: 516, loadedUntil: 0, message: 'блок субтитров не найден' }))

    const html = renderBanner()
    expect(html).toContain('Не удалось загрузить встроенные субтитры')
    expect(html).toContain('блок субтитров не найден')
    expect(html).toContain('Повторить')
    expect(html).toContain('Выбрать другие…')
    expect(html).not.toContain('Английские субтитры не найдены')

    // Zero loaded cues shows no partial bar under the timeline.
    expect(renderToStaticMarkup(<SubsLoadLine />)).toBe('')
  })

  it('shows resume progress chip while downloading resumed embedded cues', () => {
    const st = useSubsStore.getState()
    st.reset('m1', 0)
    st.setStatus({ mediaId: 'm1', state: 'downloading', message: 'докачиваю встроенные субтитры' })
    st.setEmbedded(embedded({ phase: 'loading', loadedCues: 280, totalCues: 477, message: null }))

    const html = renderBanner()
    expect(html).toContain('Докачиваю субтитры (280/477)…')
    expect(html).not.toContain('Загружена только часть субтитров')
  })
})
