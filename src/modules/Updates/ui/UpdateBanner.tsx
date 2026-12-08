import type { CSSProperties } from 'react'
import { Button, Icon, IconButton, Presence, Spinner } from '@tomato1337/m3e-react'
import { formatBytes } from '@/common/utilities/bytes'
import { downloadPercent } from '../lib/format'
import { useUpdateStore } from '../store/updateStore'

/**
 * Unobtrusive update banner for `HomeScreen` (never rendered inside `/player`).
 * Stays visible during download/install so the user can reopen the dialog.
 */
export function UpdateBanner() {
  const state = useUpdateStore((s) => s.state)
  const bannerDismissedVersion = useUpdateStore((s) => s.bannerDismissedVersion)
  const openDialog = useUpdateStore((s) => s.openDialog)
  const dismissBanner = useUpdateStore((s) => s.dismissBanner)

  const visible =
    state !== null &&
    ((state.status === 'available' && !state.update.skipped && bannerDismissedVersion !== state.update.version) ||
      state.status === 'downloading' ||
      state.status === 'installing')

  const renderContent = () => {
    if (!visible || !state) return null

    if (state.status === 'downloading') {
      const pct = downloadPercent(state.downloaded, state.total)
      const subtitle =
        pct !== null && state.total !== null
          ? `${pct}% · ${formatBytes(state.downloaded)} из ${formatBytes(state.total)}`
          : state.downloaded > 0
            ? `Загружено ${formatBytes(state.downloaded)}`
            : 'Подготовка загрузки…'
      return (
        <div
          role="status"
          className="m3e-motion-pop flex flex-wrap items-center gap-4 rounded-3xl bg-[var(--md-sys-color-primary-container)] py-2.5 pr-2.5 pl-5 text-[var(--md-sys-color-on-primary-container)] sm:rounded-full"
        >
          <Spinner size={22} width={2.5} className="shrink-0" />
          <div className="min-w-0 flex-1">
            <div className="type-title-small type-emph">Загружаю обновление v{state.update.version}</div>
            <div className="type-body-small tabular-nums opacity-90">{subtitle}</div>
          </div>
          <div className="ml-auto flex shrink-0 items-center gap-1">
            <Button variant="filled" size="sm" onClick={openDialog}>
              Подробнее
            </Button>
          </div>
        </div>
      )
    }

    if (state.status === 'installing') {
      return (
        <div
          role="status"
          className="m3e-motion-pop flex flex-wrap items-center gap-4 rounded-3xl bg-[var(--md-sys-color-primary-container)] py-2.5 pr-2.5 pl-5 text-[var(--md-sys-color-on-primary-container)] sm:rounded-full"
        >
          <Spinner size={22} width={2.5} className="shrink-0" />
          <div className="min-w-0 flex-1">
            <div className="type-title-small type-emph">Устанавливаю обновление v{state.update.version}</div>
            <div className="type-body-small opacity-90">Приложение скоро перезапустится…</div>
          </div>
          <div className="ml-auto flex shrink-0 items-center gap-1">
            <Button variant="filled" size="sm" onClick={openDialog}>
              Подробнее
            </Button>
          </div>
        </div>
      )
    }

    if (state.status === 'available') {
      const actionLabel = state.update.mode === 'selfUpdate' ? 'Обновить' : 'Подробнее'
      return (
        <div
          role="status"
          className="m3e-motion-pop flex flex-wrap items-center gap-4 rounded-3xl bg-[var(--md-sys-color-primary-container)] py-2.5 pr-2.5 pl-5 text-[var(--md-sys-color-on-primary-container)] sm:rounded-full"
        >
          <Icon name="system_update" size={24} className="shrink-0" />
          <div className="min-w-0 flex-1">
            <div className="type-title-small type-emph">Доступно обновление v{state.update.version}</div>
            <div className="type-body-small opacity-90">Текущая версия v{state.currentVersion}</div>
          </div>
          <div className="ml-auto flex shrink-0 items-center gap-1">
            <Button variant="filled" size="sm" onClick={openDialog}>
              {actionLabel}
            </Button>
            <IconButton
              icon="close"
              label="Позже"
              size="md"
              onClick={dismissBanner}
              style={{ '--m3e-icon-button-content': 'currentColor' } as CSSProperties}
            />
          </div>
        </div>
      )
    }

    return null
  }

  return <Presence>{renderContent()}</Presence>
}
