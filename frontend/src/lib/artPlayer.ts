import type Artplayer from 'artplayer'
import { readDanmakuOptions } from './danmakuOptions'

export type { Artplayer }

/** Loads the player on first use; the rest of the app does not need it. */
export async function loadArtPlayer() {
  const [{ default: Player }, { default: danmakuPanel }] = await Promise.all([
    import('artplayer'),
    import('artplayer-plugin-danmuku'),
  ])
  Player.LOG_VERSION = false
  // Labels show one decimal only.
  Player.PLAYBACK_RATE = [0.5, 0.8, 1, 1.2, 1.5, 2, 3]

  return (container: HTMLDivElement): Artplayer => {
    const art = new Player({
      container,
      url: '',
      lang: 'zh-cn',
      theme: 'var(--mrd-accent)',
      volume: 1,
      autoplay: true,
      setting: true,
      playbackRate: true,
      aspectRatio: true,
      pip: true,
      airplay: true,
      fullscreen: true,
      miniProgressBar: true,
      lock: true,
      fastForward: true,
      autoOrientation: true,
      // The cinema has its own, which also work before the first click.
      hotkey: false,
      plugins: [
        // Only its switch and panel: it walks the whole list for every comment, far too slow for a
        // film with 100,000 of them. `DanmakuLayer` draws.
        danmakuPanel({
          danmuku: [],
          emitter: false,
          // Keeps the panel in the control bar on phones.
          width: 0,
          FONT_SIZE: { min: 12, max: 48 },
          ...readDanmakuOptions(),
        }),
      ],
    })
    // Its handler reloads the same source over and over; the cinema converts the film instead.
    art.off('video:error')
    return art
  }
}
