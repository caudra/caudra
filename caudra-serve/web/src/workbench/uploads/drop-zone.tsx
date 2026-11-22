import { useEffect, useEffectEvent, useState } from "react"
import { createPortal } from "react-dom"

const carriesFiles = (event: DragEvent) => event.dataTransfer?.types.includes("Files") ?? false

/** Files dragged from the desktop over `element` while `enabled`: the element's box while they are
 * held over it, else null. Dropping them hands them to `drop`. Drags of anything else pass through. */
export function useFilesOver(element: HTMLElement | null, drop: (transfer: DataTransfer) => void, enabled = true): DOMRect | null {
  const [box, setBox] = useState<DOMRect | null>(null)
  const dropped = useEffectEvent(drop)
  useEffect(() => {
    if (!element || !enabled) return
    let depth = 0
    const enter = (event: DragEvent) => {
      if (!carriesFiles(event)) return
      event.preventDefault()
      if (depth++ === 0) setBox(element.getBoundingClientRect())
    }
    const over = (event: DragEvent) => {
      if (!carriesFiles(event)) return
      event.preventDefault()
      event.dataTransfer!.dropEffect = "copy"
    }
    const leave = (event: DragEvent) => {
      if (!carriesFiles(event) || --depth > 0) return
      depth = 0
      setBox(null)
    }
    const drop = (event: DragEvent) => {
      if (!carriesFiles(event)) return
      event.preventDefault()
      depth = 0
      setBox(null)
      dropped(event.dataTransfer!)
    }
    const handlers = { dragenter: enter, dragover: over, dragleave: leave, drop }
    for (const [type, handler] of Object.entries(handlers)) element.addEventListener(type, handler as EventListener)
    return () => {
      for (const [type, handler] of Object.entries(handlers)) element.removeEventListener(type, handler as EventListener)
      setBox(null)
    }
  }, [element, enabled])
  return box
}

/** Marks `box` as where held files would land, saying what a drop does. */
export function DropOverlay({ box, title, detail }: { box: DOMRect; title: string; detail?: string }) {
  return createPortal(
    <div data-testid="drop-overlay" style={{ top: box.top, left: box.left, width: box.width, height: box.height }}
      className="pointer-events-none fixed z-50 flex items-center justify-center rounded-md bg-primary/5 outline-2 -outline-offset-2 outline-primary outline-dashed">
      <div className="max-w-[80%] rounded-md border bg-popover px-3 py-2 text-center text-sm text-popover-foreground shadow-md">
        <p className="font-medium">{title}</p>
        {detail && <p className="mt-0.5 text-xs break-words text-muted-foreground">{detail}</p>}
      </div>
    </div>,
    document.body,
  )
}
