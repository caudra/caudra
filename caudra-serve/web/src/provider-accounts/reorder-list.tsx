import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { GripVerticalIcon } from "lucide-react"
import { cn } from "cn"

import { moved, positionText } from "@/provider-accounts/pool"

const FLIP_MS = 150
const FLIP_EASING = "cubic-bezier(0.2, 0, 0, 1)"
const REDUCED_MOTION = "(prefers-reduced-motion: reduce)"
export const REORDER_HELP = "Space picks it up, the arrow keys move it, and Space drops it. Escape puts it back."
export const moveLabel = (label: string, index: number, count: number) => `Move ${positionText(label, index, count)}`
export const pickedUp = (label: string, index: number, count: number) => `Picked up ${positionText(label, index, count)}.`
export const dropped = (label: string, index: number, count: number) => `Dropped ${positionText(label, index, count)}.`
export const putBack = (label: string, index: number, count: number) => `Put back ${positionText(label, index, count)}.`

export interface ReorderItem {
  id: string
  /** What the handle and its announcements call it. */
  label: string
  content: ReactNode
}

/**
 * Rows whose order changes by dragging a handle, or from the keyboard: Space picks a row up, the arrow keys move it,
 * Space drops it, and Escape puts it back. Each move is announced with the row's new position. Rows a pointer moves
 * slide to their new places unless the reader asked for reduced motion; keyboard moves are instant.
 */
export function ReorderList({ items, name, onReorder }: { items: readonly ReorderItem[]; name: string; onReorder: (ids: string[]) => void }) {
  const helpId = useId()
  const [grabbed, setGrabbed] = useState<{ id: string; from: number } | null>(null)
  const [dragging, setDragging] = useState<string | null>(null)
  const [announcement, setAnnouncement] = useState("")
  const list = useRef<HTMLOListElement>(null)
  const rows = useRef(new Map<string, HTMLLIElement>())
  const handles = useRef(new Map<string, HTMLButtonElement>())
  const tops = useRef<Map<string, number> | null>(null)
  const ids = items.map((item) => item.id)
  const latest = useRef({ ids, onReorder })
  latest.current = { ids, onReorder }
  const labelOf = (id: string) => items.find((item) => item.id === id)?.label ?? id

  const move = (id: string, to: number, slide: boolean) => {
    const order = latest.current.ids
    const from = order.indexOf(id)
    if (to < 0 || to >= order.length || to === from) return
    if (slide && !globalThis.matchMedia?.(REDUCED_MOTION).matches) {
      tops.current = new Map([...rows.current].map(([key, row]) => [key, row.getBoundingClientRect().top]))
    }
    latest.current.onReorder(moved(order, from, to))
    setAnnouncement(positionText(labelOf(id), to, order.length))
  }

  useLayoutEffect(() => {
    const before = tops.current
    tops.current = null
    if (before) {
      for (const [key, row] of rows.current) {
        const offset = (before.get(key) ?? row.getBoundingClientRect().top) - row.getBoundingClientRect().top
        if (key !== dragging && offset !== 0) row.animate([{ transform: `translateY(${offset}px)` }, { transform: "none" }], { duration: FLIP_MS, easing: FLIP_EASING })
      }
    }
    if (grabbed) handles.current.get(grabbed.id)?.focus()
  })

  useEffect(() => {
    if (dragging === null) return
    const follow = (event: PointerEvent) => {
      const top = list.current?.getBoundingClientRect().top ?? 0
      const y = event.clientY - top
      const target = latest.current.ids.findIndex((id) => {
        const row = rows.current.get(id)
        return row !== undefined && y >= row.offsetTop && y < row.offsetTop + row.offsetHeight
      })
      if (target !== -1) move(dragging, target, true)
    }
    const drop = () => {
      const order = latest.current.ids
      setAnnouncement(dropped(labelOf(dragging), order.indexOf(dragging), order.length))
      setDragging(null)
    }
    window.addEventListener("pointermove", follow)
    window.addEventListener("pointerup", drop)
    window.addEventListener("pointercancel", drop)
    return () => {
      window.removeEventListener("pointermove", follow)
      window.removeEventListener("pointerup", drop)
      window.removeEventListener("pointercancel", drop)
    }
  })

  const onKeyDown = (event: KeyboardEvent, id: string, index: number) => {
    const count = ids.length
    const label = labelOf(id)
    if (event.key === " " || event.key === "Enter") {
      event.preventDefault()
      if (grabbed?.id === id) {
        setGrabbed(null)
        setAnnouncement(dropped(label, index, count))
      } else {
        setGrabbed({ id, from: index })
        setAnnouncement(`${pickedUp(label, index, count)} ${REORDER_HELP}`)
      }
      return
    }
    if (grabbed?.id !== id) return
    if (event.key === "ArrowUp" || event.key === "ArrowDown") {
      event.preventDefault()
      move(id, index + (event.key === "ArrowUp" ? -1 : 1), false)
    } else if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
      onReorder(moved(ids, index, grabbed.from))
      setGrabbed(null)
      setAnnouncement(putBack(label, grabbed.from, count))
    }
  }

  return (
    <>
      <ol ref={list} aria-label={name} className="relative flex flex-col gap-2">
        {items.map((item, index) => {
          const held = grabbed?.id === item.id || dragging === item.id
          return (
            <li
              key={item.id}
              ref={(row) => { if (row) rows.current.set(item.id, row); else rows.current.delete(item.id) }}
              data-grabbed={held || undefined}
              className={cn("flex items-start gap-1 rounded-xl", held && "bg-accent/60 ring-2 ring-ring")}
            >
              <button
                type="button"
                ref={(handle) => { if (handle) handles.current.set(item.id, handle); else handles.current.delete(item.id) }}
                aria-label={moveLabel(item.label, index, items.length)}
                aria-describedby={helpId}
                aria-pressed={grabbed?.id === item.id}
                data-testid="reorder-handle"
                className="mt-2 flex size-8 shrink-0 cursor-grab touch-none items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring active:cursor-grabbing pointer-coarse:size-11"
                onKeyDown={(event) => onKeyDown(event, item.id, index)}
                onBlur={(event) => { if (grabbed?.id === item.id && event.relatedTarget !== null) setGrabbed(null) }}
                onPointerDown={(event) => {
                  if (event.button !== 0) return
                  event.preventDefault()
                  setDragging(item.id)
                }}
              >
                <GripVerticalIcon aria-hidden className="size-4" />
              </button>
              <div className="min-w-0 flex-1">{item.content}</div>
            </li>
          )
        })}
      </ol>
      <p id={helpId} className="sr-only">{REORDER_HELP}</p>
      <p role="status" aria-live="polite" className="sr-only" data-testid="reorder-announcement">{announcement}</p>
    </>
  )
}
