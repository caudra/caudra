import { useEffect, useRef, useState, type MouseEvent, type PointerEvent } from "react"

import type { FileRef } from "@/terminal/file-links"
import { selectedTarget, type SelectedTarget } from "@/terminal/selected-target"
import { COPY, PASTE, SELECT_ALL } from "#web/terminal/clipboard"
import type { SelectionEnd, TerminalSession } from "#web/terminal/session"
import type { Point } from "#web/terminal/touch"

const SELECTION = "Selection"
export const OPEN_LINK = "Open"
export const OPEN_FILE = "Open file"
const BAR_CLASS = "pointer-events-auto absolute left-1/2 flex -translate-x-1/2 overflow-hidden rounded-md border bg-popover text-popover-foreground shadow-md"
const ACTION_CLASS = "flex min-h-11 items-center px-3 text-sm whitespace-nowrap active:bg-accent"
const HANDLE_CLASS = "pointer-events-auto absolute size-11 touch-none"
const HANDLE_DROP_CLASS = "absolute top-0 size-5 rounded-full bg-primary"
/** A handle's touch target, which hangs below the selection's end, as wide and tall as its class's `size-11`. */
const HANDLE_PX = 44
/** Room the selection's bar takes, with its gap to the selection. */
const BAR_SPACE_PX = 52
const LIFTED = "pointerup"
const ENDS = [LIFTED, "pointercancel"] as const

export interface SelectionAction {
  label: string
  /** Acts on `selected`, the text that was selected as the button was pressed. */
  act: (selected: string) => void
}

/** Where the selection's handles and bar show inside the overlay: the bottom left of its first cell, the bottom right of its last. */
interface SelectionMarks {
  start: Point
  end: Point
  barTop: number
}

function sameMarks(one: SelectionMarks | null, other: SelectionMarks | null): boolean {
  return one === other || (one !== null && other !== null && one.start.x === other.start.x && one.start.y === other.start.y && one.end.x === other.end.x && one.end.y === other.end.y && one.barTop === other.barTop)
}

/** The bar goes above the selection where it fits, else below its end handle, and always inside the overlay. */
function barTop(top: number, endBottom: number, height: number): number {
  const above = top - BAR_SPACE_PX
  return Math.min(Math.max(above >= 0 ? above : endBottom + HANDLE_PX, 0), Math.max(height - BAR_SPACE_PX, 0))
}

/** A screen reader's activation clicks with no pointer. A finger's click follows its gesture. */
export function pointerless(event: MouseEvent): boolean {
  return !(event.nativeEvent as { pointerType?: string }).pointerType
}

/**
 * The selection's actions, above or below it. A button acts as the finger that pressed it lifts, on the text selected
 * as it went down, even when the selection or the bar went away in between, and it keeps its touch from the screen.
 */
export function SelectionBar({ top, actions, selected, onAct }: { top: number; actions: SelectionAction[]; selected: () => string; onAct?: () => void }) {
  const press = (event: PointerEvent, act: SelectionAction["act"]) => {
    event.preventDefault()
    event.stopPropagation()
    const text = selected()
    const pointer = event.pointerId
    // On the window, which still hears the finger once the bar is gone.
    const ended = (end: globalThis.PointerEvent) => {
      if (end.pointerId !== pointer) return
      for (const type of ENDS) window.removeEventListener(type, ended, true)
      if (end.type !== LIFTED) return
      onAct?.()
      act(text)
    }
    for (const type of ENDS) window.addEventListener(type, ended, true)
  }
  return (
    <div className={BAR_CLASS} style={{ top }} onTouchStart={(event) => event.stopPropagation()}>
      {actions.map(({ label, act }) => (
        <button
          key={label}
          type="button"
          className={ACTION_CLASS}
          onPointerDown={(event) => press(event, act)}
          onClick={(event) => {
            if (!pointerless(event)) return
            onAct?.()
            act(selected())
          }}
        >
          {label}
        </button>
      ))}
    </div>
  )
}

export interface SelectionOverlayProps {
  session: TerminalSession | null
  onCopy: (text: string) => void
  onPaste: () => void
  onOpenUrl: (url: string) => void
  onOpenFile: (file: FileRef) => void
  /** Each of the bar's actions, as it acts. */
  onAct?: () => void
}

/**
 * A touch selection's drag handles and its bar of actions, over the terminal's screen. Place it after the session's
 * element, filling the same box: the session isolates its element, so the overlay draws and takes touches above
 * every layer xterm draws. Only the handles and the bar take pointers.
 */
export function SelectionOverlay({ session, onCopy, onPaste, onOpenUrl, onOpenFile, onAct }: SelectionOverlayProps) {
  const overlay = useRef<HTMLDivElement>(null)
  const [marks, setMarks] = useState<SelectionMarks | null>(null)
  const [target, setTarget] = useState<SelectedTarget>(null)
  // The finger on a selection handle, and how far the middle of the cell the handle holds is from it.
  const handleDrag = useRef<{ pointer: number; grab: Point } | null>(null)

  useEffect(() => {
    if (session === null) return
    const place = () => {
      const cells = session.selectionCells()
      const box = overlay.current?.getBoundingClientRect()
      const next = cells && box
        ? {
            start: { x: cells.first.left - box.left, y: cells.first.bottom - box.top },
            end: { x: cells.last.right - box.left, y: cells.last.bottom - box.top },
            barTop: barTop(cells.first.top - box.top, cells.last.bottom - box.top, box.height),
          }
        : null
      setMarks((shown) => (sameMarks(shown, next) ? shown : next))
    }
    const watches = [
      session.onSelectionChange(() => {
        place()
        setTarget(selectedTarget(session.xterm.getSelection()))
      }),
      session.xterm.onRender(place),
      session.xterm.onScroll(place),
    ]
    return () => {
      for (const watch of watches) watch.dispose()
      setMarks(null)
    }
  }, [session])

  const grabHandle = (end: SelectionEnd, event: PointerEvent<HTMLDivElement>) => {
    event.preventDefault()
    const cells = session?.selectionCells()
    if (!session || !cells) return
    event.currentTarget.setPointerCapture(event.pointerId)
    session.grabSelection(end)
    const cell = end === "start" ? cells.first : cells.last
    handleDrag.current = { pointer: event.pointerId, grab: { x: (cell.left + cell.right) / 2 - event.clientX, y: (cell.top + cell.bottom) / 2 - event.clientY } }
  }
  const dragHandle = (event: PointerEvent) => {
    const drag = handleDrag.current
    if (drag?.pointer === event.pointerId) session?.dragSelection({ x: event.clientX + drag.grab.x, y: event.clientY + drag.grab.y })
  }
  const dropHandle = (event: PointerEvent) => {
    if (handleDrag.current?.pointer === event.pointerId) handleDrag.current = null
  }
  const clear = () => session?.xterm.clearSelection()
  const actions: SelectionAction[] = [
    {
      label: COPY,
      act: (selected) => {
        if (selected) onCopy(selected)
        clear()
      },
    },
    {
      label: PASTE,
      act: () => {
        clear()
        onPaste()
      },
    },
    { label: SELECT_ALL, act: () => session?.xterm.selectAll() },
    ...(target === null
      ? []
      : [
          {
            label: "url" in target ? OPEN_LINK : OPEN_FILE,
            act: () => {
              if ("url" in target) onOpenUrl(target.url)
              else onOpenFile(target.file)
              clear()
            },
          },
        ]),
  ]

  return (
    // Always there: the Android WebView's accessibility tree misses an element added beside the others later.
    <div ref={overlay} role="group" aria-label={SELECTION} className="pointer-events-none absolute inset-0">
      {marks && (
        <>
          {(["start", "end"] as const).map((end) => (
            <div
              key={end}
              aria-hidden
              className={HANDLE_CLASS}
              style={{ left: end === "start" ? marks.start.x - HANDLE_PX : marks.end.x, top: marks[end].y }}
              onPointerDown={(event) => grabHandle(end, event)}
              onPointerMove={dragHandle}
              onPointerUp={dropHandle}
              onPointerCancel={dropHandle}
              onLostPointerCapture={dropHandle}
            >
              <span className={`${HANDLE_DROP_CLASS} ${end === "start" ? "right-0 rounded-tr-none" : "left-0 rounded-tl-none"}`} />
            </div>
          ))}
          <SelectionBar top={marks.barTop} actions={actions} selected={() => session?.xterm.getSelection() ?? ""} onAct={onAct} />
        </>
      )}
    </div>
  )
}
