import { useEffect, useRef, useState, type ComponentType } from "react"
import {
  EraserIcon,
  HashIcon,
  MousePointer2Icon,
  MoveUpRightIcon,
  PencilIcon,
  Redo2Icon,
  SquareIcon,
  Trash2Icon,
  TypeIcon,
  Undo2Icon
} from "lucide-react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger
} from "@/components/ui/dropdown-menu"
import {
  MARK_COLORS,
  MARK_SIZES,
  MAX_LABEL_CHARS,
  MAX_MARKS,
  beginMark,
  dragMark,
  drawn,
  extendMark,
  grabAt,
  marksInBox,
  moveMarks,
  nextMarker,
  removeMarks,
  spanned,
  type Grab,
  type Mark,
  type MarkColor,
  type MarkSizeName,
  type MarkStyle,
  type Point,
  type Size,
  type Tool
} from "./marks"
import { canRedo, canUndo, commit, redo, startHistory, undo } from "./history"
import { drawMarks, drawSelection, drawSelectionBox, measureWith, pictureBlob, type Picture } from "./render"
import "./annotate.css"

export const IMAGE_UNREADABLE = "Could not open this image to draw on it."
export const TOO_MANY_MARKS = `An image takes at most ${MAX_MARKS} marks. Undo one first.`
/** How far from a mark, in screen pixels, a press still selects it. */
const MOUSE_REACH_PX = 8
const TOUCH_REACH_PX = 22
const HANDLE_RADIUS_PX = 7
type EditorTool = Tool | "select"
const TOOLS: { tool: EditorTool; label: string; Icon: ComponentType }[] = [
  { tool: "select", label: "Select", Icon: MousePointer2Icon },
  { tool: "arrow", label: "Arrow", Icon: MoveUpRightIcon },
  { tool: "rect", label: "Rectangle", Icon: SquareIcon },
  { tool: "pen", label: "Pen", Icon: PencilIcon },
  { tool: "text", label: "Label", Icon: TypeIcon },
  { tool: "marker", label: "Numbered marker", Icon: HashIcon }
]
const COLORS = Object.keys(MARK_COLORS) as MarkColor[]
const SIZES = Object.keys(MARK_SIZES) as MarkSizeName[]
/** The thickness of a size's sample line at medium. */
const SIZE_SAMPLE_PX = 3

function SizeSample({ size }: { size: MarkSizeName }) {
  return <span className="annotate-size-sample" style={{ height: SIZE_SAMPLE_PX * MARK_SIZES[size].scale }} />
}

/** What a press that is still down is doing: drawing a mark, dragging marks or a handle, or
 * spanning a selection box that adds to the marks `kept` selected. */
type Gesture = { id: number; from: Point } & (
  | { kind: "draw"; mark: Mark }
  | { kind: "drag"; grab: Grab; indices: number[]; to: Point }
  | { kind: "box"; kept: number[]; to: Point }
)
type Drag = Extract<Gesture, { kind: "drag" }>
type SelectionBox = Extract<Gesture, { kind: "box" }>
type Typing = { at: Point; left: number; top: number; text: string }

/** `list` as `drag` leaves it: the held marks moved together, or one mark reshaped by a handle. */
function dragged(list: Mark[], { grab, indices, from, to }: Drag, image: Size): Mark[] {
  if (grab.handle === "move") return moveMarks(list, indices, to.x - from.x, to.y - from.y, image)
  return list.with(grab.index, dragMark(list[grab.index], grab.handle, from, to, image))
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
  /** Sets the style of new marks, and of the selected marks. */
  const restyle = (update: Partial<MarkStyle>) => {
    setStyle({ ...style, ...update })
    const next = list.map((mark, index) => (selected.includes(index) ? { ...mark, ...update } : mark))
    if (next.some((mark, index) => mark.color !== list[index].color || mark.size !== list[index].size)) change(next)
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
        onEscapeKeyDown={(event) => {
          if (!typing && !selected.length) return
          event.preventDefault()
          setTyping(null)
          setSelected([])
        }}
        onKeyDown={(event) => {
          if (typing) return
          const key = event.key.toLowerCase()
          const mod = event.metaKey || event.ctrlKey
          if ((event.key === "Delete" || event.key === "Backspace") && selected.length) {
            event.preventDefault()
            remove()
          } else if (mod && key === "z") {
            event.preventDefault()
            if (event.shiftKey) stepForward()
            else stepBack()
          } else if (event.ctrlKey && key === "y") {
            event.preventDefault()
            stepForward()
          }
        }}
      >
        <div className="annotate-toolbar">
          <DialogTitle className="annotate-title">{title}</DialogTitle>
          <div role="group" aria-label="Tools" className="annotate-group">
            {TOOLS.map(({ tool: choice, label, Icon }) => (
              <Button
                key={choice}
                variant="ghost"
                size="icon"
                className="annotate-button"
                aria-label={label}
                aria-pressed={tool === choice}
                title={label}
                onClick={() => choose(choice)}
              >
                <Icon />
              </Button>
            ))}
          </div>
          <div role="group" aria-label="Colors" className="annotate-group">
            {COLORS.map((choice) => (
              <Button
                key={choice}
                variant="ghost"
                size="icon"
                className="annotate-button"
                aria-label={MARK_COLORS[choice].label}
                aria-pressed={style.color === choice}
                title={MARK_COLORS[choice].label}
                onClick={() => restyle({ color: choice })}
              >
                <span className="annotate-swatch" style={{ background: MARK_COLORS[choice].fill }} />
              </Button>
            ))}
          </div>
          <DropdownMenu modal={false}>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="icon"
                className="annotate-button"
                aria-label={`Size: ${MARK_SIZES[style.size].label}`}
                title="Size"
              >
                <SizeSample size={style.size} />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent aria-label="Size">
              <DropdownMenuRadioGroup
                value={style.size}
                onValueChange={(value) => restyle({ size: value as MarkSizeName })}
              >
                {SIZES.map((choice) => (
                  <DropdownMenuRadioItem key={choice} value={choice} className="annotate-size-item">
                    <SizeSample size={choice} />
                    {MARK_SIZES[choice].label}
                  </DropdownMenuRadioItem>
                ))}
              </DropdownMenuRadioGroup>
            </DropdownMenuContent>
          </DropdownMenu>
          <Button
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label="Undo"
            title="Undo"
            disabled={!canUndo(changes) && !typing}
            onClick={stepBack}
          >
            <Undo2Icon />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label="Redo"
            title="Redo"
            disabled={!canRedo(changes)}
            onClick={stepForward}
          >
            <Redo2Icon />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label="Delete mark"
            title="Delete mark"
            disabled={!selected.length}
            onClick={remove}
          >
            <Trash2Icon />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label="Clear marks"
            title="Clear marks"
            disabled={!list.length && !typing}
            onClick={() => {
              if (list.length) change([])
              setTyping(null)
              setSelected([])
            }}
          >
            <EraserIcon />
          </Button>
          <span className="annotate-actions">
            <Button variant="ghost" className="annotate-text-button" onClick={onCancel}>
              Cancel
            </Button>
            <Button className="annotate-text-button" onClick={() => onConfirm(withTyped())}>
              {confirmLabel}
            </Button>
          </span>
        </div>
        <div ref={stage} className="annotate-stage">
          {failed ? (
            <p role="alert" className="annotate-message">
              {IMAGE_UNREADABLE}
            </p>
          ) : (
            <canvas
              ref={canvas}
              width={bitmap?.width}
              height={bitmap?.height}
              className="annotate-canvas"
              data-testid="annotate-canvas"
              data-tool={tool}
              role="img"
              aria-label={`${title}. Drag or click to draw.`}
              onPointerDown={(event) => {
                if (event.button !== 0 || gesture) return
                const point = pointAt(event)
                const drawing = context()
                if (!point || !bitmap || !drawing) return
                event.preventDefault()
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
                  if (event.shiftKey && held && grab.handle === "move")
                    return setSelected(selected.filter((index) => index !== grab.index))
                  const picked = held ? selected : event.shiftKey ? [...selected, grab.index] : [grab.index]
                  setSelected(picked)
                  setStyle({ color: list[grab.index].color, size: list[grab.index].size })
                  setGesture({ kind: "drag", id, from: point, to: point, grab, indices: picked })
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
                  setGesture({ ...gesture, mark: extendMark(gesture.mark, gesture.from, point) })
                else setGesture({ ...gesture, to: point })
                if (gesture.kind === "box") setSelected(boxed(gesture, point, bitmap))
              }}
              onPointerUp={(event) => {
                const point = pointAt(event)
                if (!bitmap || gesture?.id !== event.pointerId) return
                setGesture(null)
                if (gesture.kind === "draw") {
                  const mark = point ? extendMark(gesture.mark, gesture.from, point) : gesture.mark
                  if (drawn(mark)) add(mark)
                } else if (gesture.kind === "drag") {
                  const to = point ?? gesture.to
                  const next = dragged(list, { ...gesture, to }, bitmap)
                  if ((to.x !== gesture.from.x || to.y !== gesture.from.y) && drawn(next[gesture.grab.index])) change(next)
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
      </DialogContent>
    </Dialog>
  )
}
