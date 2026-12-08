import type { LinuxPackageKind, UpdateInfo, UpdateState } from '@/common/types/ipc'

/** Returns the update payload attached to the current state, if any. */
export function extractUpdateInfo(state: UpdateState | null): UpdateInfo | null {
  if (!state) return null
  if (state.status === 'available' || state.status === 'downloading' || state.status === 'installing') {
    return state.update
  }
  if (state.status === 'error') {
    return state.update ?? null
  }
  return null
}

/** True while an update binary is actively downloading or being installed. */
export function isUpdateBusy(state: UpdateState | null): boolean {
  return state?.status === 'downloading' || state?.status === 'installing'
}

/** Formats an ISO release timestamp in Russian, or null when missing/unparseable. */
export function formatReleaseDate(pubDate: string | null): string | null {
  if (!pubDate) return null
  const ms = Date.parse(pubDate)
  if (Number.isNaN(ms)) return null
  return new Date(ms).toLocaleDateString('ru-RU', {
    day: 'numeric',
    month: 'long',
    year: 'numeric',
  })
}

/** Clamped whole-number download percentage (0–100), or null when total size is unknown. */
export function downloadPercent(downloaded: number, total: number | null): number | null {
  if (total === null || !Number.isFinite(total) || total <= 0) return null
  if (!Number.isFinite(downloaded) || downloaded <= 0) return 0
  return Math.min(100, Math.max(0, Math.round((downloaded / total) * 100)))
}

/** Russian explanation shown in `externalPackage` mode for the detected package format. */
export function packageKindDescription(kind: LinuxPackageKind | null): string {
  switch (kind) {
    case 'rpm':
      return 'Приложение установлено из RPM-пакета (Fedora/openSUSE). Скачайте новый пакет и обновите его через dnf.'
    case 'deb':
      return 'Приложение установлено из DEB-пакета (Debian/Ubuntu). Скачайте новый пакет и обновите его через apt.'
    case 'arch':
      return 'Приложение установлено из пакета Arch Linux. Скачайте новый пакет и обновите его через pacman.'
    default:
      return 'Эта сборка не поддерживает автоматическую замену файла. Скачайте свежий релиз со страницы GitHub.'
  }
}

/** Primary download button caption for `externalPackage` mode. */
export function downloadPackageLabel(kind: LinuxPackageKind | null): string {
  switch (kind) {
    case 'rpm':
      return 'Скачать пакет (.rpm)'
    case 'deb':
      return 'Скачать пакет (.deb)'
    case 'arch':
      return 'Скачать пакет (.pkg.tar.zst)'
    default:
      return 'Скачать обновление'
  }
}

/** Only https:// links from release notes are forwarded to `api.openUrl`. */
export function isSafeExternalUrl(href: string | undefined): href is string {
  return typeof href === 'string' && /^https:\/\//i.test(href.trim())
}
