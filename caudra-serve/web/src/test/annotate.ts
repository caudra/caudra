import { act } from "react"

/** Where the annotation editor's canvas shows in the window, so every point a test presses lands on
 * the image. */
const SHOWN = new DOMRect(0, 0, 100, 100)

/** Whether the annotation editor is open. */
export const editorOpen = () => document.querySelector("[data-testid=annotate-canvas]") !== null

/** Drags the open annotation editor's tool from `from` to `to`, in the window's pixels. */
export function dragOnEditor(from: [number, number], to: [number, number]) {
  const canvas = document.querySelector<HTMLCanvasElement>("[data-testid=annotate-canvas]")!
  canvas.getBoundingClientRect = () => SHOWN
  canvas.setPointerCapture = () => {}
  for (const [type, [clientX, clientY]] of [
    ["pointerdown", from],
    ["pointermove", to],
    ["pointerup", to],
  ] as const)
    act(() => void canvas.dispatchEvent(new PointerEvent(type, { pointerId: 1, button: 0, clientX, clientY, bubbles: true })))
}
