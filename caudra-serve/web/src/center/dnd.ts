import { useSyncExternalStore } from "react"

import type { Edge, TabId, WorktreeRef } from "@/center/model"
import type { OpenTarget } from "@/chat/machine/messages"
import type { MovedEntry } from "@/workbench/moves"
import { baseName } from "@/lib/paths"
import { counted } from "#web/lib/clipboard"

const TAB_DRAG_TYPE = "application/x-caudra-tab"
const SESSION_DRAG_TYPE = "application/x-caudra-chat"
const FILES_DRAG_TYPE = "application/x-caudra-files"
const FILES_IMAGE = "fixed top-0 -left-full max-w-64 truncate rounded-md border bg-popover px-2 py-1 text-xs text-popover-foreground"
const IMAGE_OFFSET_PX = 12
/** How far into a pane, as a share of its size, a drop splits it. */
const EDGE_SHARE = 0.25

export type DropZone = Edge | "center"

interface Box {
  left: number
  top: number
  width: number
  height: number
}

/** Files and folders of one worktree, whose folder on its machine is `root`. */
export type DraggedFiles = { worktree: WorktreeRef; root: string; entries: MovedEntry[] }

/** What this page drags: a tab, a session from the list, or files from a Files tree. */
export type Dragged = { tab: TabId } | { session: OpenTarget } | { files: DraggedFiles }

const dragType = (item: Dragged) => "tab" in item ? TAB_DRAG_TYPE : "session" in item ? SESSION_DRAG_TYPE : FILES_DRAG_TYPE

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

/** Drags files and folders of a worktree. Text would type their paths into an editor they drop on,
 * so the drag carries none. The tree may draw its rows again without the dragged one, whose
 * `dragend` then never comes, so the pointer moving again ends the drag too. */
export function startFilesDrag(dataTransfer: DataTransfer, files: DraggedFiles) {
  dataTransfer.setData(FILES_DRAG_TYPE, "")
  dataTransfer.effectAllowed = "copyMove"
  const image = document.createElement("div")
  image.className = FILES_IMAGE
  image.textContent = files.entries.length === 1 ? baseName(files.entries[0]!.path) : counted(files.entries.length, "item", "items")
  document.body.append(image)
  dataTransfer.setDragImage(image, -IMAGE_OFFSET_PX, -IMAGE_OFFSET_PX)
  setTimeout(() => image.remove())
  publish({ files })
  window.addEventListener("pointermove", endDrag, { once: true })
}

/** The files a drag opens where it drops, its folders left out. */
export const openable = ({ entries }: DraggedFiles) => entries.flatMap(({ path, kind }) => kind === "directory" ? [] : [path])

/** Whether dropping `item` on a pane shows a tab there, as folders alone do not. */
export const opensTab = (item: Dragged) => !("files" in item) || openable(item.files).length > 0

export function endDrag() {
  window.removeEventListener("pointermove", endDrag)
  publish(null)
}

/** What this page drags, while it drags something. A drag from another
 * page carries the type but nothing here. */
export function draggedItem(dataTransfer: DataTransfer | null): Dragged | null {
  if (dragged === null || dataTransfer === null) return null
  return dataTransfer.types.includes(dragType(dragged)) ? dragged : null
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
