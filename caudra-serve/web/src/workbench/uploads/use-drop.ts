import { useEffect, useRef, useState, type DragEvent } from "react"

import { draggedItem, endDrag, type DraggedFiles } from "#web/center/dnd"
import { onMac } from "#web/terminal/clipboard"
import { STICKY_ROW } from "../sticky-band"

/** How long files held over a closed folder take to open it. */
export const EXPAND_ON_HOVER_MS = 600
/** What marks a tree row, whose `data-path` names it, `data-folder` marks a folder and `data-collapsed` a closed one. */
export const TREE_ROW = "[data-tree-row]"

/** Whether the key that makes a drag copy rather than move is held: Option on Apple's systems, else Ctrl. */
const copying = (event: DragEvent) => onMac() ? event.altKey : event.ctrlKey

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

type TreeDrops = {
  /** Takes files from the desktop into `folder`. */
  upload: (folder: string, transfer: DataTransfer) => void
  /** Whether `folder` takes files dragged from a Files tree. */
  takes: (files: DraggedFiles, folder: string, copy: boolean) => boolean
  move: (files: DraggedFiles, folder: string, copy: boolean) => void
  expand: (path: string) => void
}

/** Files dragged over a tree, from the desktop or from a Files tree: `target` is the folder they
 * would land in, "" for the root, or null while none are held over it that it takes. Holding them
 * over a closed folder opens it with `expand`. Drags of anything else pass through. */
export function useFileDrop({ upload, takes, move, expand }: TreeDrops) {
  const [target, setTarget] = useState<string | null>(null)
  const hovered = useRef<string | null>(null)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const end = () => {
    setTarget(null)
    hovered.current = null
    clearTimeout(timer.current)
  }
  useEffect(() => () => clearTimeout(timer.current), [])
  /** What a drop of `event` does, and what to show for it meanwhile, or null when nothing here takes it. */
  const dropOf = (event: DragEvent<HTMLElement>) => {
    const folder = folderOf(rowAt(event.target))
    if (carriesFiles(event)) return { folder, effect: "copy" as const, run: () => upload(folder, event.dataTransfer) }
    const item = draggedItem(event.dataTransfer)
    const copy = copying(event)
    if (item === null || !("files" in item) || !takes(item.files, folder, copy)) return null
    return { folder, effect: copy ? "copy" as const : "move" as const, run: () => { endDrag(); move(item.files, folder, copy) } }
  }
  const handlers = {
    onDragOver: (event: DragEvent<HTMLElement>) => {
      const drop = dropOf(event)
      if (drop === null) return end()
      event.preventDefault()
      event.dataTransfer.dropEffect = drop.effect
      setTarget(drop.folder)
      const row = rowAt(event.target)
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
      const drop = dropOf(event)
      end()
      if (drop === null) return
      event.preventDefault()
      drop.run()
    },
  }
  return { target, handlers }
}
