import { MAX_IMAGE_BYTES, type ImageAttachment } from "@/composer/draft"
import { MARK_COLORS, arrowHead, markSize, type Mark } from "./marks"

export const MARKS_FAILED = "Could not draw the marks on the image. Try again."
export const MARKED_IMAGE_TOO_LARGE =
  "The image with its marks is too large even as a JPEG. Use a smaller image."
const PNG = "image/png"
const JPEG = "image/jpeg"
const JPEG_QUALITY = 0.8
const HALO = "rgba(0, 0, 0, 0.45)"
const LABEL_PADDING_FONTS = 0.3
/** A marker's digits, in units of its radius. */
const MARKER_DIGIT_RADII = 1.2
const FONT_FAMILY = "system-ui, sans-serif"

/** An image as the composer holds it: base64 data and its type. */
export type Picture = { mimeType: string; data: string }
type Size = { width: number; height: number }

export function pictureBlob({ mimeType, data }: Picture): Blob {
  return new Blob([Uint8Array.from(atob(data), (char) => char.charCodeAt(0))], { type: mimeType })
}

/** Draws `list` over an image of `size`, in its pixels. The editor and the exported image share it. */
export function drawMarks(context: CanvasRenderingContext2D, list: Mark[], size: Size) {
  const { stroke, head, marker, font } = markSize(size.width, size.height)
  context.save()
  context.lineCap = "round"
  context.lineJoin = "round"
  context.lineWidth = stroke
  context.shadowColor = HALO
  context.shadowBlur = stroke
  for (const mark of list) {
    const { fill, ink } = MARK_COLORS[mark.color]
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
        context.font = `600 ${font}px ${FONT_FAMILY}`
        context.textBaseline = "top"
        const width = context.measureText(mark.text).width
        context.fillRect(mark.at.x, mark.at.y, width + padding * 2, font + padding * 2)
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
  for (const [type, quality] of [[PNG], [JPEG, JPEG_QUALITY]] as const) {
    const blob = await canvasBlob(canvas, type, quality)
    if (!blob) throw new Error(MARKS_FAILED)
    if (blob.size <= maxBytes)
      return { mimeType: type, data: await blobBase64(blob), size: blob.size, width: canvas.width, height: canvas.height }
  }
  throw new Error(MARKED_IMAGE_TOO_LARGE)
}

/** `image` with `list` drawn on its original. With no marks it is the original again. */
export async function withMarks(image: ImageAttachment, list: Mark[]): Promise<ImageAttachment> {
  const { marks, ...rest } = image
  const original = marks?.original ?? { mimeType: image.mimeType, data: image.data, size: image.size }
  if (!list.length) return { ...rest, ...original }
  const { width, height, ...marked } = await renderMarked(original, list, MAX_IMAGE_BYTES)
  return { ...rest, ...marked, marks: { original, list, width, height } }
}
