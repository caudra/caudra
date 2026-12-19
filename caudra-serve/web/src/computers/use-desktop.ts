import { useCallback, useEffect, useRef, useState } from "react"

import type { ClientMessage } from "@/browser/schema"
import type { Fence } from "@/computers/api"
import {
  clipboardOverLimit,
  forDesktop,
  HEALTHY,
  MAX_CLIPBOARD_BYTES,
  nextHealth,
  type ClipboardResult,
  type Codec,
  type DesktopClientMessage,
  type DesktopControl,
  type DesktopCursor,
  type DesktopMessage,
  type DesktopRun,
  type GuestCursor,
  type Health,
  type Picture,
} from "@/computers/desktop"
import { CLIPBOARD_NEEDS_CONTROL, clipboardTooLarge, DISCONNECTED } from "@/computers/text"
import { signedIn } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import { connectViewer, type ConnectionState } from "#web/browser/connection"
import { usePageVisible } from "#web/hooks/use-page-visible"
import { formatBytes } from "#web/lib/bytes"
import type { ScreenFrame } from "#web/browser/screencast"
import { connectDesktop, type DesktopFrame } from "./desktop-client"

const NOUN = "Desktop"
const JPEG_ONLY: Codec[] = ["jpeg"]
const LOSSLESS_TOO: Codec[] = ["jpeg", "png"]

type Listener = (frame: DesktopFrame) => void
type Resolve = (result: ClipboardResult) => void
export type ScreenSize = { width: number; height: number }

const failed = (error: string): ClipboardResult => ({ text: "", truncated: false, error })

/** The desktop of computer `name` on `node` while the page is visible and `connectable`, its frames at `picture`: who
 * controls it, the run that drives it, where the agent's pointer last landed, how its frames keep up and how long they
 * took to decode, and its frames for the one screen that subscribes. `socket` changes with each live connection, and
 * `fresh` holds once that connection has told who controls the desktop and drawn a frame. With `fence`, the desktop
 * is that computer's at that boot, and another boot gets a new connection that holds nothing from the old one. */
export function useDesktop(node: NodeId, name: string, connectable: boolean, picture: Picture, fence?: Fence) {
  const visible = usePageVisible()
  const [attempt, setAttempt] = useState(0)
  const [connection, setConnection] = useState<ConnectionState>("connecting")
  const [reason, setReason] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [control, setControl] = useState<DesktopControl | null>(null)
  const [cursor, setCursor] = useState<DesktopCursor | null>(null)
  const [guestCursor, setGuestCursor] = useState<GuestCursor | null>(null)
  const [run, setRun] = useState<DesktopRun | null>(null)
  const [size, setSize] = useState<ScreenSize | null>(null)
  const [health, setHealth] = useState<Health>(HEALTHY)
  const [socket, setSocket] = useState(0)
  const [controlFresh, setControlFresh] = useState(false)
  const [frameFresh, setFrameFresh] = useState(false)
  const viewer = useRef<{ send: (message: DesktopClientMessage) => void } | null>(null)
  const live = useRef(false)
  const shown = useRef<DesktopControl | null>(null)
  const listener = useRef<Listener | null>(null)
  /** Frames that came before the screen subscribed or while it is frozen. Each draws over the ones before, so none is
   * dropped. */
  const waiting = useRef<DesktopFrame[]>([])
  const frozen = useRef(false)
  const drawn = useRef(false)
  const pending = useRef(new Map<number, Resolve>())
  const calls = useRef(0)
  const [decodeMs, setDecodeMs] = useState<number | null>(null)
  /** The decodes since the last stats: how many, and the milliseconds they took. */
  const decodes = useRef({ count: 0, ms: 0 })
  /** Whether this viewer decodes PNG, until one fails. */
  const lossless = useRef(true)
  const chosen = useRef(picture)

  useEffect(() => {
    chosen.current = picture
    if (live.current) viewer.current?.send({ type: "picture", mode: picture })
  }, [picture])

  const send = useCallback((message: ClientMessage) => {
    const sent = forDesktop(message, shown.current)
    if (sent) viewer.current?.send(sent)
  }, [])
  /** Gives the desktop a `width` by `height` screen, which only the user who controls it may. */
  const resize = useCallback((width: number, height: number) => {
    const held = shown.current
    if (held?.owner === "user") viewer.current?.send({ type: "resolution", width, height, generation: held.generation })
  }, [])
  /** Counts a frame's decode, and after a PNG that failed, asks for JPEG only from then on. */
  const decoded = useCallback((header: ScreenFrame["header"], ms: number | null) => {
    if (ms !== null) {
      decodes.current.count++
      decodes.current.ms += ms
    } else if (header.codec === "png" && lossless.current) {
      lossless.current = false
      viewer.current?.send({ type: "decodes", codecs: JPEG_ONLY })
    }
  }, [])
  const refresh = useCallback(() => viewer.current?.send({ type: "refresh" }), [])
  const subscribe = useCallback((next: Listener) => {
    listener.current = next
    if (!frozen.current) for (const frame of waiting.current.splice(0)) next(frame)
    return () => {
      if (listener.current === next) listener.current = null
    }
  }, [])
  /** Holds new frames back from the screen while `on`, so what it shows stays still, then draws them. */
  const freeze = useCallback((on: boolean) => {
    frozen.current = on
    if (!on && listener.current) for (const frame of waiting.current.splice(0)) listener.current(frame)
  }, [])
  /** The control generation the user holds the desktop at, null while they do not. */
  const holding = useCallback(() => (shown.current?.owner === "user" ? shown.current.generation : null), [])
  /** Reads the desktop's clipboard, or with `text`, sets it, while the user controls the desktop at `generation`: the
   * one they held when they asked, the current one unless given. */
  const clipboard = useCallback(
    (text: string | null, generation = holding()) =>
      new Promise<ClipboardResult>((resolve) => {
        if (!live.current || !viewer.current) return resolve(failed(DISCONNECTED))
        if (generation === null) return resolve(failed(CLIPBOARD_NEEDS_CONTROL))
        const over = text === null ? null : clipboardOverLimit(text)
        if (over !== null) return resolve(failed(clipboardTooLarge(formatBytes(over), formatBytes(MAX_CLIPBOARD_BYTES))))
        const id = ++calls.current
        pending.current.set(id, resolve)
        viewer.current.send(
          text === null ? { type: "clipboardRead", id, generation } : { type: "clipboardWrite", id, generation, text },
        )
      }),
    [holding],
  )
  const retry = useCallback(() => setAttempt((count) => count + 1), [])
  const dismissError = useCallback(() => setError(null), [])

  const id = fence?.id
  const boot = fence?.boot
  useEffect(() => {
    shown.current = null
    setControl(null)
    setCursor(null)
    setRun(null)
    setSize(null)
  }, [id, boot])

  useEffect(() => {
    if (!visible || !connectable) return
    const asked = pending.current
    const target = id === undefined || boot === undefined ? undefined : { id, boot }
    const opened = connectViewer<DesktopMessage, DesktopFrame, never, DesktopClientMessage>(
      (events) => connectDesktop(signedIn(fetch, localStorage), node, name, events, target),
      {
        state: (state, why) => {
          live.current = state === "live"
          if (state === "live") {
            setSocket((count) => count + 1)
            viewer.current?.send({ type: "decodes", codecs: lossless.current ? LOSSLESS_TOO : JPEG_ONLY })
            if (chosen.current !== "auto") viewer.current?.send({ type: "picture", mode: chosen.current })
          } else {
            decodes.current = { count: 0, ms: 0 }
            setDecodeMs(null)
            waiting.current = []
            drawn.current = false
            setGuestCursor(null)
            setHealth(HEALTHY)
            setControlFresh(false)
            setFrameFresh(false)
            for (const resolve of asked.values()) resolve(failed(why ?? DISCONNECTED))
            asked.clear()
          }
          setConnection(state)
          setReason(why ?? null)
        },
        frame: (frame) => {
          const { width, height } = frame.header
          setSize((shown) => (shown?.width === width && shown.height === height ? shown : { width, height }))
          if (!drawn.current) {
            drawn.current = true
            setFrameFresh(true)
          }
          if (listener.current && !frozen.current) listener.current(frame)
          else waiting.current.push(frame)
        },
        message: (message) => {
          switch (message.type) {
            case "control":
              shown.current = { owner: message.owner, generation: message.generation, hold: message.hold }
              setControl(shown.current)
              setControlFresh(true)
              if (message.owner === "user") setCursor(null)
              break
            case "agentCursor":
              setCursor({ x: message.x, y: message.y, action: message.action })
              break
            case "cursor":
              setGuestCursor({ png: message.png, x: message.x, y: message.y })
              break
            case "run":
              setRun({ driving: message.driving, step: message.step })
              break
            case "stats": {
              setHealth((health) => nextHealth(health, message, chosen.current))
              const { count, ms } = decodes.current
              if (count) setDecodeMs(ms / count)
              decodes.current = { count: 0, ms: 0 }
              break
            }
            case "clipboardResult": {
              const resolve = asked.get(message.id)
              asked.delete(message.id)
              resolve?.({ text: message.text, truncated: message.truncated, error: message.error })
              break
            }
            case "error":
              setError(message.message)
              break
          }
        },
      },
      undefined,
      NOUN,
    )
    viewer.current = opened
    return () => {
      opened.close()
      viewer.current = null
      live.current = false
      for (const resolve of asked.values()) resolve(failed(DISCONNECTED))
      asked.clear()
    }
  }, [node, name, visible, connectable, attempt, id, boot])

  return {
    connection,
    reason,
    error,
    dismissError,
    control,
    cursor,
    guestCursor,
    run,
    size,
    health,
    decodeMs,
    socket,
    drawn: frameFresh,
    fresh: connection === "live" && controlFresh && frameFresh,
    send,
    resize,
    decoded,
    refresh,
    subscribe,
    freeze,
    holding,
    clipboard,
    retry,
  }
}
