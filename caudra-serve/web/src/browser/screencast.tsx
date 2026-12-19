import { useEffect, useImperativeHandle, useRef, useState, type ReactNode, type Ref } from "react"
import { flushSync } from "react-dom"
import { KeyboardIcon } from "lucide-react"
import { useTouchTargets } from "#web/hooks/use-mobile"
import { copiedLabel, sayCopied } from "#web/lib/clipboard"
import { AreaSelect, type AreaControl } from "./area-select"
import {
  clickCounter,
  keyMessage,
  modifiers,
  mouseButton,
  point,
  resizeMessage,
  touchGesture,
  touchPoints,
  wheelDelta
} from "./input"
import type { ClientMessage, PageCursor, ServerMessage } from "@/browser/schema"

const ESCAPE_WINDOW_MS = 600
const SELECTION = "Selection"
const TEXT_ANCHOR = "\u200b"
const TOUCH_EVENTS = {
  touchstart: "touchStart",
  touchmove: "touchMove",
  touchend: "touchEnd",
  touchcancel: "touchCancel"
} as const
type Cursor = Pick<Extract<ServerMessage, { type: "agentCursor" }>, "x" | "y" | "action">
/** A frame to draw: a whole `width` by `height` picture, or with `rect`, `[x, y, width, height]`
 * of a screen that size, drawn over the frames before it. The image is a JPEG unless `codec` says
 * otherwise. */
export type ScreenFrame = {
  header: {
    seq: number
    width: number
    height: number
    rect?: readonly [number, number, number, number]
    codec?: "jpeg" | "png"
  }
  jpeg: Uint8Array
}
/** Grab mode as a view sees it: `pick` reports a pick as it starts, and whether the user holds
 * Shift to keep picking. */
export type GrabControl = {
  on: boolean
  pick: (keep: boolean) => void
  cancel: () => void
}
/** What a view does to its screencast: lets the keyboard go, and reads the canvas it draws on. */
export type ScreencastHandle = {
  release: () => void
  canvas: () => HTMLCanvasElement | null
}
export type BrowserViewProps = {
  subscribe: (listener: (frame: ScreenFrame) => void) => () => void
  send: (message: ClientMessage) => void
  ack: (message: ClientMessage) => void
  enabled: boolean
  cursor: Cursor | null
  /** The page's own mouse cursor under the pointer, which the screencast's canvas takes while input
   * reaches the page and grab mode is off: a keyword, or a desktop guest's pointer image. */
  pageCursor?: PageCursor | string | null
  /** Marks where `cursor` points on the screen, for a screen whose frames draw no pointer. */
  marksCursor?: boolean
  selection: string
  grab?: GrabControl
  /** Adds text from the page to the composer, null without a session. */
  quote?: ((text: string) => void) | null
  /** The title of the session `quote` adds to. */
  target?: string | null
  /** Set while the user drags out a screenshot's area. */
  area?: AreaControl | null
  /** What the canvas is called to assistive technology. */
  label?: string
  /** Sends touches as mouse and wheel input, for a screen that takes no touch: a tap clicks, a
   * finger that rests first drags, and a swipe scrolls. */
  touchAsMouse?: boolean
  /** Sends what the on-screen keyboard types only as committed text, for a screen where a key
   * press types too, and copy and cut as the keys that do them there. */
  typedAsText?: boolean
  /** Asks for the whole screen again after a frame that did not decode, instead of acknowledging
   * it. */
  refresh?: () => void
  /** Hears how many milliseconds each frame took to decode, or null for one that did not. */
  onDecode?: (header: ScreenFrame["header"], ms: number | null) => void
  /** Hears whether the canvas holds the keyboard, for a view that says so itself instead of the
   * hint over the stage. */
  onFocusChange?: (focused: boolean) => void
  /** Hears that the user let the keyboard go. */
  onRelease?: () => void
  handle?: Ref<ScreencastHandle>
  /** Says what the agent's pointer does over the stage. */
  agentAction?: boolean
  /** Offers a touch screen's on-screen keyboard. */
  keyboardButton?: boolean
  /** Drawn over the canvas, inside the stage that scrolls with it. */
  children?: ReactNode
}

/** Draws a decoded frame of a `header.width` by `header.height` page or screen, then frees its
 * bitmap. Setting a canvas size reallocates its backing store even to the same value, so only a
 * new size does. */
function paint(element: HTMLCanvasElement, bitmap: ImageBitmap, header: ScreenFrame["header"]) {
  try {
    const [x, y, width, height] = header.rect ?? [0, 0, bitmap.width, bitmap.height]
    const size = header.rect ? header : bitmap
    if (element.width !== size.width) element.width = size.width
    if (element.height !== size.height) element.height = size.height
    element.style.aspectRatio = `${header.width} / ${header.height}`
    element.getContext("2d")?.drawImage(bitmap, x, y, width, height)
    element.dataset.frame = String(header.seq)
  } finally {
    bitmap.close()
  }
}

export default function Screencast({
  subscribe,
  send,
  ack,
  enabled,
  cursor,
  pageCursor,
  marksCursor = false,
  selection,
  grab,
  area,
  label = "Browser page",
  touchAsMouse = false,
  typedAsText = false,
  refresh,
  onDecode,
  onFocusChange,
  onRelease,
  handle,
  agentAction = true,
  keyboardButton = true,
  children
}: BrowserViewProps) {
  const grabbing = grab?.on ?? false
  const touch = useTouchTargets()
  const stage = useRef<HTMLDivElement>(null)
  const canvas = useRef<HTMLCanvasElement>(null)
  const keyboard = useRef<HTMLTextAreaElement>(null)
  const [focused, setFocused] = useState(false)
  const [mobileKeyboard, setMobileKeyboard] = useState(false)
  const [frameError, setFrameError] = useState(false)
  const viewport = useRef({ width: 1, height: 1 })
  /** CSS pixels per screen pixel on the canvas as shown. */
  const [scale, setScale] = useState(0)
  const composing = useRef(false)
  const heldKeys = useRef(new Map<string, ReturnType<typeof keyMessage>>())
  const escape = useRef(0)
  const [countClick] = useState(clickCounter)

  useEffect(() => {
    const element = canvas.current!
    let disposed = false
    let newest = -1
    /** The rectangles drawn so far, which the next waits for: each draws over the ones before. */
    let drawn = Promise.resolve()
    const unsubscribe = subscribe((frame) => {
      const { header, jpeg } = frame
      newest = header.seq
      const started = performance.now()
      const decoded = createImageBitmap(
        new Blob([new Uint8Array(jpeg)], { type: `image/${header.codec ?? "jpeg"}` })
      ).then((bitmap) => {
        onDecode?.(header, performance.now() - started)
        return bitmap
      })
      const shown = (header.rect ? drawn.then(() => decoded) : decoded)
        .then((bitmap) => {
          if (disposed || (!header.rect && header.seq !== newest)) {
            bitmap.close()
            return true
          }
          const resized = viewport.current.width !== header.width
          viewport.current = { width: header.width, height: header.height }
          paint(element, bitmap, header)
          if (resized) setScale(element.getBoundingClientRect().width / header.width)
          setFrameError(false)
          return true
        })
        .catch(() => {
          if (disposed) return false
          setFrameError(true)
          onDecode?.(header, null)
          return false
        })
        .then((painted) => {
          if (disposed) return
          if (painted || !refresh) ack({ type: "ack", seq: header.seq })
          else refresh()
        })
      if (header.rect) drawn = shown
    })
    return () => {
      disposed = true
      unsubscribe()
    }
  }, [subscribe, ack, refresh, onDecode])

  useEffect(() => {
    if (!marksCursor) return
    const element = canvas.current!
    const observer = new ResizeObserver(() =>
      setScale(element.getBoundingClientRect().width / viewport.current.width),
    )
    observer.observe(element)
    return () => observer.disconnect()
  }, [marksCursor])

  useEffect(() => {
    const element = stage.current!
    let last = ""
    const resize = () => {
      const rect = element.getBoundingClientRect()
      if (!rect.width || !rect.height) return
      const message = resizeMessage(rect, devicePixelRatio, matchMedia("(pointer: coarse)").matches)
      const next = JSON.stringify(message)
      if (next !== last) {
        last = next
        ack(message)
      }
    }
    const observer = new ResizeObserver(resize)
    observer.observe(element)
    window.addEventListener("resize", resize)
    resize()
    return () => {
      observer.disconnect()
      window.removeEventListener("resize", resize)
    }
  }, [ack])

  useEffect(() => {
    const element = canvas.current!
    const wheel = (event: WheelEvent) => {
      if (
        !enabled ||
        (document.activeElement !== element && document.activeElement !== keyboard.current)
      )
        return
      event.preventDefault()
      send({
        type: "wheel",
        ...point(event.clientX, event.clientY, element.getBoundingClientRect(), viewport.current),
        ...wheelDelta(event, viewport.current.height),
        modifiers: modifiers(event)
      })
    }
    const pick = (event: TouchEvent) => {
      const [at] = touchPoints(
        Array.from(event.changedTouches),
        element.getBoundingClientRect(),
        viewport.current
      )
      if (!at) return
      const mouse = { type: "mouse", x: at.x, y: at.y, clickCount: 1 } as const
      send({ ...mouse, event: "mouseMoved", button: "none" })
      if (event.type !== "touchend") return
      send({ ...mouse, event: "mousePressed", button: "left", buttons: 1 })
      send({ ...mouse, event: "mouseReleased", button: "left" })
    }
    const gesture = touchGesture()
    const mouseTouch = (event: TouchEvent) => {
      const [finger] = Array.from(event.changedTouches)
      if (!finger || (event.type === "touchstart" && event.touches.length > 1)) return
      const client = { x: finger.clientX, y: finger.clientY }
      const at = { client, at: point(client.x, client.y, element.getBoundingClientRect(), viewport.current) }
      const now = performance.now()
      const messages =
        event.type === "touchstart" ? (gesture.start(at, now), [])
        : event.type === "touchmove" ? gesture.move(at, now)
        : event.type === "touchend" ? gesture.end()
        : gesture.cancel()
      for (const message of messages) send(message)
    }
    const touch = (event: TouchEvent) => {
      if (!enabled) return
      event.preventDefault()
      if (grabbing) return pick(event)
      if (touchAsMouse) return mouseTouch(event)
      if (event.type === "touchstart") element.focus({ preventScroll: true })
      send({
        type: "touch",
        event: TOUCH_EVENTS[event.type as keyof typeof TOUCH_EVENTS],
        points: touchPoints(
          Array.from(event.touches),
          element.getBoundingClientRect(),
          viewport.current
        )
      })
    }
    element.addEventListener("wheel", wheel, { passive: false })
    for (const type of Object.keys(TOUCH_EVENTS))
      element.addEventListener(type, touch as EventListener, {
        passive: false
      })
    return () => {
      element.removeEventListener("wheel", wheel)
      for (const type of Object.keys(TOUCH_EVENTS))
        element.removeEventListener(type, touch as EventListener)
    }
  }, [send, enabled, grabbing, touchAsMouse])

  const releaseKeys = () => {
    for (const key of heldKeys.current.values()) send(key)
    heldKeys.current.clear()
  }
  const forwardKey = (event: React.KeyboardEvent, down: boolean, text = true) => {
    const key = event.code || event.key
    if (down) heldKeys.current.set(key, { ...keyMessage(event, false), modifiers: 0 })
    else heldKeys.current.delete(key)
    send(keyMessage(event, down, text))
  }
  const release = () => {
    releaseKeys()
    if (!touchAsMouse) send({ type: "touch", event: "touchCancel", points: [] })
    if (composing.current && !typedAsText) send({ type: "ime", text: "", selStart: 0, selEnd: 0 })
    composing.current = false
    keyboard.current?.blur()
    canvas.current?.blur()
    setMobileKeyboard(false)
    setFocused(false)
    onRelease?.()
  }
  useImperativeHandle(handle, () => ({ release, canvas: () => canvas.current }))
  useEffect(() => {
    onFocusChange?.(focused)
  }, [focused, onFocusChange])
  const handleKey = (event: React.KeyboardEvent, down: boolean) => {
    if (event.target !== canvas.current && event.target !== keyboard.current) return
    event.stopPropagation()
    if (!enabled || event.nativeEvent.isComposing || composing.current) return
    if (event.key === "Unidentified" || event.keyCode === 229) return
    if (down && event.key === "Escape") {
      const now = performance.now()
      if (escape.current && now - escape.current < ESCAPE_WINDOW_MS) {
        event.preventDefault()
        release()
        return
      }
      escape.current = now
    }
    const shortcut = (event.ctrlKey || event.metaKey) && event.key.toLowerCase()
    if (shortcut === "v" || (!typedAsText && (shortcut === "c" || shortcut === "x"))) {
      return
    }
    if (
      event.target === keyboard.current &&
      event.key.length === 1 &&
      !event.ctrlKey &&
      !event.metaKey
    ) {
      if (!typedAsText) forwardKey(event, down, false)
      return
    }
    event.preventDefault()
    forwardKey(event, down)
  }
  const mouse = (
    event: React.PointerEvent<HTMLCanvasElement>,
    kind: "mousePressed" | "mouseReleased" | "mouseMoved"
  ) => {
    if (event.pointerType === "touch" || !enabled) return
    if (kind === "mousePressed") {
      if (grabbing) grab?.pick(event.shiftKey)
      event.preventDefault()
      keyboard.current?.focus({ preventScroll: true })
      event.currentTarget.setPointerCapture(event.pointerId)
    }
    send({
      type: "mouse",
      event: kind,
      ...point(
        event.clientX,
        event.clientY,
        event.currentTarget.getBoundingClientRect(),
        viewport.current
      ),
      button: mouseButton(event),
      buttons: event.buttons,
      clickCount: countClick(event),
      modifiers: modifiers(event)
    })
  }
  return (
    <div
      className="browser-view"
      onKeyDown={(event) => handleKey(event, true)}
      onKeyUp={(event) => handleKey(event, false)}
      onPaste={(event) => {
        event.preventDefault()
        event.stopPropagation()
        if (enabled)
          send({
            type: "paste",
            text: event.clipboardData.getData("text/plain")
          })
      }}
      onCopy={(event) => {
        if (typedAsText) return
        event.preventDefault()
        event.stopPropagation()
        event.clipboardData.setData("text/plain", selection)
        if (selection) sayCopied(copiedLabel(selection, SELECTION, true), SELECTION)
      }}
    >
      <div ref={stage} className="browser-stage" data-keyboard-surface>
        <canvas
          ref={canvas}
          tabIndex={enabled ? 0 : -1}
          aria-label={label}
          data-testid="browser-canvas"
          className={`browser-canvas${enabled ? "" : " browser-readonly"}${grabbing ? " browser-grabbing" : ""}`}
          style={enabled && !grabbing && pageCursor ? { cursor: pageCursor } : undefined}
          onFocus={() => setFocused(true)}
          onBlur={() => {
            releaseKeys()
            setFocused(false)
          }}
          onPointerDown={(event) => mouse(event, "mousePressed")}
          onPointerUp={(event) => mouse(event, "mouseReleased")}
          onPointerMove={(event) => mouse(event, "mouseMoved")}
          onContextMenu={(event) => event.preventDefault()}
        />
        {area && (
          <AreaSelect
            control={area}
            page={() =>
              canvas.current && {
                rect: canvas.current.getBoundingClientRect(),
                viewport: viewport.current
              }
            }
          />
        )}
        {focused && !onFocusChange && (
          <p className="browser-stage-hint browser-keyboard-hint" role="status">
            Keyboard captured. Press Escape twice to release it.
            <button
              className="browser-button"
              onPointerDown={(event) => event.preventDefault()}
              onClick={release}
            >
              Release keyboard
            </button>
          </p>
        )}
        {touch && keyboardButton && !mobileKeyboard && (
          <button
            className="browser-button browser-keyboard-button"
            disabled={!enabled}
            onClick={() => {
              flushSync(() => setMobileKeyboard(true))
              keyboard.current?.focus({ preventScroll: true })
            }}
          >
            <KeyboardIcon />
            Keyboard
          </button>
        )}
        {marksCursor && cursor && scale > 0 && (
          <span
            className="browser-agent-pointer"
            data-testid="agent-pointer"
            style={{ left: cursor.x * scale, top: cursor.y * scale }}
          />
        )}
        {children}
        {cursor && agentAction && (
          <div className="browser-agent-action" role="status">
            Agent: {cursor.action} at {Math.round(cursor.x)}, {Math.round(cursor.y)}
          </div>
        )}
        {frameError && (
          <p role="alert" className="browser-empty">
            Could not decode a frame.
          </p>
        )}
        <textarea
          ref={keyboard}
          aria-label="Type into browser page"
          className={mobileKeyboard ? "browser-keyboard active" : "browser-keyboard"}
          autoCapitalize="off"
          autoCorrect="off" autoComplete="off"
          spellCheck={false}
          disabled={!enabled}
          defaultValue={TEXT_ANCHOR}
          tabIndex={mobileKeyboard ? 0 : -1}
          onFocus={(event) => {
            setFocused(true)
            const end = event.currentTarget.value.length
            event.currentTarget.setSelectionRange(end, end)
          }}
          onBlur={() => {
            releaseKeys()
            setFocused(false)
            setMobileKeyboard(false)
          }}
          onCompositionStart={() => {
            composing.current = true
          }}
          onCompositionUpdate={(event) => {
            if (!typedAsText)
              send({
                type: "ime",
                text: event.data,
                selStart: event.data.length,
                selEnd: event.data.length
              })
          }}
          onCompositionEnd={(event) => {
            composing.current = false
            if (event.data) send({ type: "insertText", text: event.data })
            else if (!typedAsText) send({ type: "ime", text: "", selStart: 0, selEnd: 0 })
            event.currentTarget.value = TEXT_ANCHOR
          }}
          onInput={(event) => {
            if (composing.current) return
            const native = event.nativeEvent as InputEvent
            if (
              native.inputType === "insertCompositionText" ||
              native.inputType === "insertFromComposition"
            )
              return
            if (native.inputType === "deleteContentBackward") {
              const key = {
                key: "Backspace",
                code: "Backspace",
                keyCode: 8,
                location: 0,
                repeat: false,
                altKey: false,
                ctrlKey: false,
                metaKey: false,
                shiftKey: false
              }
              send(keyMessage(key, true))
              send(keyMessage(key, false))
            } else {
              const text = event.currentTarget.value.replace(/^\u200b/, "")
              if (text) send({ type: "insertText", text })
            }
            event.currentTarget.value = TEXT_ANCHOR
          }}
        />
      </div>
    </div>
  )
}
