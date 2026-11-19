import { useEffect, useEffectEvent, useRef, type RefObject } from "react"

/** Calls `dismiss` when a click both starts and ends outside `ref`. A drag
 * that starts inside, a touch that scrolls instead, and a keyboard click,
 * which has no pointer down, never dismiss. Nor does a click that starts
 * while `holding` answers true, as while a dialog the element opened takes
 * the click and may close on its pointer down. Listening in the capture
 * phase dismisses before a control that opens the element again runs. */
export function useClickOutside(ref: RefObject<HTMLElement | null>, dismiss: () => void, holding: () => boolean = () => false) {
  const downOutside = useRef(false)
  const dismissed = useEffectEvent(dismiss)
  const held = useEffectEvent(holding)
  useEffect(() => {
    const outside = (event: Event) => ref.current !== null && !event.composedPath().includes(ref.current)
    const down = (event: PointerEvent) => {
      downOutside.current = outside(event) && !held()
    }
    const cancel = () => {
      downOutside.current = false
    }
    const click = (event: MouseEvent) => {
      const dismissing = downOutside.current && outside(event)
      downOutside.current = false
      if (dismissing) dismissed()
    }
    document.addEventListener("pointerdown", down, true)
    document.addEventListener("pointercancel", cancel, true)
    document.addEventListener("click", click, true)
    return () => {
      document.removeEventListener("pointerdown", down, true)
      document.removeEventListener("pointercancel", cancel, true)
      document.removeEventListener("click", click, true)
    }
  }, [ref])
}
