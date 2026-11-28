import { MAX_IMAGE_BYTES, type ImageAttachment } from "@/composer/draft"
import { fromBase64 } from "@/lib/base64"
import {
  LABEL_PADDING_FONTS,
  MARK_COLORS,
  arrowHead,
  handles,
  labelBox,
  markSize,
  outline,
  type Box,
  type Mark,
  type Measure,
  type Size
} from "@/annotate/marks"

export const MARKS_FAILED = "Could not draw the marks on the image. Try again."
export const MARKED_IMAGE_TOO_LARGE =
  "The image with its marks is too large even as a JPEG. Use a smaller image."
const PNG = "image/png"
const JPEG = "image/jpeg"
const JPEG_QUALITY = 0.8
const HALO = "rgba(0, 0, 0, 0.45)"
/** A marker's digits, in units of its radius. */
const MARKER_DIGIT_RADII = 1.2
const FONT_FAMILY = "system-ui, sans-serif"
const SELECTION_COLOR = "#ffffff"
const SELECTION_EDGE = "#111111"
const SELECTION_FILL = "rgba(255, 255, 255, 0.15)"
/** The selection outline's width and dash, in units of a handle's radius. */
const SELECTION_LINE_RADII = 0.3
const SELECTION_DASH_RADII = 1
const ERASED_ALPHA = 0.3
/** How strongly a highlighted box tints what it covers. */
const HIGHLIGHT_ALPHA = 0.25

/** An image as the composer holds it: base64 data and its type. */
export type Picture = { mimeType: string; data: string }

export function pictureBlob({ mimeType, data }: Picture): Blob {
  return new Blob([fromBase64(data)], { type: mimeType })
}

const labelFont = (font: number) => `600 ${font}px ${FONT_FAMILY}`

export function measureWith(context: CanvasRenderingContext2D): Measure {
  return (text, font) => {
    context.font = labelFont(font)
    return context.measureText(text).width
  }
}

function dashed(context: CanvasRenderingContext2D, handle: number) {
  context.lineWidth = handle * SELECTION_LINE_RADII
  context.strokeStyle = SELECTION_COLOR
  context.shadowColor = HALO
  context.shadowBlur = handle
  context.setLineDash([handle * SELECTION_DASH_RADII, handle * SELECTION_DASH_RADII])
}

/** Outlines each selected mark. A mark selected alone also shows its handles, each `handle` image
 * pixels in radius. */
export function drawSelection(context: CanvasRenderingContext2D, marks: Mark[], image: Size, handle: number) {
  const measure = measureWith(context)
  context.save()
  dashed(context, handle)
  for (const mark of marks) {
    const box = outline(mark, image, measure)
    const pad = markSize(image, mark.size).stroke
    context.strokeRect(box.x - pad, box.y - pad, box.width + pad * 2, box.height + pad * 2)
  }
  context.setLineDash([])
  context.fillStyle = SELECTION_COLOR
  context.strokeStyle = SELECTION_EDGE
  for (const { at } of marks.length === 1 ? handles(marks[0]) : []) {
    context.beginPath()
    context.arc(at.x, at.y, handle, 0, Math.PI * 2)
    context.fill()
    context.stroke()
  }
  context.restore()
}

/** The box a drag across empty space draws to select the marks inside it. */
export function drawSelectionBox(context: CanvasRenderingContext2D, box: Box, handle: number) {
  context.save()
  context.fillStyle = SELECTION_FILL
  context.fillRect(box.x, box.y, box.width, box.height)
  dashed(context, handle)
  context.strokeRect(box.x, box.y, box.width, box.height)
  context.restore()
}

/** Draws `list` over `image`, in its pixels. The editor, the image tab and the exported image share
 * it. The marks at `faded` show faintly. */
export function drawMarks(context: CanvasRenderingContext2D, list: Mark[], image: Size, faded: number[] = []) {
  context.save()
  context.lineCap = "round"
  context.lineJoin = "round"
  context.shadowColor = HALO
  for (const [index, mark] of list.entries()) {
    const { stroke, head, marker, font } = markSize(image, mark.size)
    const { fill, ink } = MARK_COLORS[mark.color]
    context.globalAlpha = faded.includes(index) ? ERASED_ALPHA : 1
    context.lineWidth = stroke
    context.shadowBlur = stroke
    context.strokeStyle = fill
    context.fillStyle = fill
    switch (mark.kind) {
      case "arrow": {
        const [left, right] = arrowHead(mark.from, mark.to, head)
        context.beginPath()
        context.moveTo(mark.from.x, mark.from.y)
        context.lineTo((left.x + right.x) / 2, (left.y + right.y) / 2)
        context.stroke()
        context.beginPath()
        context.moveTo(mark.to.x, mark.to.y)
        context.lineTo(left.x, left.y)
        context.lineTo(right.x, right.y)
        context.closePath()
        context.fill()
        break
      }
      case "rect":
        if (mark.fill) {
          context.save()
          context.globalAlpha *= HIGHLIGHT_ALPHA
          context.shadowColor = "transparent"
          context.fillRect(mark.x, mark.y, mark.width, mark.height)
          context.restore()
        }
        context.strokeRect(mark.x, mark.y, mark.width, mark.height)
        break
      case "pen": {
        const [first, ...rest] = mark.points
        context.beginPath()
        context.moveTo(first.x, first.y)
        for (const point of rest.length ? rest : [first]) context.lineTo(point.x, point.y)
        context.stroke()
        break
      }
      case "text": {
        const padding = font * LABEL_PADDING_FONTS
        const box = labelBox(mark.at, mark.text, font, measureWith(context))
        context.textBaseline = "top"
        context.fillRect(box.x, box.y, box.width, box.height)
        context.shadowColor = "transparent"
        context.fillStyle = ink
        context.fillText(mark.text, mark.at.x + padding, mark.at.y + padding)
        context.shadowColor = HALO
        break
      }
      case "marker":
        context.beginPath()
        context.arc(mark.at.x, mark.at.y, marker, 0, Math.PI * 2)
        context.fill()
        context.shadowColor = "transparent"
        context.fillStyle = ink
        context.font = `700 ${marker * MARKER_DIGIT_RADII}px ${FONT_FAMILY}`
        context.textAlign = "center"
        context.textBaseline = "middle"
        context.fillText(String(mark.n), mark.at.x, mark.at.y)
        context.textAlign = "start"
        context.shadowColor = HALO
        break
    }
  }
  context.restore()
}

function canvasBlob(canvas: HTMLCanvasElement, type: string, quality?: number) {
  return new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, type, quality))
}

function blobBase64(blob: Blob) {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result).split(",")[1])
    reader.onerror = () => reject(new Error(MARKS_FAILED))
    reader.readAsDataURL(blob)
  })
}

/** What `canvas` shows, as a PNG, or a JPEG when the PNG is over `maxBytes`. */
export async function canvasPicture(canvas: HTMLCanvasElement, maxBytes: number) {
  for (const [type, quality] of [[PNG], [JPEG, JPEG_QUALITY]] as const) {
    const blob = await canvasBlob(canvas, type, quality)
    if (!blob) throw new Error(MARKS_FAILED)
    if (blob.size <= maxBytes)
      return { mimeType: type, data: await blobBase64(blob), size: blob.size, width: canvas.width, height: canvas.height }
  }
  throw new Error(MARKED_IMAGE_TOO_LARGE)
}

/** `original` with `list` drawn in, as a PNG, or a JPEG when the PNG is over `maxBytes`. */
async function renderMarked(original: Picture, list: Mark[], maxBytes: number) {
  const bitmap = await Promise.resolve()
    .then(() => createImageBitmap(pictureBlob(original)))
    .catch(() => null)
  const canvas = document.createElement("canvas")
  const context = canvas.getContext("2d")
  if (bitmap && context) {
    canvas.width = bitmap.width
    canvas.height = bitmap.height
    context.drawImage(bitmap, 0, 0)
  }
  bitmap?.close()
  if (!bitmap || !context) throw new Error(MARKS_FAILED)
  drawMarks(context, list, canvas)
  return canvasPicture(canvas, maxBytes)
}

/** `image` with `list` drawn on its original. With no marks it is the original again. */
export async function withMarks(image: ImageAttachment, list: Mark[]): Promise<ImageAttachment> {
  const { marks, ...rest } = image
  const original = marks?.original ?? { mimeType: image.mimeType, data: image.data, size: image.size }
  if (!list.length) return { ...rest, ...original }
  const { width, height, ...marked } = await renderMarked(original, list, MAX_IMAGE_BYTES)
  return { ...rest, ...marked, marks: { original, list, width, height } }
}
