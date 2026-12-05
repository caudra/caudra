import { useCallback, useEffect, useMemo, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from "react"

import type { PreviewSync, SyncPosition } from "#web/media/preview-sync"
import { clampSplit, MAX_SPLIT, MIN_SPLIT, useSplit, type ViewFamily } from "./text-view-setting"

export const RESIZE_SPLIT = "Resize editor and preview"
export const PREVIEW_PANE = "Preview"
/** How far an arrow key moves the divider. */
const KEY_STEP = 0.05
const PERCENT = 100
/** How many frames after the last scroll of one side the other side's scrolls count as echoes. */
const SETTLE_FRAMES = 3

type Side = "editor" | "preview"
export type EditorScroll = { line: number; nonce: number }

/** Where each line of `text` starts. */
export function lineStarts(text: string): number[] {
  const starts = [0]
  for (let index = text.indexOf("\n"); index !== -1; index = text.indexOf("\n", index + 1)) starts.push(index + 1)
  return starts
}

/** The line, from 1, that holds `offset`, given where each line starts. */
export function lineAt(starts: readonly number[], offset: number): number {
  let low = 0
  let high = starts.length - 1
  while (low < high) {
    const middle = Math.ceil((low + high) / 2)
    if (starts[middle]! <= offset) low = middle
    else high = middle - 1
  }
  return low + 1
}

/** Where the editor's top `line` shows in the preview: its share of the lines, and its offset. */
export function positionOfLine(starts: readonly number[], line: number): SyncPosition {
  const index = Math.max(0, Math.min(line, starts.length) - 1)
  return { fraction: starts.length > 1 ? index / (starts.length - 1) : 0, offset: starts[index] }
}

/** The editor line that shows where the preview's `position` is. */
export function lineOfPosition(starts: readonly number[], position: SyncPosition): number {
  return position.offset === undefined ? 1 + Math.round(position.fraction * (starts.length - 1)) : lineAt(starts, position.offset)
}

/** Which side the person scrolls: the other side's scrolls, the echoes of following it, count
 * for nothing until `SETTLE_FRAMES` frames pass without the leader moving. */
function leaderGuard() {
  let leader: { side: Side; frames: number } | null = null
  let frame = 0
  const tick = () => {
    if (leader === null || --leader.frames <= 0) {
      leader = null
      frame = 0
    } else frame = requestAnimationFrame(tick)
  }
  return {
    lead: (side: Side) => {
      if (leader !== null && leader.side !== side) return false
      leader = { side, frames: SETTLE_FRAMES }
      if (frame === 0) frame = requestAnimationFrame(tick)
      return true
    },
    dispose: () => cancelAnimationFrame(frame),
  }
}

/** Keeps an editor of `text` and the preview beside it scrolled to the same place, whichever
 * the person scrolls. */
export function useScrollSync(text: string) {
  const starts = useMemo(() => lineStarts(text), [text])
  const [guard] = useState(leaderGuard)
  const [request, setRequest] = useState<PreviewSync["request"]>(null)
  const [scrollTo, setScrollTo] = useState<EditorScroll>()
  useEffect(() => guard.dispose, [guard])
  const onTopLine = useCallback((line: number) => {
    if (guard.lead("editor")) setRequest(previous => ({ position: positionOfLine(starts, line), nonce: (previous?.nonce ?? 0) + 1 }))
  }, [guard, starts])
  const report = useCallback((position: SyncPosition) => {
    if (guard.lead("preview")) setScrollTo(previous => ({ line: lineOfPosition(starts, position), nonce: (previous?.nonce ?? 0) + 1 }))
  }, [guard, starts])
  const sync = useMemo<PreviewSync>(() => ({ report, request }), [report, request])
  return { sync, onTopLine, scrollTo }
}

/** `editor` and `preview` side by side, the divider between them dragged or moved with the arrow
 * keys, the editor's share remembered for files of `family`. */
export function SplitPane({ family, editor, preview }: { family: ViewFamily; editor: ReactNode; preview: ReactNode }) {
  const [ratio, setRatio] = useSplit(family)
  const [dragged, setDragged] = useState<number | null>(null)
  const shown = dragged ?? ratio
  const move = (event: PointerEvent<HTMLDivElement>) => {
    if (!event.currentTarget.hasPointerCapture(event.pointerId)) return
    const box = event.currentTarget.parentElement!.getBoundingClientRect()
    if (box.width > 0) setDragged(clampSplit((event.clientX - box.left) / box.width))
  }
  const release = () => {
    if (dragged !== null) setRatio(dragged)
    setDragged(null)
  }
  const key = (event: KeyboardEvent<HTMLDivElement>) => {
    const next = ({ ArrowLeft: shown - KEY_STEP, ArrowUp: shown - KEY_STEP, ArrowRight: shown + KEY_STEP, ArrowDown: shown + KEY_STEP, Home: MIN_SPLIT, End: MAX_SPLIT } as Record<string, number>)[event.key]
    if (next === undefined) return
    event.preventDefault()
    setRatio(next)
  }
  return <div className="flex min-h-0 flex-1 flex-col md:flex-row" data-testid="text-split">
    <div className="flex min-h-0 min-w-0 flex-col" style={{ flex: `${shown} 1 0` }}>{editor}</div>
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={RESIZE_SPLIT}
      aria-valuemin={MIN_SPLIT * PERCENT}
      aria-valuemax={MAX_SPLIT * PERCENT}
      aria-valuenow={Math.round(shown * PERCENT)}
      tabIndex={0}
      className="hidden w-1 shrink-0 cursor-col-resize touch-none bg-border hover:bg-ring focus-visible:bg-ring md:block"
      onPointerDown={event => event.currentTarget.setPointerCapture(event.pointerId)}
      onPointerMove={move}
      onPointerUp={release}
      onPointerCancel={release}
      onKeyDown={key}
    />
    <section aria-label={PREVIEW_PANE} className="flex min-h-0 min-w-0 flex-col border-t md:border-t-0" style={{ flex: `${1 - shown} 1 0` }}>{preview}</section>
  </div>
}
