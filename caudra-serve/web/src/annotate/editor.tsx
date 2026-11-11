import { useEffect, useRef, useState, type ComponentType } from "react"
import {
  EraserIcon,
  HashIcon,
  MousePointer2Icon,
  MoveUpRightIcon,
  PencilIcon,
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
  nextMarker,
  removeMark,
  type Grab,
  type Mark,
  type MarkColor,
  type MarkSizeName,
  type MarkStyle,
  type Point,
  type Tool
} from "./marks"
import { drawMarks, drawSelection, measureWith, pictureBlob, type Picture } from "./render"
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

type Drawing = { id: number; from: Point; mark: Mark }
type Dragging = { id: number; grab: Grab; from: Point; mark: Mark }
type Typing = { at: Point; left: number; top: number; text: string }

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
  const [list, setList] = useState(initial)
  const [past, setPast] = useState<Mark[][]>([])
  const [selected, setSelected] = useState<number | null>(null)
  const [drawing, setDrawing] = useState<Drawing | null>(null)
  const [dragging, setDragging] = useState<Dragging | null>(null)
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

  const shown = dragging
    ? list.with(dragging.grab.index, dragging.mark)
    : drawing
      ? [...list, drawing.mark]
      : list
  const selectedMark = selected === null ? undefined : shown[selected]
  /** Image pixels per screen pixel, as the canvas is shown now. */
  const scale = () => {
    const width = canvas.current?.getBoundingClientRect().width
    return bitmap && width ? bitmap.width / width : 1
  }

  useEffect(() => {
    const context = canvas.current?.getContext("2d")
    if (!bitmap || !context) return
    context.clearRect(0, 0, bitmap.width, bitmap.height)
    context.drawImage(bitmap, 0, 0)
    drawMarks(context, shown, bitmap)
    if (selectedMark) drawSelection(context, selectedMark, bitmap, HANDLE_RADIUS_PX * scale())
  }, [bitmap, list, drawing, dragging, selected])

  const commit = (next: Mark[]) => {
    if (next === list) return
    setPast([...past, list])
    setList(next)
  }
  const withTyped = () =>
    typing?.text.trim() && list.length < MAX_MARKS
      ? [...list, { kind: "text", ...style, at: typing.at, text: typing.text.trim() } satisfies Mark]
      : list
  const add = (mark: Mark) => {
    if (list.length >= MAX_MARKS) toast.error(TOO_MANY_MARKS)
    else commit([...list, mark])
  }
  const undo = () => {
    if (typing) return setTyping(null)
    setList(past.at(-1) ?? list.slice(0, -1))
    setPast(past.slice(0, -1))
    setSelected(null)
  }
  const remove = () => {
    if (selected === null) return
    commit(removeMark(list, selected))
    setSelected(null)
  }
  /** Sets the style of new marks, and of the selected mark. */
  const restyle = (change: Partial<MarkStyle>) => {
    setStyle({ ...style, ...change })
    if (selected === null) return
    const mark = list[selected]
    const next = { ...mark, ...change }
    if (next.color !== mark.color || next.size !== mark.size) commit(list.with(selected, next))
  }
  const choose = (choice: EditorTool) => {
    setTool(choice)
    if (choice !== "select") setSelected(null)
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
          if (!typing && selected === null) return
          event.preventDefault()
          setTyping(null)
          setSelected(null)
        }}
        onKeyDown={(event) => {
          if (typing) return
          if ((event.key === "Delete" || event.key === "Backspace") && selected !== null) {
            event.preventDefault()
            remove()
          } else if (!event.shiftKey && (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "z") {
            event.preventDefault()
            undo()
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
            disabled={!list.length && !past.length && !typing}
            onClick={undo}
          >
            <Undo2Icon />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label="Delete mark"
            title="Delete mark"
            disabled={selected === null}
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
              if (list.length) commit([])
              setTyping(null)
              setSelected(null)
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
                if (event.button !== 0 || drawing || dragging) return
                const point = pointAt(event)
                if (!point || !bitmap) return
                event.preventDefault()
                if (tool === "select") {
                  const context = canvas.current?.getContext("2d")
                  const reach = (event.pointerType === "touch" ? TOUCH_REACH_PX : MOUSE_REACH_PX) * scale()
                  const grab = context && grabAt(list, selected, point, reach, bitmap, measureWith(context))
                  setSelected(grab ? grab.index : null)
                  if (!grab) return
                  setStyle({ color: list[grab.index].color, size: list[grab.index].size })
                  event.currentTarget.setPointerCapture(event.pointerId)
                  setDragging({ id: event.pointerId, grab, from: point, mark: list[grab.index] })
                } else if (tool === "text") {
                  const box = stage.current?.getBoundingClientRect()
                  commit(withTyped())
                  setTyping({
                    at: point,
                    left: event.clientX - (box?.left ?? 0),
                    top: event.clientY - (box?.top ?? 0),
                    text: ""
                  })
                } else if (tool === "marker") add({ kind: "marker", ...style, at: point, n: nextMarker(list) })
                else if (list.length >= MAX_MARKS) toast.error(TOO_MANY_MARKS)
                else {
                  event.currentTarget.setPointerCapture(event.pointerId)
                  setDrawing({ id: event.pointerId, from: point, mark: beginMark(tool, style, point) })
                }
              }}
              onPointerMove={(event) => {
                const point = pointAt(event)
                if (!point || !bitmap) return
                if (drawing?.id === event.pointerId)
                  setDrawing({ ...drawing, mark: extendMark(drawing.mark, drawing.from, point) })
                else if (dragging?.id === event.pointerId) {
                  const { grab, from } = dragging
                  setDragging({ ...dragging, mark: dragMark(list[grab.index], grab.handle, from, point, bitmap) })
                }
              }}
              onPointerUp={(event) => {
                const point = pointAt(event)
                if (drawing?.id === event.pointerId) {
                  const mark = point ? extendMark(drawing.mark, drawing.from, point) : drawing.mark
                  setDrawing(null)
                  if (drawn(mark)) add(mark)
                } else if (dragging?.id === event.pointerId && bitmap) {
                  const { grab, from } = dragging
                  const mark = point ? dragMark(list[grab.index], grab.handle, from, point, bitmap) : dragging.mark
                  setDragging(null)
                  if (point && (point.x !== from.x || point.y !== from.y) && drawn(mark))
                    commit(list.with(grab.index, mark))
                }
              }}
              onPointerCancel={() => {
                setDrawing(null)
                setDragging(null)
              }}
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
                  commit(withTyped())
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
