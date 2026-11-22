import { useRef, useState, type MouseEvent, type PointerEvent, type ReactElement, type ReactNode } from "react"
import { flushSync } from "react-dom"
import { Slot } from "radix-ui"

import { LONG_PRESS_MS } from "#web/lib/long-press"
import { ContextMenu, ContextMenuTrigger } from "./context-menu"

type Point = Pick<MouseEvent, "clientX" | "clientY" | "screenX" | "screenY">

/** A context menu on `children` that mounts Radix's menu only once it is
 * asked to open: by a right-click, the keyboard's menu key, or a long press.
 * A list of rows each with a menu then costs no Radix components until one
 * of them opens, and `children` keeps its element when the menu mounts. A press on an element
 * matching `except` is left to that element's own menu. */
export function LazyContextMenu({ children, content, except }: { children: ReactElement; content: ReactNode; except?: string }) {
  const [armed, setArmed] = useState(false)
  const [open, setOpen] = useState(false)
  const row = useRef<HTMLElement>(null)
  const trigger = useRef<HTMLSpanElement>(null)
  const press = useRef<ReturnType<typeof setTimeout>>(undefined)
  const release = () => clearTimeout(press.current)
  const openAt = ({ clientX, clientY, screenX, screenY }: Point) => {
    flushSync(() => setArmed(true))
    trigger.current!.dispatchEvent(new globalThis.MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX, clientY, screenX, screenY }))
  }
  const excepted = (target: EventTarget) => except !== undefined && target instanceof Element && target.closest(except) !== null
  const onContextMenu = (event: MouseEvent) => {
    release()
    if (event.defaultPrevented || excepted(event.target)) return
    event.preventDefault()
    event.stopPropagation()
    openAt(event)
  }
  const onPointerDown = (event: PointerEvent) => {
    if (event.pointerType === "mouse" || excepted(event.target)) return
    release()
    const { clientX, clientY, screenX, screenY } = event
    press.current = setTimeout(() => row.current && openAt({ clientX, clientY, screenX, screenY }), LONG_PRESS_MS)
  }
  return <>
    <Slot.Root ref={row} onContextMenu={onContextMenu} onPointerDown={onPointerDown} onPointerMove={release} onPointerUp={release} onPointerCancel={release}
      {...armed && { "data-state": open ? "open" : "closed" }}>
      {children}
    </Slot.Root>
    {armed && <ContextMenu onOpenChange={setOpen}>
      <ContextMenuTrigger ref={trigger} hidden />
      {content}
    </ContextMenu>}
  </>
}
