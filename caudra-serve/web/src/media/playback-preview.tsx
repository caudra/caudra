import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"

import { changedSince, mediaError, mediaRequest, playTicket, sourceObjectUrl } from "./client"
import { useMediaTarget, useMediaWorktree } from "./context"
import { Download } from "./download"
import { mediaKey, type FileMedia } from "@/media/model"

const PLAYBACK_ERROR = "Could not play this media. Retry or download the file."
const MEDIA_ERR_NETWORK = 2
const MEDIA_ERR_SRC_NOT_SUPPORTED = 4

export function playbackSession(
  player: HTMLMediaElement,
  issue: (signal: AbortSignal) => Promise<{ url: string; expiresAt: string }>,
  report: (error: string) => void
) {
  const controller = new AbortController()
  let timer: ReturnType<typeof setTimeout> | undefined
  let pending = false
  let retried = false
  let playing = false
  let resume: { time: number; playing: boolean } | null = null

  const refresh = async () => {
    if (pending || controller.signal.aborted) return
    pending = true
    clearTimeout(timer)
    report("")
    try {
      const ticket = await issue(controller.signal)
      if (controller.signal.aborted) return
      const expires = Date.parse(ticket.expiresAt) - Date.now()
      if (expires <= 0) throw new Error("The playback ticket has expired.")
      if (player.hasAttribute("src")) resume ??= { time: player.currentTime, playing }
      player.src = ticket.url
      if (resume && (resume.playing || resume.time > 0)) {
        player.preload = "metadata"
        player.load()
      }
      timer = setTimeout(() => void refresh(), expires)
    } catch (error) {
      if (!controller.signal.aborted) report(mediaError(error))
    } finally {
      pending = false
    }
  }
  const metadata = () => {
    if (!resume) return
    const previous = resume
    resume = null
    if (previous.time > 0) player.currentTime = previous.time
    if (previous.playing)
      void player.play().catch((error) => {
        if (!controller.signal.aborted && error?.name !== "AbortError") report(mediaError(error))
      })
  }
  const play = () => {
    playing = true
    if (resume) resume.playing = true
  }
  const pause = () => {
    if (!resume && !player.error) playing = false
  }
  const loaded = () => {
    retried = false
  }
  const failed = () => {
    const code = player.error?.code
    if (!retried && (code === MEDIA_ERR_NETWORK || code === MEDIA_ERR_SRC_NOT_SUPPORTED)) {
      retried = true
      void refresh()
    } else report(PLAYBACK_ERROR)
  }
  player.addEventListener("loadedmetadata", metadata)
  player.addEventListener("loadeddata", loaded)
  player.addEventListener("play", play)
  player.addEventListener("pause", pause)
  player.addEventListener("error", failed)
  void refresh()
  return {
    refresh,
    dispose() {
      controller.abort()
      clearTimeout(timer)
      player.removeEventListener("loadedmetadata", metadata)
      player.removeEventListener("loadeddata", loaded)
      player.removeEventListener("play", play)
      player.removeEventListener("pause", pause)
      player.removeEventListener("error", failed)
      player.pause()
      player.removeAttribute("src")
      player.load()
    }
  }
}

/** Plays `item`. A worktree file whose source names a version plays at that version alone, and
 * `changed` hears when the file has left it. `preload` says how much the player loads before it
 * plays, `onPlayer` hears of the player element as it comes and goes, `actions` sit beside
 * Download, and `overlay` lies over a video's picture. */
export default function PlaybackPreview({
  item,
  changed,
  preload = "none",
  onPlayer,
  actions,
  overlay
}: {
  item: FileMedia
  changed?: () => void
  preload?: "none" | "metadata"
  onPlayer?: (player: HTMLMediaElement | null) => void
  actions?: ReactNode
  overlay?: ReactNode
}) {
  const player = useRef<HTMLMediaElement | null>(null)
  const session = useRef<ReturnType<typeof playbackSession> | null>(null)
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const [error, setError] = useState("")
  const key = mediaKey(item)
  const source = useRef(item.source)
  source.current = item.source
  const heard = useRef(changed)
  heard.current = changed
  const announce = useRef(onPlayer)
  announce.current = onPlayer
  const attachPlayer = useCallback((node: HTMLMediaElement | null) => {
    player.current = node
    announce.current?.(node)
  }, [])
  useEffect(() => {
    const element = player.current
    if (!element) return
    if (source.current.type === "revision") {
      session.current = null
      const controller = new AbortController()
      let url = ""
      sourceObjectUrl(source.current, controller.signal, worktree(), node, instance).then(
        (made) => {
          url = made
          if (controller.signal.aborted) URL.revokeObjectURL(made)
          else element.src = made
        },
        (failure) => {
          if (!controller.signal.aborted) setError(mediaError(failure))
        }
      )
      return () => {
        controller.abort()
        element.removeAttribute("src")
        if (url) URL.revokeObjectURL(url)
      }
    }
    const playback = playbackSession(
      element,
      (signal) =>
        playTicket(source.current, signal, worktree(), mediaRequest, node, instance).catch((error: unknown) => {
          if (changedSince(error)) heard.current?.()
          throw error
        }),
      setError
    )
    session.current = playback
    return () => playback.dispose()
  }, [key, item.kind, worktree, node, instance])
  return (
    <section
      className="flex min-h-0 flex-1 flex-col items-center justify-center gap-4 overflow-auto p-4"
      aria-label={`${item.kind === "audio" ? "Audio" : "Video"} preview`}
    >
      {item.kind === "audio" ? (
        <audio
          ref={attachPlayer}
          controls
          preload={preload}
          className="w-full max-w-lg"
          aria-label={item.title}
        />
      ) : (
        <div className="relative w-full">
          <video
            ref={attachPlayer}
            controls
            playsInline
            preload={preload}
            className="block max-h-80 w-full bg-muted"
            aria-label={item.title}
          />
          {overlay}
        </div>
      )}
      {error && (
        <>
          <p role="status" className="max-w-md text-center text-sm text-destructive">
            {error}
          </p>
          <button className="media-action" onClick={() => void session.current?.refresh()}>
            Retry playback
          </button>
        </>
      )}
      <div className="flex flex-wrap items-center justify-center gap-1">
        {actions}
        <Download source={item.source} title={item.title} />
      </div>
    </section>
  )
}
