import { createContext, useCallback, useContext, useEffect, useMemo, useRef, type RefObject } from 'react'
import { notify } from '@/common/api/notify'
import { api, errorText, onEvent } from '@/common/api/tauri'
import type { PlayerAction, PlayerRect, SessionState } from '@/common/types/ipc'
import { MseStream } from './lib/MseStream'
import { detectMseVideoCaps, rangeAt, toRanges } from './lib/mseBuffer'
import { WatchAccumulator } from './lib/watchAccumulator'
import { usePlaybackStore } from './store/playback'

export type PlayerController = {
  videoRef: RefObject<HTMLVideoElement | null>
  /** True when video renders natively in a Wayland subsurface behind transparent WebView UI. */
  nativeVideo: boolean
  /** Absolute media time in seconds. */
  now: () => number
  /** True while the active playback engine is completing a seek. */
  isSeeking: () => boolean
  /** Syncs the CSS bounding rect of the video viewport to the native subsurface backend. */
  setStageRect: (rect: PlayerRect) => void
  seek: (t: number) => void
  seekDebounced: (t: number) => void
  togglePlay: () => void
  play: () => void
  pause: () => void
  setRate: (r: number) => void
  setVolume: (v: number) => void
  toggleMute: () => void
  changeAudio: (index: number) => void
  /** The audio track chosen in the player right now: what a new card captures. */
  audioIndex: () => number
}

export const PlayerContext = createContext<PlayerController | null>(null)

export function usePlayer(): PlayerController {
  const c = useContext(PlayerContext)
  if (!c) throw new Error('usePlayer outside PlayerProvider')
  return c
}

const clamp = (x: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, x))

function sanitizePosition(t: number, duration: number): number {
  if (!Number.isFinite(t)) return 0
  if (Number.isFinite(duration) && duration > 0) return clamp(t, 0, Math.max(0, duration - 0.1))
  return Math.max(0, t)
}

function sameRect(a: PlayerRect | null, b: PlayerRect): boolean {
  return (
    a !== null &&
    a.visible === b.visible &&
    Math.round(a.x) === Math.round(b.x) &&
    Math.round(a.y) === Math.round(b.y) &&
    Math.round(a.width) === Math.round(b.width) &&
    Math.round(a.height) === Math.round(b.height)
  )
}

/** Owns the <video> element: MSE buffer over the backend stream, absolute-time seek, position persistence. */
export function useStreamingPlayer(session: SessionState): PlayerController {
  const videoRef = useRef<HTMLVideoElement | null>(null)
  const mseRef = useRef<MseStream | null>(null)
  const audioRef = useRef(session.audioIndex)
  const opNonce = useRef(0)
  const audioChain = useRef(Promise.resolve())
  const debounce = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const patch = usePlaybackStore.getState().patch
  const { sessionId, mediaId, duration } = session

  const now = useCallback(() => mseRef.current?.currentTime() ?? 0, [])
  const isSeeking = useCallback(() => !!videoRef.current?.seeking, [])
  const setStageRect = useCallback((_rect: PlayerRect) => {}, [])

  const sanitizeSeek = useCallback((t: number) => sanitizePosition(t, duration), [duration])

  const seek = useCallback(
    (t: number) => {
      const v = videoRef.current
      if (!v || !mseRef.current) return
      opNonce.current++
      const target = sanitizeSeek(t)
      patch({ absTime: target, lastSeekAt: Date.now() })
      if (mseRef.current.seek(target, !v.paused || usePlaybackStore.getState().playing) === 'stream') {
        patch({ buffering: true })
      }
    },
    [sanitizeSeek, patch],
  )

  const seekDebounced = useCallback(
    (t: number) => {
      patch({ absTime: sanitizeSeek(t) })
      clearTimeout(debounce.current)
      debounce.current = setTimeout(() => seek(t), 250)
    },
    [sanitizeSeek, seek, patch],
  )

  // Initial open + element events + ticker.
  useEffect(() => {
    const v = videoRef.current
    if (!v) return
    const caps = detectMseVideoCaps()
    const mse = new MseStream(
      v,
      duration,
      (t, opts) =>
        api
          .mediaOpenStream(sessionId, t, audioRef.current, {
            hevc: opts?.forceTranscode ? false : caps.hevc,
            hevc10: opts?.forceTranscode ? false : caps.hevc10,
          })
          .then((s) => s.url),
      (m) => {
        patch({ buffering: false })
        notify('error', m)
      },
    )
    mseRef.current = mse
    const off = <K extends keyof HTMLElementEventMap>(n: K, f: () => void) => {
      v.addEventListener(n, f)
      return () => v.removeEventListener(n, f)
    }
    const watch = new WatchAccumulator(15)
    const flushWatch = () => {
      const sec = watch.flush()
      if (sec) void api.watchTick(mediaId, sec)
    }

    const offs = [
      off('playing', () => patch({ playing: true, buffering: false })),
      off('pause', () => {
        patch({ playing: false })
        flushWatch()
      }),
      off('waiting', () => { if (!mse.isFatal()) patch({ buffering: true }) }),
      off('canplay', () => patch({ buffering: false })),
      off('error', () => {
        if (mse.isFatal()) return patch({ buffering: false })
        // MseStream handles decode errors first and may already have cleared video.error by rebuilding.
        if (!v.error || v.error.code === MediaError.MEDIA_ERR_DECODE) return patch({ buffering: true })
        if (v.getAttribute('src')) notify('error', `Ошибка видео (код ${v.error.code}): ${v.error.message}`)
      }),
    ]
    patch({ duration, absTime: session.resumeAt, playing: false, buffering: true, rate: 1, hdrMode: 'sdr' })
    v.defaultPlaybackRate = 1
    v.playbackRate = 1
    mse.seek(session.resumeAt, true)

    const tick = setInterval(() => {
      if (!mseRef.current) return
      const abs = mse.currentTime()
      const end = rangeAt(toRanges(v.buffered), abs)?.[1] ?? abs
      const s = usePlaybackStore.getState()
      if (!v.paused && !v.seeking) patch({ absTime: abs, bufferedEnd: end })
      else if (s.bufferedEnd !== end) patch({ bufferedEnd: end })
      const sec = watch.sample(Date.now(), !v.paused && !v.seeking && !s.buffering)
      if (sec) void api.watchTick(mediaId, sec)
      mse.maintain()
    }, 100)
    const save = setInterval(() => {
      const t = mse.currentTime()
      if (t > 0) void api.mediaSavePosition(mediaId, t)
    }, 5000)

    return () => {
      clearInterval(tick)
      clearInterval(save)
      clearTimeout(debounce.current)
      for (const o of offs) o()
      flushWatch()
      const t = mse.currentTime()
      if (t > 0) void api.mediaSavePosition(mediaId, t)
      mse.destroy()
      mseRef.current = null
    }
  }, [sessionId])

  return useMemo<PlayerController>(
    () => ({
      videoRef,
      nativeVideo: false,
      now,
      isSeeking,
      setStageRect,
      audioIndex: () => audioRef.current,
      seek,
      seekDebounced,
      togglePlay: () => {
        const v = videoRef.current
        if (!v) return
        if (v.paused) void v.play().catch(() => { })
        else v.pause()
      },
      play: () => void videoRef.current?.play().catch(() => { }),
      pause: () => videoRef.current?.pause(),
      setRate: (r) => {
        const rate = clamp(Math.round(r * 100) / 100, 0.5, 2)
        // defaultPlaybackRate survives the load() of a stream restart; playbackRate alone resets to it.
        if (videoRef.current) { videoRef.current.playbackRate = rate; videoRef.current.defaultPlaybackRate = rate }
        patch({ rate })
      },
      setVolume: (vol) => {
        const x = clamp(vol, 0, 1)
        if (videoRef.current) { videoRef.current.volume = x; videoRef.current.muted = false }
        patch({ volume: x, muted: false })
      },
      toggleMute: () => {
        const v = videoRef.current
        if (!v) return
        v.muted = !v.muted
        patch({ muted: v.muted })
      },
      changeAudio: (index) => {
        const nonce = ++opNonce.current
        audioRef.current = index
        void api.mediaSetAudio(mediaId, index)
        const mse = mseRef.current
        if (!mse) return
        // now() is 0 until the first stream is attached: fall back to the position the UI shows.
        const fallbackT = now() || usePlaybackStore.getState().absTime
        const fallbackPlay = !(videoRef.current?.paused ?? true)
        patch({ buffering: true })
        audioChain.current = audioChain.current.then(async () => {
          if (mseRef.current !== mse || opNonce.current !== nonce) return
          await mse.clear()
          if (mseRef.current !== mse || opNonce.current !== nonce) return
          const latestT = usePlaybackStore.getState().absTime
          const t = Number.isFinite(latestT) && latestT > 0 ? latestT : fallbackT
          const play = videoRef.current ? !videoRef.current.paused : fallbackPlay
          mse.restart(Number.isFinite(t) ? t : 0, play)
        })
      },
    }),
    [now, isSeeking, setStageRect, seek, seekDebounced, mediaId, patch],
  )
}

/** Owns the embedded Wayland `libmpv` HDR/SDR subsurface backend via Tauri IPC + events. */
export function useNativePlayer(session: SessionState, onFallbackToMse: () => void): PlayerController {
  const videoRef = useRef<HTMLVideoElement | null>(null)
  const audioRef = useRef(session.audioIndex)
  const timeRef = useRef(session.resumeAt)
  const seekingRef = useRef(false)
  const playingRef = useRef(false)
  const openedRef = useRef(false)
  const pendingActionsRef = useRef<PlayerAction[]>([])
  const stageRectRef = useRef<PlayerRect>({ x: 0, y: 0, width: 0, height: 0, visible: false })
  const lastSentRectRef = useRef<PlayerRect | null>(null)
  const debounce = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const fallbackRef = useRef(onFallbackToMse)
  fallbackRef.current = onFallbackToMse
  const patch = usePlaybackStore.getState().patch
  const { sessionId, mediaId, duration } = session

  const sendAction = useCallback((action: PlayerAction) => {
    if (!openedRef.current) {
      pendingActionsRef.current.push(action)
      return
    }
    void api.playerCommand(action).catch(() => {})
  }, [])

  const now = useCallback(() => timeRef.current, [])
  const isSeeking = useCallback(() => seekingRef.current, [])

  const setStageRect = useCallback((rect: PlayerRect) => {
    stageRectRef.current = rect
    if (!openedRef.current) return
    if (sameRect(lastSentRectRef.current, rect)) return
    lastSentRectRef.current = rect
    void api.playerSetRect(rect).catch(() => {})
  }, [])

  const sanitizeSeek = useCallback((t: number) => sanitizePosition(t, duration), [duration])

  const seek = useCallback(
    (t: number) => {
      const target = sanitizeSeek(t)
      timeRef.current = target
      seekingRef.current = true
      patch({ absTime: target, lastSeekAt: Date.now(), buffering: true })
      sendAction({ kind: 'seek', at: target })
    },
    [sanitizeSeek, patch, sendAction],
  )

  const seekDebounced = useCallback(
    (t: number) => {
      const target = sanitizeSeek(t)
      timeRef.current = target
      patch({ absTime: target })
      clearTimeout(debounce.current)
      debounce.current = setTimeout(() => seek(target), 150)
    },
    [sanitizeSeek, seek, patch],
  )

  useEffect(() => {
    let alive = true
    openedRef.current = false
    pendingActionsRef.current = []
    lastSentRectRef.current = null
    timeRef.current = session.resumeAt
    seekingRef.current = false
    playingRef.current = false

    const watch = new WatchAccumulator(15)
    const flushWatch = () => {
      const sec = watch.flush()
      if (sec) void api.watchTick(mediaId, sec)
    }

    patch({
      duration,
      absTime: session.resumeAt,
      bufferedEnd: session.resumeAt,
      playing: false,
      buffering: true,
      rate: 1,
      hdrMode: session.videoHdr ? 'pq' : 'sdr',
    })

    const unlisteners: Array<() => void> = []
    void onEvent('player:state', (st) => {
      if (!alive || st.sessionId !== sessionId) return
      const wasPlaying = playingRef.current
      timeRef.current = st.absTime
      seekingRef.current = st.seeking
      playingRef.current = st.playing
      if (wasPlaying && !st.playing) flushWatch()
      patch({
        absTime: st.absTime,
        bufferedEnd: st.bufferedEnd,
        playing: st.playing,
        buffering: st.buffering,
        rate: st.rate,
        volume: st.volume,
        muted: st.muted,
        hdrMode: st.hdrMode,
      })
    }).then((fn) => {
      if (alive) unlisteners.push(fn)
      else fn()
    })

    void onEvent('player:error', (err) => {
      if (!alive) return
      patch({ buffering: false })
      notify('error', err.message)
    }).then((fn) => {
      if (alive) unlisteners.push(fn)
      else fn()
    })

    const initRect = stageRectRef.current
    lastSentRectRef.current = initRect
    void api
      .playerOpen(sessionId, session.resumeAt, audioRef.current, initRect)
      .then(() => {
        if (!alive) {
          void api.playerClose().catch(() => {})
          return
        }
        openedRef.current = true
        // Sync latest rect if layout changed while player_open was initializing.
        const latestRect = stageRectRef.current
        if (!sameRect(lastSentRectRef.current, latestRect)) {
          lastSentRectRef.current = latestRect
          void api.playerSetRect(latestRect).catch(() => {})
        }
        // Replay any pause/seek/rate actions issued before libmpv finished opening.
        const queued = pendingActionsRef.current.splice(0)
        for (const action of queued) {
          void api.playerCommand(action).catch(() => {})
        }
      })
      .catch((e) => {
        if (!alive) return
        notify('warn', `Не удалось запустить нативный HDR-движок, переходим на встроенный плеер: ${errorText(e)}`)
        fallbackRef.current()
      })

    const tick = setInterval(() => {
      const s = usePlaybackStore.getState()
      const sec = watch.sample(Date.now(), playingRef.current && !seekingRef.current && !s.buffering)
      if (sec) void api.watchTick(mediaId, sec)
    }, 250)

    const save = setInterval(() => {
      const t = timeRef.current
      if (t > 0) void api.mediaSavePosition(mediaId, t)
    }, 5000)

    return () => {
      alive = false
      openedRef.current = false
      clearInterval(tick)
      clearInterval(save)
      clearTimeout(debounce.current)
      for (const off of unlisteners) off()
      flushWatch()
      const t = timeRef.current
      if (t > 0) void api.mediaSavePosition(mediaId, t)
      void api.playerClose().catch(() => {})
    }
  }, [sessionId])

  return useMemo<PlayerController>(
    () => ({
      videoRef,
      nativeVideo: true,
      now,
      isSeeking,
      setStageRect,
      audioIndex: () => audioRef.current,
      seek,
      seekDebounced,
      togglePlay: () => {
        const nextPlaying = !usePlaybackStore.getState().playing
        playingRef.current = nextPlaying
        patch({ playing: nextPlaying })
        sendAction({ kind: nextPlaying ? 'play' : 'pause' })
      },
      play: () => {
        playingRef.current = true
        patch({ playing: true })
        sendAction({ kind: 'play' })
      },
      pause: () => {
        playingRef.current = false
        patch({ playing: false })
        sendAction({ kind: 'pause' })
      },
      setRate: (r) => {
        const rate = clamp(Math.round(r * 100) / 100, 0.5, 2)
        patch({ rate })
        sendAction({ kind: 'setRate', rate })
      },
      setVolume: (vol) => {
        const volume = clamp(vol, 0, 1)
        patch({ volume, muted: false })
        sendAction({ kind: 'setVolume', volume })
      },
      toggleMute: () => {
        const muted = !usePlaybackStore.getState().muted
        patch({ muted })
        sendAction({ kind: 'setMute', muted })
      },
      changeAudio: (index) => {
        audioRef.current = index
        void api.mediaSetAudio(mediaId, index)
        sendAction({ kind: 'setAudio', index })
      },
    }),
    [now, isSeeking, setStageRect, seek, seekDebounced, mediaId, patch, sendAction],
  )
}
