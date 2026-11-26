export const LOADING_DRAWING = "Loading drawing…"
export const EMPTY_DRAWING = "This drawing is empty."
export const STORED_VERSION = "a stored version"
export const RETRY = "Retry"
export const BUSY = "Too many drawings are waiting to be drawn."
export const RESTORE_CUTS = "this Excalidraw version would leave out"
export const NO_EXPORT = "this Excalidraw version could not draw it"
export const PAINT_FAILED = "this Excalidraw version failed to draw some of its elements"
export const UNPRICED_SCALE = "this Excalidraw version would draw it larger than this build estimated"

/** Why the editor must not write a drawing back, from the reasons `openDrawing` gives. */
export function readOnlyText(reasons: readonly string[]): string {
  return `Read-only: ${reasons.join("; ")}`
}

/** Why a viewer shows a drawing's file as text, from the reason `openDrawing` refused it for. */
export function shownAsText(reason: string): string {
  return `Shown as text because ${reason}.`
}

/** Why a card or an attachment has no picture of a drawing, from the reason it was refused for. */
export function notDrawn(reason: string): string {
  return `Not drawn because ${reason}.`
}

/** What an attached picture of a drawing tells the model and the user it shows as empty boxes. */
export function pictureNote(omitted: readonly string[]): string {
  return `In this picture of the drawing, ${omitted.join("; ")}.`
}
