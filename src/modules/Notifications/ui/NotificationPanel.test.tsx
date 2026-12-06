import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { StateCreator } from 'zustand/vanilla'
import type { AppNotification } from '@/common/types/ipc'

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

vi.mock('@tanstack/react-router', () => ({
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: '/player' } }),
}))

vi.mock('@/modules/Session', () => ({
  useSessionStore: () => '',
}))

import { useNotifications } from '@/common/api/notify'
import { NOTIFICATION_VIRTUAL_THRESHOLD, NotificationCenter } from './NotificationCenter'

function makeItems(count: number): AppNotification[] {
  return Array.from({ length: count }, (_, i) => ({
    id: i + 1,
    level: i % 2 === 0 ? 'warn' : 'error',
    message: `Уведомление #${i + 1}: проверка отображения в плеере`,
    createdAt: 1_765_000_000 + i * 60,
  }))
}

afterEach(() => {
  useNotifications.setState({ items: [], live: [], open: false })
})

describe('NotificationPanel WebKit height regression tests', () => {
  it('renders <= threshold notifications directly with explicit max-height and without flex-1 collapse', () => {
    useNotifications.setState({ items: makeItems(3), live: [], open: true })
    const html = renderToStaticMarkup(<NotificationCenter />)
    expect(html).toContain('Уведомление #3')
    expect(html).toContain('Уведомление #1')
    expect(html).toContain('max-height:max(140px, calc(60vh - 60px))')
    expect(html).not.toContain('min-h-0 flex-1')
  })

  it('virtualizes > threshold notifications with definite height and bounded DOM nodes', () => {
    useNotifications.setState({ items: makeItems(NOTIFICATION_VIRTUAL_THRESHOLD + 80), live: [], open: true })
    const html = renderToStaticMarkup(<NotificationCenter />)
    const renderedRows = (html.match(/data-index="/g) ?? []).length
    expect(renderedRows).toBeGreaterThan(0)
    expect(renderedRows).toBeLessThan(30)
    expect(html).toContain('height:max(140px, calc(60vh - 60px))')
    expect(html).not.toContain('min-h-0 flex-1')
  })
})
