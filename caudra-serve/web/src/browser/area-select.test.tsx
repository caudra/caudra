import { afterEach, beforeEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { AreaSelect, MIN_AREA_SIDE } from "./area-select"

const RECT = { left: 10, top: 20, width: 640, height: 400 } as DOMRect
const VIEWPORT = { width: 1280, height: 800 }
const roots: Root[] = []

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
})

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.innerHTML = ""
})

function mount() {
  const select = mock(() => {})
  const cancel = mock(() => {})
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(<AreaSelect control={{ select, cancel }} page={() => ({ rect: RECT, viewport: VIEWPORT })} />)
  )
  const layer = container.querySelector<HTMLDivElement>("[data-testid=browser-area-select]")!
  layer.setPointerCapture = () => {}
  const pointer = (type: string, clientX: number, clientY: number) => {
    const event = new PointerEvent(type, { pointerId: 1, button: 0, clientX, clientY, bubbles: true, cancelable: true })
    act(() => {
      layer.dispatchEvent(event)
    })
    return event
  }
  const drag = (from: [number, number], to: [number, number]) => {
    pointer("pointerdown", ...from)
    pointer("pointermove", ...to)
    pointer("pointerup", ...to)
  }
  return { select, cancel, pointer, drag }
}

test("a drag selects the viewport region under it, whichever way it goes", () => {
  const view = mount()
  view.drag([210, 170], [110, 70])
  expect(view.select).toHaveBeenCalledWith({ kind: "region", x: 200, y: 100, width: 200, height: 200 })
  expect(view.cancel).not.toHaveBeenCalled()
})

test("a drag past the page edge stops at the viewport", () => {
  const view = mount()
  view.drag([600, 400], [900, 900])
  expect(view.select).toHaveBeenCalledWith({ kind: "region", x: 1180, y: 760, width: 100, height: 40 })
})

test("a drag smaller than the minimum cancels instead of capturing", () => {
  const view = mount()
  const tiny = MIN_AREA_SIDE / 2 - 0.5
  view.drag([110, 70], [110 + tiny, 170])
  expect(view.select).not.toHaveBeenCalled()
  expect(view.cancel).toHaveBeenCalledTimes(1)
})

test("a cancelled pointer cancels the selection", () => {
  const view = mount()
  expect(view.pointer("pointerdown", 110, 70).defaultPrevented).toBe(true)
  view.pointer("pointercancel", 110, 70)
  expect(view.cancel).toHaveBeenCalledTimes(1)
  expect(view.select).not.toHaveBeenCalled()
})
