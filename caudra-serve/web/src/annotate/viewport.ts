import type { Box, Point, Size } from "@/annotate/marks"

/** The most a zoom multiplies the fitted image by, unless 100% needs more. */
export const MAX_ZOOM = 8
/** How much one zoom step, by key or button, scales by. */
export const ZOOM_STEP = 1.25
/** The share of the stage a zoom to the selection leaves around it. */
const SELECTION_MARGIN = 0.1

/** How the image sits in the stage: `zoom` times the fitted scale, offset by `x` and `y` stage
 * pixels from the stage's top left. */
export type View = { zoom: number; x: number; y: number }

const within = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value))

/** The scale that shows the whole image, never above one image pixel per CSS pixel, so a small
 * image stays at its own size. */
export function fitScale(stage: Size, image: Size): number {
  return Math.min(1, stage.width / image.width, stage.height / image.height)
}

/** CSS pixels per image pixel at `view`. */
export function viewScale(view: View, stage: Size, image: Size): number {
  return fitScale(stage, image) * view.zoom
}

export function maxZoom(stage: Size, image: Size) {
  return Math.max(MAX_ZOOM, 1 / fitScale(stage, image))
}

/** `view` within the zoom limits, centred on any axis where the image is smaller than the stage,
 * and covering the stage on the others. */
export function clampView(view: View, stage: Size, image: Size): View {
  const zoom = within(view.zoom, 1, maxZoom(stage, image))
  const scale = fitScale(stage, image) * zoom
  const place = (offset: number, shown: number, room: number) =>
    shown <= room ? (room - shown) / 2 : within(offset, room - shown, 0)
  return { zoom, x: place(view.x, image.width * scale, stage.width), y: place(view.y, image.height * scale, stage.height) }
}

export function fitView(stage: Size, image: Size): View {
  return clampView({ zoom: 1, x: 0, y: 0 }, stage, image)
}

/** `view` zoomed by `factor`, keeping the image point under `anchor`, a stage point, where it is. */
export function zoomAt(view: View, factor: number, anchor: Point, stage: Size, image: Size): View {
  const zoom = within(view.zoom * factor, 1, maxZoom(stage, image))
  const ratio = zoom / view.zoom
  return clampView(
    { zoom, x: anchor.x - (anchor.x - view.x) * ratio, y: anchor.y - (anchor.y - view.y) * ratio },
    stage,
    image
  )
}

/** `view` at `scale` CSS pixels per image pixel, around the stage's centre. */
export function zoomToScale(view: View, scale: number, stage: Size, image: Size): View {
  const factor = scale / viewScale(view, stage, image)
  return zoomAt(view, factor, { x: stage.width / 2, y: stage.height / 2 }, stage, image)
}

export function panBy(view: View, dx: number, dy: number, stage: Size, image: Size): View {
  return clampView({ ...view, x: view.x + dx, y: view.y + dy }, stage, image)
}

/** The view that shows `box`, in image pixels, as large as fits with a margin. */
export function viewOf(box: Box, stage: Size, image: Size): View {
  const room = 1 - SELECTION_MARGIN * 2
  const scale = Math.min((stage.width * room) / Math.max(1, box.width), (stage.height * room) / Math.max(1, box.height))
  const zoom = within(scale / fitScale(stage, image), 1, maxZoom(stage, image))
  const shown = fitScale(stage, image) * zoom
  return clampView(
    {
      zoom,
      x: stage.width / 2 - (box.x + box.width / 2) * shown,
      y: stage.height / 2 - (box.y + box.height / 2) * shown
    },
    stage,
    image
  )
}
