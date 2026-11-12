import { useSyncExternalStore } from "react"

import type { Edge, TabId } from "@/center/model"
import type { OpenTarget } from "@/chat/machine/messages"

const TAB_DRAG_TYPE = "application/x-caudra-tab"
const SESSION_DRAG_TYPE = "application/x-caudra-chat"
/** How far into a pane, as a share of its size, a drop splits it. */
const EDGE_SHARE = 0.25

export type DropZone = Edge | "center"

interface Box {
  left: number
  top: number
  width: number
  height: number
}

/** What this page drags onto its panes: a tab, or a session from the list. */
export type Dragged = { tab: TabId } | { session: OpenTarget }

let dragged: Dragged | null = null
const listeners = new Set<() => void>()

function publish(next: Dragged | null) {
  if (dragged === next) return
  dragged = next
  for (const listener of listeners) listener()
}

export function startTabDrag(dataTransfer: DataTransfer, id: TabId) {
  dataTransfer.setData(TAB_DRAG_TYPE, id)
  dataTransfer.effectAllowed = "move"
  publish({ tab: id })
}

/** Drags `session` from the session list, to show its chat where it drops. */
export function startSessionDrag(dataTransfer: DataTransfer, session: OpenTarget) {
  dataTransfer.setData(SESSION_DRAG_TYPE, session.id)
  dataTransfer.effectAllowed = "copyMove"
  publish({ session })
}

export function endDrag() {
  publish(null)
}

/** What this page drags, while it drags something. A drag from another
 * page carries the type but nothing here. */
export function draggedItem(dataTransfer: DataTransfer | null): Dragged | null {
  if (dragged === null || dataTransfer === null) return null
  return dataTransfer.types.includes("tab" in dragged ? TAB_DRAG_TYPE : SESSION_DRAG_TYPE) ? dragged : null
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

export function useDragged(): Dragged | null {
  return useSyncExternalStore(subscribe, () => dragged)
}

/** Where a drop at `x`, `y` lands in `box`: the nearest edge when close to
 * it, which splits the pane, or its middle, which joins it. */
export function dropZone(box: Box, x: number, y: number): DropZone {
  const across = (x - box.left) / box.width
  const down = (y - box.top) / box.height
  const edges: [Edge, number][] = [
    ["left", across],
    ["right", 1 - across],
    ["top", down],
    ["bottom", 1 - down],
  ]
  const [edge, distance] = edges.reduce((nearest, next) => (next[1] < nearest[1] ? next : nearest))
  return distance < EDGE_SHARE ? edge : "center"
}

/** The index a tab dropped at `x` takes among tabs laid out in `boxes`. */
export function insertionIndex(boxes: Pick<Box, "left" | "width">[], x: number): number {
  return boxes.filter((box) => box.left + box.width / 2 < x).length
}
