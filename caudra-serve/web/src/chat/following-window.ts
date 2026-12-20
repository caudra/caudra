import { useCallback, useContext, useLayoutEffect, useRef, useState, type KeyboardEvent, type TouchEvent, type UIEvent, type WheelEvent } from "react"

import { AT_END_PX, SCROLL_INPUT_MS } from "@/chat/follow"
import { FollowOutput } from "#web/chat/follow-output"

/** Keys that scroll a focused window toward what it showed earlier, which stop it following. */
const EARLIER_KEYS: ReadonlySet<string> = new Set(["ArrowUp", "PageUp", "Home"])
const SPACE = " "
/** Keys that scroll it toward its end, where it follows again. */
const LATER_KEYS: ReadonlySet<string> = new Set(["ArrowDown", "PageDown", "End", SPACE])
/** Set on a window while it takes the wheel and the keys, which the timeline then leaves to it. */
const CAPTURED = "data-captured"
/** A pointer pressed in the window, as on its scrollbar, makes its scrolls the reader's until it lets go. */
const UNTIL_RELEASED = Infinity
const POINTER_RELEASES = ["pointerup", "pointercancel"] as const

/** Whether `target` sits in a window the reader is scrolling, whose keys are not the timeline's. */
export function inCapturedWindow(target: EventTarget | null): boolean {
  return target instanceof Element && target.closest(`[${CAPTURED}]`) !== null
}

function atEnd(node: HTMLElement): boolean {
  return node.scrollHeight - node.scrollTop - node.clientHeight <= AT_END_PX
}

/** For a box in a call's body that scrolls on its own: while `live`, each
 * change of `content` keeps its end in view, unless the reader scrolled it
 * back, until they scroll it to its end again. */
export function useStickToEnd<T extends HTMLElement>(content: unknown, live: boolean) {
  const ref = useRef<T>(null)
  const following = useRef(true)
  const wasLive = useRef(false)
  useLayoutEffect(() => {
    const node = ref.current
    if ((live || wasLive.current) && following.current && node) node.scrollTop = node.scrollHeight
    wasLive.current = live
  }, [content, live])
  const onScroll = useCallback((event: UIEvent<T>) => {
    following.current = atEnd(event.currentTarget)
  }, [])
  return { ref, onScroll }
}

interface FollowingWindow<T> {
  /** What the window shows: the live content, or what it held when the reader paused it. */
  shown: T
  paused: boolean
  resume: () => void
  /** For `FollowOutput` around what the window shows: keeps its end in view
   * while it follows, then tells the timeline. Its identity never changes. */
  follow: () => void
  props: {
    ref: (element: HTMLElement | null) => void
    tabIndex: number
    [CAPTURED]: true | undefined
    onPointerDown: () => void
    onFocus: () => void
    onBlur: () => void
    onWheel: (event: WheelEvent<HTMLElement>) => void
    onTouchStart: (event: TouchEvent<HTMLElement>) => void
    onTouchMove: (event: TouchEvent<HTMLElement>) => void
    onKeyDown: (event: KeyboardEvent<HTMLElement>) => void
    onScroll: (event: UIEvent<HTMLElement>) => void
  }
}

/** A box over `content` that keeps its end in view while `live`. The wheel,
 * a touch drag and the keys scroll it only once the reader clicked or focused inside it, so
 * until then they scroll the timeline. An `owned` box is the only thing that
 * scrolls where it shows, so they scroll it at once. Scrolling it back pauses
 * it on what it showed then, until the reader resumes or scrolls it to its end again. Only
 * the reader's own input pauses or resumes it, never a scroll the window or the page's
 * layout made.
 * Each change tells the timeline, which follows its own end through `FollowOutput`,
 * and so does what commits later inside it through `follow`. */
export function useFollowingWindow<T>(content: T, live: boolean, owned = false): FollowingWindow<T> {
  const [element, setElement] = useState<HTMLElement | null>(null)
  const [captured, setCaptured] = useState(false)
  const [held, setHeld] = useState<{ value: T } | null>(null)
  /** Until when a scroll is the reader's way back to the end. */
  const towardEnd = useRef(0)
  /** Until when a scroll is the reader's own, any way it goes, which alone pauses the window. */
  const readerInput = useRef(0)
  const touchY = useRef<number | null>(null)
  const followTimeline = useContext(FollowOutput)
  const paused = live && held !== null
  const shown = paused ? held.value : content
  /** What `follow` reads: the node it keeps at its end, null while it does not follow. */
  const following = useRef<{ node: HTMLElement | null; followTimeline: () => void }>({ node: null, followTimeline })
  /** The window's height when the timeline last heard of it, which needs to hear only when that changes. */
  const told = useRef<{ element: HTMLElement | null; height: number | null }>({ element: null, height: null })
  const follow = useCallback(() => {
    const latest = following.current
    if (latest.node) latest.node.scrollTop = latest.node.scrollHeight
    const height = told.current.element?.getBoundingClientRect().height ?? null
    if (height !== null && height === told.current.height) return
    told.current.height = height
    latest.followTimeline()
  }, [])
  useLayoutEffect(() => {
    following.current = { node: live && !paused ? element : null, followTimeline }
    told.current.element = element
    follow()
  })
  const capturing = live && (owned || captured)
  const pause = () => {
    following.current = { ...following.current, node: null }
    setHeld((previous) => previous ?? { value: content })
  }
  const resume = () => setHeld(null)
  const earlier = () => {
    towardEnd.current = 0
    pause()
  }
  const heard = () => {
    if (readerInput.current !== UNTIL_RELEASED) readerInput.current = performance.now() + SCROLL_INPUT_MS
  }
  const later = (node: HTMLElement) => {
    if (paused && atEnd(node)) resume()
    else if (towardEnd.current !== UNTIL_RELEASED) towardEnd.current = performance.now() + SCROLL_INPUT_MS
  }
  return {
    shown,
    paused,
    resume,
    follow,
    props: {
      ref: setElement,
      tabIndex: 0,
      [CAPTURED]: capturing || undefined,
      onPointerDown: () => {
        setCaptured(true)
        towardEnd.current = UNTIL_RELEASED
        readerInput.current = UNTIL_RELEASED
        const released = new AbortController()
        const letGo = () => {
          if (towardEnd.current === UNTIL_RELEASED) towardEnd.current = 0
          if (readerInput.current === UNTIL_RELEASED) readerInput.current = 0
          released.abort()
        }
        for (const release of POINTER_RELEASES) window.addEventListener(release, letGo, { signal: released.signal })
      },
      onFocus: () => setCaptured(true),
      onBlur: () => setCaptured(false),
      onWheel: (event) => {
        if (!capturing) return
        event.stopPropagation()
        heard()
        if (event.deltaY < 0) earlier()
        else if (event.deltaY > 0) later(event.currentTarget)
      },
      onTouchStart: (event) => {
        touchY.current = event.touches[0]?.clientY ?? null
      },
      onTouchMove: (event) => {
        if (!capturing) return
        event.stopPropagation()
        heard()
        const y = event.touches[0]?.clientY ?? null
        if (y !== null && touchY.current !== null && y < touchY.current) later(event.currentTarget)
        touchY.current = y
      },
      onKeyDown: (event) => {
        if (!capturing) return
        if (EARLIER_KEYS.has(event.key) || (event.key === SPACE && event.shiftKey)) {
          heard()
          earlier()
        } else if (LATER_KEYS.has(event.key)) {
          heard()
          later(event.currentTarget)
        }
      },
      onScroll: (event) => {
        const node = event.currentTarget
        if (!capturing) return
        if (!paused && !atEnd(node) && performance.now() <= readerInput.current) pause()
        else if (paused && performance.now() <= towardEnd.current) later(node)
      },
    },
  }
}
