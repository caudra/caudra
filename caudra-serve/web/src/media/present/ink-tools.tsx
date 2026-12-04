import { useEffect, useMemo, useRef, useState } from "react"
import { EraserIcon, HighlighterIcon, PenIcon, PenToolIcon, PinIcon, Redo2Icon, Trash2Icon, Undo2Icon } from "lucide-react"
import { toast } from "sonner"

import { CLEAR_INK, INK_TOOL_NAMES, INK_TOOLBAR, inkColorName, inkFull, KEEP_INK, KEEPING_INK, REDO_INK, STYLUS_DRAWS, STYLUS_DRAWS_HINT, TALK_INK_FULL, UNDO_INK } from "../drawing-words"
import { cleared, EMPTY_PAGE, erased, forgotten, INK_COLORS, inkColor, inkPoints, MAX_PAGE_STROKES, MAX_TALK_POINTS, redone, talkInkFits, undone, withStroke, type InkColor, type InkMode, type InkPage, type InkTool, type Stroke } from "./ink"
import type { InkPen } from "./ink-layer"

const ACTION = "media-action text-white"
const INITIAL_COLOR: InkColor = "red"
const TOOL_ICONS = { pen: PenIcon, highlighter: HighlighterIcon, eraser: EraserIcon } as const
const MODES: readonly InkMode[] = ["pen", "highlighter", "eraser"]

export type Ink = ReturnType<typeof useInk>

/** The ink of a talk, kept for each slide while Present runs, the ink over the slide of the frame
 * `slide`, the strokes of it `shown` at step `step`, each from the step it was drawn at, and the
 * tools that draw it. `live` hears each stroke as it grows, at most once a frame, and null for one
 * that goes without being added. */
export function useInk(slide: string, step: number, live: (stroke: Stroke | null) => void) {
  const [pages, setPages] = useState<ReadonlyMap<string, InkPage>>(() => new Map())
  const [active, setActive] = useState(false)
  const [tool, setTool] = useState<InkTool>("pen")
  const [erasing, setErasing] = useState(false)
  const [color, setColor] = useState(INITIAL_COLOR)
  const [stylus, setStylus] = useState(true)
  const [drawnAt, setDrawnAt] = useState<ReadonlyMap<string, number>>(() => new Map())
  const growing = useLiveStroke(live)
  const page = pages.get(slide) ?? EMPTY_PAGE
  const shown = useMemo(() => page.strokes.filter(({ id }) => (drawnAt.get(id) ?? 0) <= step), [page.strokes, drawnAt, step])
  const change = (next: (page: InkPage) => InkPage, at = slide) =>
    setPages((current) => {
      const was = current.get(at) ?? EMPTY_PAGE
      const now = next(was)
      return now === was ? current : new Map(current).set(at, now)
    })
  /** Undoes or redoes a change to the slide's ink, unless the strokes it brings back would hold more
   * than a talk holds. */
  const restore = (step: (page: InkPage) => InkPage) => {
    if (talkInkFits(pages, slide, step(page))) change(step)
    else toast.info(TALK_INK_FULL)
  }
  const refusal = (stroke: Stroke) => (page.strokes.length >= MAX_PAGE_STROKES ? inkFull(MAX_PAGE_STROKES) : inkPoints(pages.values()) + stroke.points.length > MAX_TALK_POINTS ? TALK_INK_FULL : null)
  const pen: InkPen = {
    active,
    tool,
    erasing,
    color,
    stylus,
    add: (stroke) => {
      const refused = refusal(stroke)
      if (refused !== null) {
        toast.info(refused)
        return growing.send(null)
      }
      growing.settle()
      setDrawnAt((current) => new Map(current).set(stroke.id, step))
      change((was) => withStroke(was, stroke))
    },
    erase: (ids) => change((was) => erased(was, ids)),
    live: growing.send,
  }
  return {
    page,
    shown,
    pen,
    /** The step the stroke was drawn at. */
    stepOf: (stroke: Stroke) => drawnAt.get(stroke.id) ?? 0,
    toggle: () => setActive(!active),
    stop: () => setActive(false),
    /** Draws with `mode`, or erases, from now on. */
    pick: (mode: InkMode) => {
      setActive(true)
      setErasing(mode === "eraser")
      if (mode !== "eraser") setTool(mode)
    },
    /** Erases, or draws again when erasing already. */
    toggleEraser: () => {
      setErasing(!(active && erasing))
      setActive(true)
    },
    paint: (color: InkColor) => {
      setColor(color)
      setErasing(false)
    },
    setStylus,
    undo: () => restore(undone),
    redo: () => restore(redone),
    clear: () => change(cleared),
    /** Drops the strokes `ids` names from the ink over the slide of the frame `at`, once the slide shows them. */
    forget: (at: string, ids: ReadonlySet<string>) => change((was) => forgotten(was, ids), at),
  }
}

/** Sends the stroke being drawn to `live` once a frame at most, the latest points it holds by then,
 * and null at once. `settle` drops a send still waiting, as the stroke it would send was added. */
function useLiveStroke(live: (stroke: Stroke | null) => void) {
  const frame = useRef(0)
  const latest = useRef<Stroke | null>(null)
  const settle = () => {
    cancelAnimationFrame(frame.current)
    frame.current = 0
  }
  useEffect(() => settle, [])
  return {
    send: (stroke: Stroke | null) => {
      latest.current = stroke
      if (stroke === null) {
        settle()
        return live(null)
      }
      if (frame.current !== 0) return
      frame.current = requestAnimationFrame(() => {
        frame.current = 0
        if (latest.current) live(latest.current)
      })
    },
    settle,
  }
}

/** The ink tools: pen, highlighter and eraser, the colours, undo, redo and clear, whether a stylus
 * draws while ink mode is off, and with `keep` the action that puts the slide's ink into the drawing. */
export function InkBar({ ink, theme, keep, keeping }: { ink: Ink; theme: "light" | "dark"; keep?: () => void; keeping: boolean }) {
  const { page, pen } = ink
  const mode: InkMode = pen.erasing ? "eraser" : pen.tool
  return (
    <div role="toolbar" aria-label={INK_TOOLBAR} className="flex shrink-0 flex-wrap items-center justify-center gap-1 p-1" data-testid="ink-bar">
      {MODES.map((each) => {
        const Icon = TOOL_ICONS[each]
        return (
          <button key={each} type="button" className={ACTION} aria-pressed={mode === each} onClick={() => ink.pick(each)} aria-label={INK_TOOL_NAMES[each]} title={INK_TOOL_NAMES[each]}>
            <Icon className="size-4" />
          </button>
        )
      })}
      {INK_COLORS.map((each) => (
        <button key={each} type="button" className={ACTION} aria-pressed={!pen.erasing && pen.color === each} onClick={() => ink.paint(each)} aria-label={inkColorName(each, theme)} title={inkColorName(each, theme)}>
          <span className="size-4 rounded-full border border-white/50" style={{ backgroundColor: inkColor(each, theme) }} />
        </button>
      ))}
      <button type="button" className={ACTION} disabled={page.past.length === 0} onClick={ink.undo} aria-label={UNDO_INK} title={UNDO_INK}>
        <Undo2Icon className="size-4" />
      </button>
      <button type="button" className={ACTION} disabled={page.future.length === 0} onClick={ink.redo} aria-label={REDO_INK} title={REDO_INK}>
        <Redo2Icon className="size-4" />
      </button>
      <button type="button" className={ACTION} disabled={page.strokes.length === 0} onClick={ink.clear} aria-label={CLEAR_INK} title={CLEAR_INK}>
        <Trash2Icon className="size-4" />
      </button>
      <button type="button" className={ACTION} aria-pressed={pen.stylus} onClick={() => ink.setStylus(!pen.stylus)} title={STYLUS_DRAWS_HINT}>
        <PenToolIcon className="size-4" />
        {STYLUS_DRAWS}
      </button>
      {keep && (
        <button type="button" className={ACTION} disabled={keeping || page.strokes.length === 0} onClick={keep}>
          <PinIcon className="size-4" />
          {keeping ? KEEPING_INK : KEEP_INK}
        </button>
      )}
    </div>
  )
}
