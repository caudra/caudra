import { useEffect, useRef, useState, type ComponentType } from "react"
import { HashIcon, MoveUpRightIcon, PencilIcon, SquareIcon, Trash2Icon, TypeIcon, Undo2Icon } from "lucide-react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog"
import {
  MARK_COLORS,
  MAX_LABEL_CHARS,
  MAX_MARKS,
  beginMark,
  drawn,
  extendMark,
  nextMarker,
  type Mark,
  type MarkColor,
  type Point,
  type Tool
} from "./marks"
import { drawMarks, pictureBlob, type Picture } from "./render"
import "./annotate.css"

export const IMAGE_UNREADABLE = "Could not open this image to draw on it."
export const TOO_MANY_MARKS = `An image takes at most ${MAX_MARKS} marks. Undo one first.`
const TOOLS: { tool: Tool; label: string; Icon: ComponentType }[] = [
  { tool: "arrow", label: "Arrow", Icon: MoveUpRightIcon },
  { tool: "rect", label: "Rectangle", Icon: SquareIcon },
  { tool: "pen", label: "Pen", Icon: PencilIcon },
  { tool: "text", label: "Label", Icon: TypeIcon },
  { tool: "marker", label: "Numbered marker", Icon: HashIcon }
]
const COLORS = Object.keys(MARK_COLORS) as MarkColor[]

type Drawing = { id: number; from: Point; mark: Mark }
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
  const [tool, setTool] = useState<Tool>("arrow")
  const [color, setColor] = useState<MarkColor>("red")
  const [list, setList] = useState(initial)
  const [drawing, setDrawing] = useState<Drawing | null>(null)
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

  useEffect(() => {
    const context = canvas.current?.getContext("2d")
    if (!bitmap || !context) return
    context.clearRect(0, 0, bitmap.width, bitmap.height)
    context.drawImage(bitmap, 0, 0)
    drawMarks(context, drawing ? [...list, drawing.mark] : list, bitmap)
  }, [bitmap, list, drawing])

  const withTyped = () =>
    typing?.text.trim() && list.length < MAX_MARKS
      ? [...list, { kind: "text", color, at: typing.at, text: typing.text.trim() } satisfies Mark]
      : list
  const add = (mark: Mark) => {
    if (list.length >= MAX_MARKS) toast.error(TOO_MANY_MARKS)
    else setList([...list, mark])
  }
  const undo = () => {
    if (typing) setTyping(null)
    else setList(list.slice(0, -1))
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
          if (!typing) return
          event.preventDefault()
          setTyping(null)
        }}
        onKeyDown={(event) => {
          if (typing || event.shiftKey || !(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== "z")
            return
          event.preventDefault()
          undo()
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
                onClick={() => setTool(choice)}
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
                aria-pressed={color === choice}
                title={MARK_COLORS[choice].label}
                onClick={() => setColor(choice)}
              >
                <span className="annotate-swatch" style={{ background: MARK_COLORS[choice].fill }} />
              </Button>
            ))}
          </div>
          <Button
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label="Undo"
            title="Undo"
            disabled={!list.length && !typing}
            onClick={undo}
          >
            <Undo2Icon />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label="Clear marks"
            title="Clear marks"
            disabled={!list.length && !typing}
            onClick={() => {
              setList([])
              setTyping(null)
            }}
          >
            <Trash2Icon />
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
              role="img"
              aria-label={`${title}. Drag or click to draw.`}
              onPointerDown={(event) => {
                if (event.button !== 0 || drawing) return
                const point = pointAt(event)
                if (!point) return
                event.preventDefault()
                if (tool === "text") {
                  const box = stage.current?.getBoundingClientRect()
                  setList(withTyped())
                  setTyping({
                    at: point,
                    left: event.clientX - (box?.left ?? 0),
                    top: event.clientY - (box?.top ?? 0),
                    text: ""
                  })
                } else if (tool === "marker") add({ kind: "marker", color, at: point, n: nextMarker(list) })
                else if (list.length >= MAX_MARKS) toast.error(TOO_MANY_MARKS)
                else {
                  event.currentTarget.setPointerCapture(event.pointerId)
                  setDrawing({ id: event.pointerId, from: point, mark: beginMark(tool, color, point) })
                }
              }}
              onPointerMove={(event) => {
                const point = drawing?.id === event.pointerId && pointAt(event)
                if (drawing && point) setDrawing({ ...drawing, mark: extendMark(drawing.mark, drawing.from, point) })
              }}
              onPointerUp={(event) => {
                if (drawing?.id !== event.pointerId) return
                const point = pointAt(event)
                const mark = point ? extendMark(drawing.mark, drawing.from, point) : drawing.mark
                setDrawing(null)
                if (drawn(mark)) add(mark)
              }}
              onPointerCancel={() => setDrawing(null)}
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
                  setList(withTyped())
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
