import { useContext, useLayoutEffect, useState, type KeyboardEvent, type TouchEvent, type UIEvent, type WheelEvent } from "react"

import { AT_END_PX } from "@/chat/follow"
import { FollowOutput } from "@/chat/follow-output"

/** Keys that scroll a focused window toward what it showed earlier, which stop it following. */
const EARLIER_KEYS: ReadonlySet<string> = new Set(["ArrowUp", "PageUp", "Home"])
/** Set on a window while it takes the wheel and the keys, which the timeline then leaves to it. */
const CAPTURED = "data-captured"

/** Whether `target` sits in a window the reader is scrolling, whose keys are not the timeline's. */
export function inCapturedWindow(target: EventTarget | null): boolean {
  return target instanceof Element && target.closest(`[${CAPTURED}]`) !== null
}

interface FollowingWindow<T> {
  /** What the window shows: the live content, or what it held when the reader paused it. */
  shown: T
  paused: boolean
  resume: () => void
  props: {
    ref: (element: HTMLElement | null) => void
    tabIndex: number
    [CAPTURED]: true | undefined
    onPointerDown: () => void
    onFocus: () => void
    onBlur: () => void
    onWheel: (event: WheelEvent) => void
    onTouchMove: (event: TouchEvent) => void
    onKeyDown: (event: KeyboardEvent) => void
    onScroll: (event: UIEvent<HTMLElement>) => void
  }
}

/** A box over `content` that keeps its end in view while `live`. The wheel,
 * a touch drag and the keys scroll it only once the reader clicked or focused inside it, so
 * until then they scroll the timeline. Scrolling it back pauses it on what it
 * showed then, until the reader resumes. Each change tells the timeline, which
 * follows its own end through `FollowOutput`. */
export function useFollowingWindow<T>(content: T, live: boolean): FollowingWindow<T> {
  const [element, setElement] = useState<HTMLElement | null>(null)
  const [captured, setCaptured] = useState(false)
  const [held, setHeld] = useState<{ value: T } | null>(null)
  const follow = useContext(FollowOutput)
  const paused = live && held !== null
  const shown = paused ? held.value : content
  useLayoutEffect(() => {
    if (element && live && !paused) element.scrollTop = element.scrollHeight
    follow()
  })
  const pause = () => setHeld((previous) => previous ?? { value: content })
  return {
    shown,
    paused,
    resume: () => setHeld(null),
    props: {
      ref: setElement,
      tabIndex: 0,
      [CAPTURED]: (live && captured) || undefined,
      onPointerDown: () => setCaptured(true),
      onFocus: () => setCaptured(true),
      onBlur: () => setCaptured(false),
      onWheel: (event) => {
        if (!live || !captured) return
        event.stopPropagation()
        if (event.deltaY < 0) pause()
      },
      onTouchMove: (event) => {
        if (live && captured) event.stopPropagation()
      },
      onKeyDown: (event) => {
        if (live && captured && EARLIER_KEYS.has(event.key)) pause()
      },
      onScroll: (event) => {
        const node = event.currentTarget
        if (live && captured && node.scrollHeight - node.scrollTop - node.clientHeight > AT_END_PX) pause()
      },
    },
  }
}
