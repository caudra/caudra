import { useEffect, useRef, useState, type MouseEvent, type PointerEvent, type ReactElement, type ReactNode } from "react"
import { flushSync } from "react-dom"
import { Slot } from "radix-ui"

import { ContextMenu, ContextMenuTrigger } from "./context-menu"

/** How long a touch or pen rests on the trigger before the menu opens, as Radix's own trigger waits. */
export const LONG_PRESS_MS = 700

type Point = Pick<MouseEvent, "clientX" | "clientY" | "screenX" | "screenY">

/** A context menu on `children` that mounts Radix's menu only once it is
 * asked to open: by a right-click, the keyboard's menu key, or a long press.
 * A list of rows each with a menu then costs no Radix components until one
 * of them opens, and `children` keeps its element when the menu mounts. */
export function LazyContextMenu({ children, content }: { children: ReactElement; content: ReactNode }) {
  const [armed, setArmed] = useState(false)
  const [open, setOpen] = useState(false)
  const trigger = useRef<HTMLSpanElement>(null)
  const press = useRef<ReturnType<typeof setTimeout>>(undefined)
  const release = () => clearTimeout(press.current)
  useEffect(() => release, [])
  const openAt = ({ clientX, clientY, screenX, screenY }: Point) => {
    flushSync(() => setArmed(true))
    trigger.current!.dispatchEvent(new globalThis.MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX, clientY, screenX, screenY }))
  }
  const onContextMenu = (event: MouseEvent) => {
    release()
    if (event.defaultPrevented) return
    event.preventDefault()
    event.stopPropagation()
    openAt(event)
  }
  const onPointerDown = (event: PointerEvent) => {
    if (event.pointerType === "mouse") return
    release()
    const { clientX, clientY, screenX, screenY } = event
    press.current = setTimeout(() => openAt({ clientX, clientY, screenX, screenY }), LONG_PRESS_MS)
  }
  return <>
    <Slot.Root onContextMenu={onContextMenu} onPointerDown={onPointerDown} onPointerMove={release} onPointerUp={release} onPointerCancel={release}
      {...armed && { "data-state": open ? "open" : "closed" }}>
      {children}
    </Slot.Root>
    {armed && <ContextMenu onOpenChange={setOpen}>
      <ContextMenuTrigger ref={trigger} hidden />
      {content}
    </ContextMenu>}
  </>
}
