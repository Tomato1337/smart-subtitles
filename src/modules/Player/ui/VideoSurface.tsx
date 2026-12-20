import { useEffect, useRef } from 'react'
import { Icon, Spinner } from '@tomato1337/m3e-react'
import { usePlayer } from '../usePlayerController'
import { usePlaybackStore } from '../store/playback'

export function VideoSurface() {
  const p = usePlayer()
  const stageRef = useRef<HTMLDivElement | null>(null)
  const buffering = usePlaybackStore((s) => s.buffering)
  const playing = usePlaybackStore((s) => s.playing)

  useEffect(() => {
    if (!p.nativeVideo) return
    const el = stageRef.current
    if (!el) return
    const sync = () => {
      const r = el.getBoundingClientRect()
      p.setStageRect({
        x: r.left,
        y: r.top,
        width: r.width,
        height: r.height,
        visible: r.width > 0 && r.height > 0,
      })
    }
    sync()
    const ro = new ResizeObserver(sync)
    ro.observe(el)
    window.addEventListener('resize', sync)
    return () => {
      ro.disconnect()
      window.removeEventListener('resize', sync)
      p.setStageRect({ x: 0, y: 0, width: 0, height: 0, visible: false })
    }
  }, [p])

  return (
    <div
      ref={stageRef}
      className={`absolute inset-0 ${p.nativeVideo ? 'bg-transparent' : 'bg-black'}`}
      onClick={p.togglePlay}
    >
      {!p.nativeVideo && <video ref={p.videoRef} className="size-full object-contain" playsInline />}
      {buffering && (
        <div className="pointer-events-none absolute inset-0 flex items-center justify-center">
          <Spinner label="Загрузка" />
        </div>
      )}
      {!playing && !buffering && (
        <div className="pointer-events-none absolute inset-0 flex items-center justify-center">
          <span className="flex size-20 items-center justify-center rounded-full bg-[color-mix(in_srgb,var(--md-sys-color-scrim)_60%,transparent)] text-[var(--app-on-video)]">
            <Icon name="play_arrow" size={48} fill />
          </span>
        </div>
      )}
    </div>
  )
}
