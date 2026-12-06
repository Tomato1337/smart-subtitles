import type { EmbeddedState } from '@/common/types/ipc'
import { formatTime } from '@/common/utilities/time'

export type EmbeddedFailureView = {
  headline: string
  detail: string | null
  actionLabel: 'Докачать' | 'Повторить'
}

/** Strips legacy backend wrapper prefix so the reason reads cleanly under the banner headline. */
function cleanReason(message: string | null | undefined): string | null {
  if (!message) return null
  const stripped = message.trim().replace(/^загрузка прервана:\s*/i, '').trim()
  return stripped.length > 0 ? stripped : null
}

/** Formats an interrupted embedded subtitle load for the persistent banner in SubsStatusBanner. */
export function formatEmbeddedFailure(embedded: EmbeddedState): EmbeddedFailureView {
  const detail = cleanReason(embedded.message)
  if (embedded.loadedCues > 0) {
    const until = embedded.loadedUntil > 0 ? `, до ${formatTime(embedded.loadedUntil)}` : ''
    const progress = embedded.totalCues > 0 ? `${embedded.loadedCues}/${embedded.totalCues}` : `${embedded.loadedCues}`
    return {
      headline: `Загружена только часть субтитров (${progress}${until})`,
      detail,
      actionLabel: 'Докачать',
    }
  }
  return {
    headline: 'Не удалось загрузить встроенные субтитры',
    detail,
    actionLabel: 'Повторить',
  }
}
