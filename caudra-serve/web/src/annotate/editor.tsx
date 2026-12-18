import { useEffect, useImperativeHandle, useRef, useState, type Ref } from "react"
import { ZoomInIcon, ZoomOutIcon } from "lucide-react"
import { toast } from "sonner"

import { Button } from "#web/components/ui/button"
import { Dialog, DialogContent } from "#web/components/ui/dialog"
import { EditorHelp } from "./help"
import { canRedo, canUndo, commit, redo, startHistory, undo } from "./history"
import { MAC, editorAction, keyTitle, pickedColor, type EditorAction } from "./keys"
import {
  MAX_LABEL_CHARS,
  MAX_MARKS,
  beginMark,
  constrain,
  dragMark,
  drawn,
  duplicateMarks,
  extendMark,
  grabAt,
  marksAlong,
  marksInBox,
  moveMarks,
  nextMarker,
  outlineAll,
  removeMarks,
  spanned,
  straight,
  withFill,
  type Grab,
  type Mark,
  type MarkStyle,
  type Point,
  type Size
} from "@/annotate/marks"
import { MARKS_FULL } from "@/annotate/playback"
import { drawMarks, drawSelection, drawSelectionBox, measureWith, pictureBlob, type Picture } from "./render"
import { ActionButton, SIZES, TOOL_ACTIONS, Toolbar, type EditorTool } from "./toolbar"
import {
  ZOOM_STEP,
  clampView,
  fitView,
  maxZoom,
  panBy,
  viewOf,
  viewScale,
  zoomAt,
  zoomToScale,
  type View
} from "./viewport"
import "./annotate.css"

export const IMAGE_UNREADABLE = "Could not open this image to draw on it."
export const TOO_MANY_MARKS = `An image takes at most ${MAX_MARKS} marks. Undo one first.`
/** How far from a mark, in screen pixels, a press still selects it. */
const MOUSE_REACH_PX = 8
const TOUCH_REACH_PX = 22
const HANDLE_RADIUS_PX = 7
const NUDGE_PX = 1
const NUDGE_SHIFT_PX = 5
const DUPLICATE_OFFSET_PX = 10
const NUDGE_DIRECTIONS: Record<string, Point> = {
  ArrowUp: { x: 0, y: -1 },
  ArrowDown: { x: 0, y: 1 },
  ArrowLeft: { x: -1, y: 0 },
  ArrowRight: { x: 1, y: 0 }
}
/** Pixels a wheel scrolls per line, for mice that report lines. */
const WHEEL_LINE_PX = 16
/** How far one wheel event zooms: a mouse notch about one zoom step, a pinch a little at a time. */
const WHEEL_ZOOM_RATE = 0.01
const MAX_WHEEL_DELTA = 25
/** Where keys belong to something other than the editor: text fields and the Size menu. */
const OWN_KEYS = 'input, textarea, [role="menu"]'

/** What a press that is still down is doing: drawing a mark, dragging marks or a handle, spanning
 * a selection box that adds to the marks `kept` selected, or erasing. A Shift+press on a selected mark
 * that never moves takes it out of the selection (`deselect`). */
type Gesture = { id: number; from: Point } & (
  | { kind: "draw"; mark: Mark }
  | { kind: "drag"; grab: Grab; indices: number[]; to: Point; constrained: boolean; deselect: boolean }
  | { kind: "box"; kept: number[]; to: Point }
  | { kind: "erase"; last: Point; erased: number[] }
)
type Drag = Extract<Gesture, { kind: "drag" }>
type SelectionBox = Extract<Gesture, { kind: "box" }>
/** A pan by Space+drag or the middle button, or a two-finger pinch that started at `view`, with
 * `middle` in stage pixels. */
type Navigation = { kind: "pan"; id: number; last: Point } | { kind: "pinch"; distance: number; middle: Point; view: View }
/** A label being typed: a new one at `at`, or the one at `index` in the list. */
type Typing = { at: Point; text: string; index: number | null }

/** `list` as `drag` leaves it: the held marks moved together, or one mark reshaped by a handle. */
function dragged(list: Mark[], { grab, indices, from, to, constrained }: Drag, image: Size): Mark[] {
  if (grab.handle !== "move")
    return list.with(grab.index, dragMark(list[grab.index], grab.handle, from, to, image, constrained))
  const end = constrained ? straight(from, to) : to
  return moveMarks(list, indices, end.x - from.x, end.y - from.y, image)
}

/** `mark` drawn on to `to`, constrained while Shift is held. */
function drawnTo(mark: Mark, from: Point, to: Point, constrained: boolean, image: Size): Mark {
  return extendMark(mark, from, constrained ? constrain(mark.kind, from, to, image) : to)
}

export type EditorProps = {
  title: string
  image: Picture
  initial: Mark[]
  /** The most marks the list may hold, fewer than an image takes while the file's other notes carry
   * some of those its notes take in all. */
  limit?: number
  confirmLabel: string
  onConfirm: (list: Mark[]) => void
  onCancel: () => void
}

/** What the dialog around the editor hands on to it: its focus, and the keys and presses that reach it. */
type EditorHandle = {
  focus: () => void
  pressed: () => void
  escape: (event: KeyboardEvent) => void
  keyDown: (event: React.KeyboardEvent<HTMLDivElement>) => void
  keyUp: (event: React.KeyboardEvent<HTMLDivElement>) => void
}

/** Draws marks over `image`. It only edits the list: the caller renders and keeps the result. The
 * editor keeps its state below the dialog, so a stroke draws the editor again, not the dialog. */
export default function AnnotateEditor(props: EditorProps) {
  const editor = useRef<EditorHandle>(null)
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) props.onCancel()
      }}
    >
      <DialogContent
        className="annotate-dialog"
        showCloseButton={false}
        foldable={false}
        aria-describedby={undefined}
        onOpenAutoFocus={(event) => {
          event.preventDefault()
          editor.current?.focus()
        }}
        onPointerDownCapture={() => editor.current?.pressed()}
        onEscapeKeyDown={(event) => editor.current?.escape(event)}
        onKeyDown={(event) => editor.current?.keyDown(event)}
        onKeyUp={(event) => editor.current?.keyUp(event)}
      >
        <Editor {...props} ref={editor} />
      </DialogContent>
    </Dialog>
  )
}

function Editor({ title, image, initial, limit = MAX_MARKS, confirmLabel, onConfirm, onCancel, ref }: EditorProps & { ref: Ref<EditorHandle> }) {
  const fullMessage = limit < MAX_MARKS ? MARKS_FULL : TOO_MANY_MARKS
  const [tool, setTool] = useState<EditorTool>("arrow")
  const [style, setStyle] = useState<MarkStyle>({ color: "red", size: "medium" })
  const [fill, setFill] = useState(false)
  const [changes, setChanges] = useState(() => startHistory(initial))
  const [selected, setSelected] = useState<number[]>([])
  const [gesture, setGesture] = useState<Gesture | null>(null)
  const [typing, setTyping] = useState<Typing | null>(null)
  const [picking, setPicking] = useState(false)
  const [help, setHelp] = useState(false)
  const [bitmap, setBitmap] = useState<ImageBitmap | null>(null)
  const [failed, setFailed] = useState(false)
  const [stageSize, setStageSize] = useState<Size | null>(null)
  const [view, setView] = useState<View | null>(null)
  const [navigating, setNavigating] = useState<Navigation | null>(null)
  const [spaceHeld, setSpaceHeld] = useState(false)
  const canvas = useRef<HTMLCanvasElement>(null)
  const stage = useRef<HTMLDivElement>(null)
  /** Where each finger on the stage is, in client pixels. */
  const touches = useRef(new Map<number, Point>())

  useEffect(() => {
    let cancelled = false
    let loaded: ImageBitmap | null = null
    Promise.resolve()
      .then(() => createImageBitmap(pictureBlob(image)))
      .then(
        (decoded) => {
          if (cancelled) decoded.close()
          else setBitmap((loaded = decoded))
        },
        () => {
          if (!cancelled) setFailed(true)
        }
      )
    return () => {
      cancelled = true
      loaded?.close()
    }
  }, [image.mimeType, image.data])

  useEffect(() => {
    const element = stage.current
    if (!bitmap || !element) return
    const measure = () => {
      const size = { width: element.clientWidth, height: element.clientHeight }
      if (!size.width || !size.height) return
      setStageSize(size)
      setView((current) => (current ? clampView(current, size, bitmap) : fitView(size, bitmap)))
    }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(element)
    return () => observer.disconnect()
  }, [bitmap])

  useEffect(() => {
    const element = stage.current
    if (!bitmap || !stageSize || !element) return
    const wheel = (event: WheelEvent) => {
      event.preventDefault()
      const unit = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? WHEEL_LINE_PX : 1
      const [dx, dy] = [event.deltaX * unit, event.deltaY * unit]
      const box = element.getBoundingClientRect()
      const anchor = { x: event.clientX - box.left, y: event.clientY - box.top }
      const factor = Math.exp(-Math.min(MAX_WHEEL_DELTA, Math.max(-MAX_WHEEL_DELTA, dy)) * WHEEL_ZOOM_RATE)
      setView((current) => {
        if (!current) return current
        if (event.ctrlKey || event.metaKey) return zoomAt(current, factor, anchor, stageSize, bitmap)
        return event.shiftKey && !dx ? panBy(current, -dy, 0, stageSize, bitmap) : panBy(current, -dx, -dy, stageSize, bitmap)
      })
    }
    element.addEventListener("wheel", wheel, { passive: false })
    return () => element.removeEventListener("wheel", wheel)
  }, [bitmap, stageSize])

  useEffect(() => {
    const release = () => setSpaceHeld(false)
    window.addEventListener("blur", release)
    return () => window.removeEventListener("blur", release)
  }, [])

  const list = changes.list
  const shown =
    gesture?.kind === "draw" ? [...list, gesture.mark] : gesture?.kind === "drag" && bitmap ? dragged(list, gesture, bitmap) : list
  /** Image pixels per screen pixel, as the canvas is shown now. */
  const scale = () => {
    const width = canvas.current?.getBoundingClientRect().width
    return bitmap && width ? bitmap.width / width : 1
  }
  const context = () => canvas.current?.getContext("2d") ?? null
  /** How far from a mark, in image pixels, a press still reaches it. */
  const reach = (touch: boolean) => (touch ? TOUCH_REACH_PX : MOUSE_REACH_PX) * scale()

  useEffect(() => {
    const drawing = context()
    if (!bitmap || !drawing) return
    const handle = HANDLE_RADIUS_PX * scale()
    drawing.clearRect(0, 0, bitmap.width, bitmap.height)
    drawing.drawImage(bitmap, 0, 0)
    const erased = gesture?.kind === "erase" ? gesture.erased : []
    drawMarks(drawing, typing?.index == null ? shown : shown.toSpliced(typing.index, 1), bitmap, erased)
    drawSelection(drawing, selected.map((index) => shown[index]), bitmap, handle)
    if (gesture?.kind === "box") drawSelectionBox(drawing, spanned(gesture.from, gesture.to), handle)
  }, [bitmap, list, gesture, selected, typing?.index, view])

  /** Changes the view, once the stage and the image have sizes. */
  const reframe = (next: (current: View, stage: Size, image: Size) => View) => {
    if (stageSize && bitmap) setView((current) => current && next(current, stageSize, bitmap))
  }
  const zoomBy = (factor: number) =>
    reframe((current, size, image) => zoomAt(current, factor, { x: size.width / 2, y: size.height / 2 }, size, image))
  /** Shows the selected marks, or all of them, as large as fits. */
  const zoomToMarks = () => {
    const drawing = context()
    const marks = selected.length ? selected.map((index) => list[index]) : list
    if (!drawing || !bitmap || !marks.length) return reframe((_, size, image) => fitView(size, image))
    const box = outlineAll(marks, bitmap, measureWith(drawing))
    reframe((_, size, image) => viewOf(box, size, image))
  }
  const shownScale = view && stageSize && bitmap ? viewScale(view, stageSize, bitmap) : null
  const placement =
    view && shownScale && bitmap
      ? { left: view.x, top: view.y, width: bitmap.width * shownScale, height: bitmap.height * shownScale }
      : undefined
  /** Where the fingers on the stage are, for a pinch. */
  const pinch = () => {
    const [a, b] = [...touches.current.values()]
    const box = stage.current?.getBoundingClientRect()
    return {
      distance: Math.max(1, Math.hypot(a.x - b.x, a.y - b.y)),
      middle: { x: (a.x + b.x) / 2 - (box?.left ?? 0), y: (a.y + b.y) / 2 - (box?.top ?? 0) }
    }
  }
  /** Starts a pan by the middle button or Space+drag, or a pinch once a second finger lands, in
   * place of what the press would do on the canvas. */
  const navigateFrom = (event: React.PointerEvent<HTMLDivElement>) => {
    const at = { x: event.clientX, y: event.clientY }
    if (event.pointerType === "touch") touches.current.set(event.pointerId, at)
    if (!view) return
    if (touches.current.size === 2) {
      setGesture(null)
      setNavigating({ kind: "pinch", ...pinch(), view })
    } else if (event.button === 1 || (event.button === 0 && spaceHeld && event.pointerType !== "touch")) {
      event.preventDefault()
      event.currentTarget.setPointerCapture(event.pointerId)
      setNavigating({ kind: "pan", id: event.pointerId, last: at })
    } else return
    event.stopPropagation()
  }
  const navigate = (event: React.PointerEvent<HTMLDivElement>) => {
    const at = { x: event.clientX, y: event.clientY }
    if (touches.current.has(event.pointerId)) touches.current.set(event.pointerId, at)
    if (!navigating) return
    event.stopPropagation()
    if (navigating.kind === "pan") {
      if (event.pointerId !== navigating.id) return
      reframe((current, size, image) => panBy(current, at.x - navigating.last.x, at.y - navigating.last.y, size, image))
      setNavigating({ ...navigating, last: at })
    } else if (touches.current.size === 2) {
      const { distance, middle } = pinch()
      reframe((_, size, image) =>
        panBy(
          zoomAt(navigating.view, distance / navigating.distance, navigating.middle, size, image),
          middle.x - navigating.middle.x,
          middle.y - navigating.middle.y,
          size,
          image
        )
      )
    }
  }
  const stopNavigating = (event: React.PointerEvent<HTMLDivElement>) => {
    touches.current.delete(event.pointerId)
    if (!navigating) return
    event.stopPropagation()
    if (navigating.kind === "pan" ? navigating.id === event.pointerId : touches.current.size < 2) setNavigating(null)
  }

  const change = (next: Mark[]) => setChanges(commit(changes, next))
  /** The marks with the label being typed in place: added, rewritten, or removed when emptied. */
  const typed = () => {
    if (!typing) return list
    const text = typing.text.trim()
    if (typing.index === null)
      return text && list.length < limit ? [...list, { kind: "text", ...style, at: typing.at, text } satisfies Mark] : list
    const label = list[typing.index]
    if (!text) return removeMarks(list, [typing.index])
    return label.kind === "text" && label.text !== text ? list.with(typing.index, { ...label, text }) : list
  }
  const editLabel = (marks: Mark[], index: number) => {
    const label = marks[index]
    if (label.kind !== "text") return
    setSelected([])
    setTyping({ at: label.at, text: label.text, index })
  }
  /** The label a press at `point` lands on, if any. */
  const labelAt = (marks: Mark[], point: Point, touch: boolean) => {
    const drawing = context()
    if (!bitmap || !drawing) return null
    const grab = grabAt(marks, null, point, reach(touch), bitmap, measureWith(drawing))
    return grab && marks[grab.index].kind === "text" ? grab.index : null
  }
  /** Where an image point sits in the stage, in CSS pixels, as the view places the canvas. */
  const inStage = (at: Point) =>
    placement && shownScale
      ? { left: placement.left + at.x * shownScale, top: placement.top + at.y * shownScale }
      : { left: 0, top: 0 }
  const add = (mark: Mark) => {
    if (list.length >= limit) toast.error(fullMessage)
    else change([...list, mark])
  }
  const stepBack = () => {
    if (typing) return setTyping(null)
    setChanges(undo(changes))
    setSelected([])
  }
  const stepForward = () => {
    setChanges(redo(changes))
    setSelected([])
  }
  const remove = () => {
    if (!selected.length) return
    change(removeMarks(list, selected))
    setSelected([])
  }
  const clear = () => {
    if (list.length) change([])
    setTyping(null)
    setSelected([])
  }
  const duplicate = () => {
    if (!bitmap || !selected.length) return
    if (list.length + selected.length > limit) return toast.error(fullMessage)
    const copied = duplicateMarks(list, selected, DUPLICATE_OFFSET_PX * scale(), bitmap)
    change(copied.list)
    setSelected(copied.indices)
  }
  const nudge = (key: string, far: boolean) => {
    const direction = NUDGE_DIRECTIONS[key]
    if (!bitmap || !direction || !selected.length) return
    const step = (far ? NUDGE_SHIFT_PX : NUDGE_PX) * scale()
    change(moveMarks(list, selected, direction.x * step, direction.y * step, bitmap))
  }
  /** Sets the style of new marks, and of the selected marks. */
  const restyle = (update: Partial<MarkStyle>) => {
    setStyle({ ...style, ...update })
    const next = list.map((mark, index) => (selected.includes(index) ? { ...mark, ...update } : mark))
    if (next.some((mark, index) => mark.color !== list[index].color || mark.size !== list[index].size)) change(next)
  }
  /** Turns the highlight fill of new boxes, and of the selected boxes, on or off. */
  const toggleFill = () => {
    setFill(!fill)
    const boxes = selected.filter((index) => list[index].kind === "rect")
    if (boxes.length) change(list.map((mark, index) => (boxes.includes(index) ? withFill(mark, !fill) : mark)))
  }
  const resize = (step: number) => {
    const size = SIZES[Math.min(SIZES.length - 1, Math.max(0, SIZES.indexOf(style.size) + step))]
    restyle({ size })
  }
  const choose = (choice: EditorTool) => {
    setTool(choice)
    if (choice !== "select") setSelected([])
  }
  /** The marks a selection box from `from` to `to` picks, with those it keeps. */
  const boxed = ({ kept, from }: SelectionBox, to: Point, image: Size) => {
    const drawing = context()
    const inside = drawing ? marksInBox(list, spanned(from, to), image, measureWith(drawing)) : []
    return [...kept, ...inside.filter((index) => !kept.includes(index))]
  }
  const pointAt = (event: React.MouseEvent): Point | null => {
    const rect = canvas.current?.getBoundingClientRect()
    if (!bitmap || !rect?.width || !rect.height) return null
    const along = (offset: number, shown: number, pixels: number) =>
      Math.min(pixels, Math.max(0, (offset * pixels) / shown))
    return {
      x: along(event.clientX - rect.left, rect.width, bitmap.width),
      y: along(event.clientY - rect.top, rect.height, bitmap.height)
    }
  }
  const run = (action: EditorAction, key = "") => {
    const choice = TOOL_ACTIONS[action]
    if (choice) return choose(choice)
    switch (action) {
      case "pick-color":
        return setPicking(true)
      case "fill":
        return toggleFill()
      case "size-down":
        return resize(-1)
      case "size-up":
        return resize(1)
      case "undo":
        return stepBack()
      case "redo":
        return stepForward()
      case "select-all":
        setTool("select")
        return setSelected(list.map((_, index) => index))
      case "duplicate":
        return duplicate()
      case "delete":
        return remove()
      case "edit-label":
        return selected.length === 1 ? editLabel(list, selected[0]) : undefined
      case "clear":
        return clear()
      case "nudge":
      case "nudge-far":
        return nudge(key, action === "nudge-far")
      case "zoom-in":
        return zoomBy(ZOOM_STEP)
      case "zoom-out":
        return zoomBy(1 / ZOOM_STEP)
      case "zoom-actual":
        return reframe((current, size, image) => zoomToScale(current, 1, size, image))
      case "zoom-fit":
        return reframe((_, size, image) => fitView(size, image))
      case "zoom-selection":
        return zoomToMarks()
      case "help":
        return setHelp(true)
    }
  }

  useImperativeHandle(ref, () => ({
    focus: () => canvas.current?.focus(),
    pressed: () => setPicking(false),
    escape: (event) => {
      if (!picking && !typing && !selected.length) return
      event.preventDefault()
      if (picking) setPicking(false)
      else if (typing) setTyping(null)
      else setSelected([])
    },
    keyDown: (event) => {
      const target = event.target instanceof Element ? event.target : null
      if (typing || help || event.nativeEvent.isComposing || target?.closest(OWN_KEYS)) return
      if (picking) {
        setPicking(false)
        const color = pickedColor(event.nativeEvent, MAC)
        if (color) {
          event.preventDefault()
          return restyle({ color })
        }
      }
      if (event.code === "Space" && !target?.closest("button")) {
        event.preventDefault()
        return setSpaceHeld(true)
      }
      const action = editorAction(event.nativeEvent, MAC)
      if (!action || (action === "edit-label" && target !== canvas.current)) return
      event.preventDefault()
      run(action, event.key)
    },
    keyUp: (event) => {
      if (event.code === "Space") setSpaceHeld(false)
    }
  }))

  return (
    <>
      <Toolbar
        title={title}
        tool={tool}
        onTool={choose}
        style={style}
        onStyle={restyle}
        fill={fill}
        onFill={toggleFill}
        picking={picking}
        onUndo={canUndo(changes) || typing ? stepBack : undefined}
        onRedo={canRedo(changes) ? stepForward : undefined}
        onDelete={selected.length ? remove : undefined}
        onClear={list.length || typing ? clear : undefined}
        onHelp={() => setHelp(true)}
      >
        <Button variant="ghost" className="annotate-text-button" onClick={onCancel}>
          Cancel
        </Button>
        <Button className="annotate-text-button" onClick={() => onConfirm(typed())}>
          {confirmLabel}
        </Button>
      </Toolbar>
      <div
        ref={stage}
        className="annotate-stage"
        data-pan={navigating?.kind === "pan" ? "active" : spaceHeld ? "ready" : undefined}
        onPointerDownCapture={navigateFrom}
        onPointerMoveCapture={navigate}
        onPointerUpCapture={stopNavigating}
        onPointerCancelCapture={stopNavigating}
      >
        {failed ? (
          <p role="alert" className="annotate-message">
            {IMAGE_UNREADABLE}
          </p>
        ) : (
          <canvas
            ref={canvas}
            tabIndex={0}
            width={bitmap?.width}
            height={bitmap?.height}
            className="annotate-canvas"
            style={placement}
            data-placed={placement ? "" : undefined}
            data-testid="annotate-canvas"
            data-tool={tool}
            role="img"
            aria-label={`${title}. Drag or click to draw. Press ? for shortcuts.`}
            onPointerDown={(event) => {
              if (event.button !== 0 || gesture) return
              const point = pointAt(event)
              const drawing = context()
              if (!point || !bitmap || !drawing) return
              event.preventDefault()
              event.currentTarget.focus()
              const id = event.pointerId
              const touch = event.pointerType === "touch"
              const marks = typed()
              if (typing) {
                change(marks)
                setTyping(null)
                if (tool !== "text") return
              }
              if (tool === "text") {
                const label = labelAt(marks, point, touch)
                if (label !== null) editLabel(marks, label)
                else if (marks.length >= limit) toast.error(fullMessage)
                else setTyping({ at: point, text: "", index: null })
              } else if (tool === "select") {
                const single = selected.length === 1 ? selected[0] : null
                const grab = grabAt(list, single, point, reach(touch), bitmap, measureWith(drawing))
                event.currentTarget.setPointerCapture(id)
                if (!grab) {
                  const kept = event.shiftKey ? selected : []
                  setSelected(kept)
                  return setGesture({ kind: "box", id, from: point, to: point, kept })
                }
                const held = selected.includes(grab.index)
                const picked = held ? selected : event.shiftKey ? [...selected, grab.index] : [grab.index]
                const deselect = event.shiftKey && held && grab.handle === "move"
                setSelected(picked)
                const mark = list[grab.index]
                setStyle({ color: mark.color, size: mark.size })
                if (mark.kind === "rect") setFill(!!mark.fill)
                setGesture({ kind: "drag", id, from: point, to: point, grab, indices: picked, constrained: false, deselect })
              } else if (tool === "eraser") {
                event.currentTarget.setPointerCapture(id)
                const erased = marksAlong(list, point, point, reach(touch), bitmap, measureWith(drawing))
                setGesture({ kind: "erase", id, from: point, last: point, erased })
              } else if (tool === "marker") add({ kind: "marker", ...style, at: point, n: nextMarker(list) })
              else if (list.length >= limit) toast.error(fullMessage)
              else {
                event.currentTarget.setPointerCapture(id)
                setGesture({ kind: "draw", id, from: point, mark: beginMark(tool, style, point, fill) })
              }
            }}
            onPointerMove={(event) => {
              const point = pointAt(event)
              if (!point || !bitmap || gesture?.id !== event.pointerId) return
              if (gesture.kind === "draw")
                setGesture({ ...gesture, mark: drawnTo(gesture.mark, gesture.from, point, event.shiftKey, bitmap) })
              else if (gesture.kind === "drag") setGesture({ ...gesture, to: point, constrained: event.shiftKey })
              else if (gesture.kind === "erase") {
                const drawing = context()
                const touched = drawing
                  ? marksAlong(list, gesture.last, point, reach(event.pointerType === "touch"), bitmap, measureWith(drawing))
                  : []
                const erased = [...gesture.erased, ...touched.filter((index) => !gesture.erased.includes(index))]
                setGesture({ ...gesture, last: point, erased })
              } else {
                setGesture({ ...gesture, to: point })
                setSelected(boxed(gesture, point, bitmap))
              }
            }}
            onPointerUp={(event) => {
              const point = pointAt(event)
              if (!bitmap || gesture?.id !== event.pointerId) return
              setGesture(null)
              if (gesture.kind === "draw") {
                const mark = point ? drawnTo(gesture.mark, gesture.from, point, event.shiftKey, bitmap) : gesture.mark
                if (drawn(mark)) add(mark)
              } else if (gesture.kind === "drag") {
                const to = point ?? gesture.to
                const next = dragged(list, { ...gesture, to, constrained: event.shiftKey }, bitmap)
                const moved = to.x !== gesture.from.x || to.y !== gesture.from.y
                if (moved && drawn(next[gesture.grab.index])) change(next)
                else if (!moved && gesture.deselect) setSelected(selected.filter((index) => index !== gesture.grab.index))
              } else if (gesture.kind === "erase") change(removeMarks(list, gesture.erased))
              else if (point) setSelected(boxed(gesture, point, bitmap))
            }}
            onPointerCancel={() => setGesture(null)}
            onDoubleClick={(event) => {
              const point = pointAt(event)
              const label = point && tool === "select" ? labelAt(list, point, false) : null
              if (label !== null) editLabel(list, label)
            }}
            onContextMenu={(event) => event.preventDefault()}
          />
        )}
        {typing && (
          <input
            autoFocus
            className="annotate-label"
            style={inStage(typing.at)}
            aria-label="Label text"
            placeholder="Type a label and press Enter"
            maxLength={MAX_LABEL_CHARS}
            value={typing.text}
            onFocus={(event) => event.currentTarget.select()}
            onChange={(event) => setTyping({ ...typing, text: event.target.value })}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                event.preventDefault()
                change(typed())
                setTyping(null)
              } else if (event.key === "Escape") {
                event.preventDefault()
                event.stopPropagation()
                setTyping(null)
              }
            }}
          />
        )}
        {view && shownScale && stageSize && bitmap && (
          <div role="group" aria-label="Zoom" className="annotate-zoom">
            <ActionButton action="zoom-out" run={view.zoom > 1 ? () => run("zoom-out") : undefined}>
              <ZoomOutIcon />
            </ActionButton>
            <Button
              variant="ghost"
              className="annotate-zoom-level"
              aria-label={`Zoom to fit (now ${Math.round(shownScale * 100)}%)`}
              title={keyTitle("zoom-fit", MAC)}
              onClick={() => run("zoom-fit")}
            >
              {Math.round(shownScale * 100)}%
            </Button>
            <ActionButton
              action="zoom-in"
              run={view.zoom < maxZoom(stageSize, bitmap) ? () => run("zoom-in") : undefined}
            >
              <ZoomInIcon />
            </ActionButton>
          </div>
        )}
      </div>
      <EditorHelp open={help} onOpenChange={setHelp} />
    </>
  )
}
