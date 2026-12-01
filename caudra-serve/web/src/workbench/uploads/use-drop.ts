import { useEffect, useRef, useState, type DragEvent } from "react"

import { STICKY_ROW } from "../sticky-band"

/** How long files held over a closed folder take to open it. */
export const EXPAND_ON_HOVER_MS = 600
/** What marks a tree row, whose `data-path` names it, `data-folder` marks a folder and `data-collapsed` a closed one. */
export const TREE_ROW = "[data-tree-row]"

const carriesFiles = (event: DragEvent) => event.dataTransfer.types.includes("Files")

/** The tree row under `target`, if any, a folder pinned over the list among them. */
const rowAt = (target: EventTarget) => target instanceof Element ? target.closest<HTMLElement>(`${TREE_ROW}, ${STICKY_ROW}`) : null

const pathOf = (row: HTMLElement | null) => row?.dataset.path ?? row?.dataset.stickyPath

/** The folder files dropped on `row` go to: the folder itself, a file's folder, or the root off the rows. */
function folderOf(row: HTMLElement | null): string {
  const path = pathOf(row)
  if (path === undefined) return ""
  return row!.dataset.folder !== undefined ? path : path.slice(0, Math.max(0, path.lastIndexOf("/")))
}

/** Files dragged from the desktop over a tree: `target` is the folder they would land in, "" for
 * the root, or null while none are held over it. Holding them over a closed folder opens it with
 * `expand`, and dropping them hands the drop to `drop`. Drags of anything else pass through. */
export function useFileDrop(drop: (folder: string, transfer: DataTransfer) => void, expand: (path: string) => void) {
  const [target, setTarget] = useState<string | null>(null)
  const hovered = useRef<string | null>(null)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const end = () => {
    setTarget(null)
    hovered.current = null
    clearTimeout(timer.current)
  }
  useEffect(() => () => clearTimeout(timer.current), [])
  const handlers = {
    onDragOver: (event: DragEvent<HTMLElement>) => {
      if (!carriesFiles(event)) return
      event.preventDefault()
      event.dataTransfer.dropEffect = "copy"
      const row = rowAt(event.target)
      setTarget(folderOf(row))
      const path = pathOf(row) ?? null
      if (path === hovered.current) return
      hovered.current = path
      clearTimeout(timer.current)
      if (path !== null && row!.dataset.collapsed !== undefined) timer.current = setTimeout(() => expand(path), EXPAND_ON_HOVER_MS)
    },
    onDragLeave: (event: DragEvent<HTMLElement>) => {
      if (!(event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget))) end()
    },
    onDrop: (event: DragEvent<HTMLElement>) => {
      if (!carriesFiles(event)) return
      event.preventDefault()
      end()
      drop(folderOf(rowAt(event.target)), event.dataTransfer)
    },
  }
  return { target, handlers }
}
