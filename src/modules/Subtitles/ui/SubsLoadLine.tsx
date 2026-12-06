import { usePlaybackStore } from '@/modules/Player'
import { useSubsStore } from '@/modules/Subtitles'

/**
 * Thin line under the timeline: how far the embedded track has been read. Stays visible in a warning
 * tone if loading was interrupted with partial cues, and disappears once the whole track is stored.
 */
export function SubsLoadLine() {
 const embedded = useSubsStore((s) => s.embedded)
 const duration = usePlaybackStore((s) => s.duration)
 const failedPartial = embedded?.phase === 'failed' && embedded.loadedCues > 0 && embedded.loadedUntil > 0
 if (embedded?.phase !== 'loading' && !failedPartial) return null
 const pct = duration > 0 ? Math.min(100, (embedded.loadedUntil / duration) * 100) : 0
 return (
  <div
   role="progressbar"
   aria-label={failedPartial ? 'Загружена часть субтитров' : 'Загрузка субтитров'}
   aria-valuemin={0}
   aria-valuemax={embedded.totalCues}
   aria-valuenow={embedded.loadedCues}
   className="relative h-0.5 w-full rounded-full bg-[var(--md-sys-color-surface-container-highest)]"
  >
   <div
    className={`absolute inset-y-0 left-0 rounded-full ${failedPartial ? 'bg-[var(--app-warning)]' : 'bg-[var(--md-sys-color-tertiary)]'}`}
    style={{ width: `${pct}%` }}
   />
  </div>
 )
}
