import { useEffect, useRef, useState } from "react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { Dialog, DialogContent } from "@/components/ui/dialog"
import { EditorHelp } from "./help"
import { canRedo, canUndo, commit, redo, startHistory, undo } from "./history"
import { MAC, editorAction, pickedColor, type EditorAction } from "./keys"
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
  marksInBox,
  moveMarks,
  nextMarker,
  removeMarks,
  spanned,
  straight,
  type Grab,
  type Mark,
  type MarkStyle,
  type Point,
  type Size
} from "./marks"
import { drawMarks, drawSelection, drawSelectionBox, measureWith, pictureBlob, type Picture } from "./render"
import { SIZES, TOOL_ACTIONS, Toolbar, type EditorTool } from "./toolbar"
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
/** Where keys belong to something other than the editor: text fields and the Size menu. */
const OWN_KEYS = 'input, textarea, [role="menu"]'

/** What a press that is still down is doing: drawing a mark, dragging marks or a handle, or
 * spanning a selection box that adds to the marks `kept` selected. A Shift+press on a selected mark
 * that never moves takes it out of the selection (`deselect`). */
type Gesture = { id: number; from: Point } & (
  | { kind: "draw"; mark: Mark }
  | { kind: "drag"; grab: Grab; indices: number[]; to: Point; constrained: boolean; deselect: boolean }
  | { kind: "box"; kept: number[]; to: Point }
)
type Drag = Extract<Gesture, { kind: "drag" }>
type SelectionBox = Extract<Gesture, { kind: "box" }>
type Typing = { at: Point; left: number; top: number; text: string }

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
  confirmLabel: string
  onConfirm: (list: Mark[]) => void
  onCancel: () => void
}

/** Draws marks over `image`. It only edits the list: the caller renders and keeps the result. */
export default function AnnotateEditor({ title, image, initial, confirmLabel, onConfirm, onCancel }: EditorProps) {
  const [tool, setTool] = useState<EditorTool>("arrow")
  const [style, setStyle] = useState<MarkStyle>({ color: "red", size: "medium" })
  const [changes, setChanges] = useState(() => startHistory(initial))
  const [selected, setSelected] = useState<number[]>([])
  const [gesture, setGesture] = useState<Gesture | null>(null)
  const [typing, setTyping] = useState<Typing | null>(null)
  const [picking, setPicking] = useState(false)
  const [help, setHelp] = useState(false)
  const [bitmap, setBitmap] = useState<ImageBitmap | null>(null)
  const [failed, setFailed] = useState(false)
  const canvas = useRef<HTMLCanvasElement>(null)
  const stage = useRef<HTMLDivElement>(null)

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

  const list = changes.list
  const shown =
    gesture?.kind === "draw" ? [...list, gesture.mark] : gesture?.kind === "drag" && bitmap ? dragged(list, gesture, bitmap) : list
  /** Image pixels per screen pixel, as the canvas is shown now. */
  const scale = () => {
    const width = canvas.current?.getBoundingClientRect().width
    return bitmap && width ? bitmap.width / width : 1
  }
  const context = () => canvas.current?.getContext("2d") ?? null

  useEffect(() => {
    const drawing = context()
    if (!bitmap || !drawing) return
    const handle = HANDLE_RADIUS_PX * scale()
    drawing.clearRect(0, 0, bitmap.width, bitmap.height)
    drawing.drawImage(bitmap, 0, 0)
    drawMarks(drawing, shown, bitmap)
    drawSelection(drawing, selected.map((index) => shown[index]), bitmap, handle)
    if (gesture?.kind === "box") drawSelectionBox(drawing, spanned(gesture.from, gesture.to), handle)
  }, [bitmap, list, gesture, selected])

  const change = (next: Mark[]) => setChanges(commit(changes, next))
  const withTyped = () =>
    typing?.text.trim() && list.length < MAX_MARKS
      ? [...list, { kind: "text", ...style, at: typing.at, text: typing.text.trim() } satisfies Mark]
      : list
  const add = (mark: Mark) => {
    if (list.length >= MAX_MARKS) toast.error(TOO_MANY_MARKS)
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
    if (list.length + selected.length > MAX_MARKS) return toast.error(TOO_MANY_MARKS)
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
  const pointAt = (event: React.PointerEvent): Point | null => {
    const rect = canvas.current?.getBoundingClientRect()
    if (!bitmap || !rect?.width || !rect.height) return null
    const along = (offset: number, shown: number, pixels: number) =>
      Math.min(pixels, Math.max(0, (offset * pixels) / shown))
    return {
      x: along(event.clientX - rect.left, rect.width, bitmap.width),
      y: along(event.clientY - rect.top, rect.height, bitmap.height)
    }
  }
  const run = (action: EditorAction, key: string) => {
    const choice = TOOL_ACTIONS[action]
    if (choice) return choose(choice)
    switch (action) {
      case "pick-color":
        return setPicking(true)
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
      case "clear":
        return clear()
      case "nudge":
      case "nudge-far":
        return nudge(key, action === "nudge-far")
      case "help":
        return setHelp(true)
    }
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onCancel()
      }}
    >
      <DialogContent
        className="annotate-dialog"
        showCloseButton={false}
        aria-describedby={undefined}
        onOpenAutoFocus={(event) => {
          event.preventDefault()
          canvas.current?.focus()
        }}
        onPointerDownCapture={() => setPicking(false)}
        onEscapeKeyDown={(event) => {
          if (!picking && !typing && !selected.length) return
          event.preventDefault()
          if (picking) setPicking(false)
          else if (typing) setTyping(null)
          else setSelected([])
        }}
        onKeyDown={(event) => {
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
          const action = editorAction(event.nativeEvent, MAC)
          if (!action) return
          event.preventDefault()
          run(action, event.key)
        }}
      >
        <Toolbar
          title={title}
          tool={tool}
          onTool={choose}
          style={style}
          onStyle={restyle}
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
          <Button className="annotate-text-button" onClick={() => onConfirm(withTyped())}>
            {confirmLabel}
          </Button>
        </Toolbar>
        <div ref={stage} className="annotate-stage">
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
                if (tool === "select") {
                  const reach = (event.pointerType === "touch" ? TOUCH_REACH_PX : MOUSE_REACH_PX) * scale()
                  const single = selected.length === 1 ? selected[0] : null
                  const grab = grabAt(list, single, point, reach, bitmap, measureWith(drawing))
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
                  setStyle({ color: list[grab.index].color, size: list[grab.index].size })
                  setGesture({ kind: "drag", id, from: point, to: point, grab, indices: picked, constrained: false, deselect })
                } else if (tool === "text") {
                  const box = stage.current?.getBoundingClientRect()
                  change(withTyped())
                  setTyping({
                    at: point,
                    left: event.clientX - (box?.left ?? 0),
                    top: event.clientY - (box?.top ?? 0),
                    text: ""
                  })
                } else if (tool === "marker") add({ kind: "marker", ...style, at: point, n: nextMarker(list) })
                else if (list.length >= MAX_MARKS) toast.error(TOO_MANY_MARKS)
                else {
                  event.currentTarget.setPointerCapture(id)
                  setGesture({ kind: "draw", id, from: point, mark: beginMark(tool, style, point) })
                }
              }}
              onPointerMove={(event) => {
                const point = pointAt(event)
                if (!point || !bitmap || gesture?.id !== event.pointerId) return
                if (gesture.kind === "draw")
                  setGesture({ ...gesture, mark: drawnTo(gesture.mark, gesture.from, point, event.shiftKey, bitmap) })
                else if (gesture.kind === "drag") setGesture({ ...gesture, to: point, constrained: event.shiftKey })
                else {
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
                } else if (point) setSelected(boxed(gesture, point, bitmap))
              }}
              onPointerCancel={() => setGesture(null)}
              onContextMenu={(event) => event.preventDefault()}
            />
          )}
          {typing && (
            <input
              autoFocus
              className="annotate-label"
              style={{ left: typing.left, top: typing.top }}
              aria-label="Label text"
              placeholder="Type a label and press Enter"
              maxLength={MAX_LABEL_CHARS}
              value={typing.text}
              onChange={(event) => setTyping({ ...typing, text: event.target.value })}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault()
                  change(withTyped())
                  setTyping(null)
                } else if (event.key === "Escape") {
                  event.preventDefault()
                  event.stopPropagation()
                  setTyping(null)
                }
              }}
            />
          )}
        </div>
        <EditorHelp open={help} onOpenChange={setHelp} />
      </DialogContent>
    </Dialog>
  )
}
