import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test } from 'vitest'
import { PlayerContext, type PlayerController } from '../usePlayerController'
import { usePlaybackStore } from '../store/playback'
import { VideoSurface } from './VideoSurface'

function mockController(nativeVideo: boolean): PlayerController {
  return {
    videoRef: { current: null },
    nativeVideo,
    now: () => 0,
    isSeeking: () => false,
    setStageRect: () => {},
    seek: () => {},
    seekDebounced: () => {},
    togglePlay: () => {},
    play: () => {},
    pause: () => {},
    setRate: () => {},
    setVolume: () => {},
    toggleMute: () => {},
    changeAudio: () => {},
    audioIndex: () => 0,
  }
}

describe('VideoSurface', () => {
  test('renders transparent hole without <video> in native Wayland mpv mode', () => {
    usePlaybackStore.setState({ buffering: false, playing: true })
    const html = renderToStaticMarkup(
      <PlayerContext.Provider value={mockController(true)}>
        <VideoSurface />
      </PlayerContext.Provider>,
    )
    expect(html).toContain('bg-transparent')
    expect(html).not.toContain('bg-black')
    expect(html).not.toContain('<video')
  })

  test('renders black stage with <video> element in MSE fallback mode', () => {
    usePlaybackStore.setState({ buffering: false, playing: true })
    const html = renderToStaticMarkup(
      <PlayerContext.Provider value={mockController(false)}>
        <VideoSurface />
      </PlayerContext.Provider>,
    )
    expect(html).toContain('bg-black')
    expect(html).toContain('<video')
  })
})
