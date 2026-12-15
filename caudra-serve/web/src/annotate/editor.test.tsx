import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { toastsFromNow } from "#web/test/toasts"

import * as dialog from "#web/components/ui/dialog"
import AnnotateEditor, { TOO_MANY_MARKS } from "./editor"
import { HELP_TITLE } from "./help"
import { MAX_MARKS, type Mark } from "@/annotate/marks"
import { MARKS_FULL } from "@/annotate/playback"

const IMAGE = { mimeType: "image/png", data: "iVBORw0KGgo=" }
const BITMAP = { width: 1280, height: 800 }
/** The canvas shows the image at half size, 20 px from the window's top left. */
const SHOWN = { left: 20, top: 20, width: 640, height: 400 } as DOMRect
const bitmapDescriptor = Object.getOwnPropertyDescriptor(globalThis, "createImageBitmap")
const roots: Root[] = []
const EDITOR_DIALOG = "annotate-dialog"
const ARROW: Mark = { kind: "arrow", color: "red", size: "medium", from: { x: 0, y: 0 }, to: { x: 100, y: 100 } }
let context: ReturnType<typeof spyOn>

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  const noop = () => {}
  context = spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation((() =>
    new Proxy({ measureText: () => ({ width: 10 }) }, { get: (target, key) => Reflect.get(target, key) ?? noop })) as unknown as HTMLCanvasElement["getContext"])
  Object.defineProperty(globalThis, "createImageBitmap", {
    configurable: true,
    writable: true,
    value: async () => ({ ...BITMAP, close: noop })
  })
})

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  context.mockRestore()
  if (bitmapDescriptor) Object.defineProperty(globalThis, "createImageBitmap", bitmapDescriptor)
  else Reflect.deleteProperty(globalThis, "createImageBitmap")
})

async function mount(initial: Mark[] = [], limit?: number) {
  const confirm = mock((_list: Mark[]) => {})
  const cancel = mock(() => {})
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  await act(async () =>
    root.render(
      <AnnotateEditor
        title="Screenshot"
        image={IMAGE}
        initial={initial}
        limit={limit}
        confirmLabel="Add"
        onConfirm={confirm}
        onCancel={cancel}
      />
    )
  )
  const canvas = document.querySelector<HTMLCanvasElement>("[data-testid=annotate-canvas]")!
  canvas.getBoundingClientRect = () => SHOWN
  canvas.setPointerCapture = () => {}
  const button = (name: string) => document.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`)!
  const click = (element: HTMLElement) => act(() => element.click())
  const pointer = (type: string, [clientX, clientY]: [number, number], init: PointerEventInit = {}) =>
    act(() => {
      canvas.dispatchEvent(new PointerEvent(type, { pointerId: 1, button: 0, clientX, clientY, bubbles: true, ...init }))
    })
  const drag = (...points: [number, number][]) => {
    pointer("pointerdown", points[0])
    for (const point of points.slice(1)) pointer("pointermove", point)
    pointer("pointerup", points.at(-1)!)
  }
  const shiftClick = (at: [number, number]) => {
    pointer("pointerdown", at, { shiftKey: true })
    pointer("pointerup", at, { shiftKey: true })
  }
  const key = (target: Element, init: KeyboardEventInit) =>
    act(() => {
      target.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }))
    })
  const labelInput = () => document.querySelector<HTMLInputElement>("input[aria-label='Label text']")
  const typeLabel = (text: string, done: string) => {
    const input = labelInput()!
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text)
      input.dispatchEvent(new Event("input", { bubbles: true }))
    })
    key(input, { key: done })
  }
  const confirmed = () => {
    click([...document.querySelectorAll("button")].find((element) => element.textContent === "Add")!)
    return confirm.mock.calls.at(-1)?.[0]
  }
  return { canvas, button, click, pointer, drag, shiftClick, key, labelInput, typeLabel, confirmed, cancel }
}

test("a drag on the half-size image draws in image pixels", async () => {
  const view = await mount()
  view.click(view.button("Rectangle"))
  view.drag([120, 70], [70, 120])
  view.click(view.button("Blue"))
  view.click(view.button("Arrow"))
  view.drag([20, 20], [700, 500])
  expect(view.confirmed()).toEqual([
    { kind: "rect", color: "red", size: "medium", x: 100, y: 100, width: 100, height: 100 },
    { kind: "arrow", color: "blue", size: "medium", from: { x: 0, y: 0 }, to: { x: 1280, y: 800 } }
  ])
})

test("a stroke draws the editor again, never the dialog around it", async () => {
  const view = await mount()
  const drawn = spyOn(dialog, "DialogContent")

  view.drag([30, 30], [60, 60], [90, 90], [120, 120])

  expect(view.confirmed()).toHaveLength(1)
  expect(drawn.mock.calls.filter(([props]) => props.className === EDITOR_DIALOG)).toEqual([])
  drawn.mockRestore()
})

test("the pen records its path and a click alone draws no arrow", async () => {
  const view = await mount()
  view.drag([30, 30], [30, 30])
  view.click(view.button("Pen"))
  view.drag([30, 30], [40, 30], [40, 40])
  expect(view.confirmed()).toEqual([
    { kind: "pen", color: "red", size: "medium", points: [{ x: 20, y: 20 }, { x: 40, y: 20 }, { x: 40, y: 40 }] }
  ])
})

test.each<[string, number, number | undefined, string]>([
  ["the most an image takes", MAX_MARKS, undefined, TOO_MANY_MARKS],
  ["the marks the file's other notes leave", 1, 1, MARKS_FULL]
])("a mark past %s is refused, and the editor says why", async (_case, held, limit, refusal) => {
  const view = await mount(Array.from({ length: held }, () => ARROW), limit)
  const shown = toastsFromNow()
  view.drag([30, 30], [90, 90])

  expect(view.confirmed()).toHaveLength(held)
  expect(shown()).toMatchObject([{ type: "error", title: refusal }])
})

test("a label past the limit opens no field, and the editor says why, while a label already there still opens", async () => {
  const label: Mark = { kind: "text", color: "red", size: "medium", at: { x: 100, y: 100 }, text: "first" }
  const view = await mount([label], 1)
  const shown = toastsFromNow()
  view.click(view.button("Label"))
  view.pointer("pointerdown", [300, 300])

  expect(view.labelInput()).toBeNull()
  expect(shown()).toMatchObject([{ type: "error", title: MARKS_FULL }])
  view.pointer("pointerdown", [72, 72])
  expect(view.labelInput()?.value).toBe("first")
})

test("markers count up with each click", async () => {
  const view = await mount()
  view.click(view.button("Numbered marker"))
  for (const x of [30, 40, 50]) view.pointer("pointerdown", [x, 30])
  expect(view.confirmed()?.map((mark) => (mark.kind === "marker" ? mark.n : 0))).toEqual([1, 2, 3])
})

test("a label commits on Enter and is dropped on Escape", async () => {
  const view = await mount()
  view.click(view.button("Label"))
  view.pointer("pointerdown", [70, 70])
  view.typeLabel("too wide", "Enter")
  view.pointer("pointerdown", [90, 90])
  view.typeLabel("never mind", "Escape")
  expect(view.cancel).not.toHaveBeenCalled()
  expect(view.labelInput()).toBeNull()
  expect(view.confirmed()).toEqual([{ kind: "text", color: "red", size: "medium", at: { x: 100, y: 100 }, text: "too wide" }])
})

test("a label is edited by double-click, Enter or the Label tool, and emptying it removes it", async () => {
  const label = (text: string): Mark => ({ kind: "text", color: "red", size: "medium", at: { x: 100, y: 100 }, text })
  const view = await mount([label("first")])
  view.click(view.button("Select"))
  act(() => {
    view.canvas.dispatchEvent(new MouseEvent("dblclick", { clientX: 72, clientY: 72, bubbles: true }))
  })
  expect(view.labelInput()?.value).toBe("first")
  view.typeLabel("second", "Enter")
  view.click(view.button("Label"))
  view.pointer("pointerdown", [72, 72])
  view.typeLabel("never mind", "Escape")
  expect(view.confirmed()).toEqual([label("second")])
  view.click(view.button("Select"))
  view.drag([72, 72], [72, 72])
  view.key(view.canvas, { key: "Enter" })
  view.typeLabel(" ", "Enter")
  expect(view.confirmed()).toEqual([])
})

test("undo takes back the last mark, and clear takes them all", async () => {
  const marker = (n: number): Mark => ({ kind: "marker", color: "red", size: "medium", at: { x: n, y: n }, n })
  const view = await mount([marker(1), marker(2), marker(3)])
  view.click(view.button("Undo"))
  view.key(view.canvas, { key: "z", ctrlKey: true })
  expect(view.confirmed()).toEqual([marker(1)])
  view.click(view.button("Clear marks"))
  expect(view.confirmed()).toEqual([])
})

test("select moves a box and resizes it at a corner, and undo steps back through each edit", async () => {
  const box: Mark = { kind: "rect", color: "red", size: "medium", x: 100, y: 100, width: 200, height: 100 }
  const view = await mount([box])
  view.click(view.button("Select"))
  view.drag([70, 95], [95, 105])
  view.drag([195, 130], [220, 150])
  expect(view.confirmed()).toEqual([{ ...box, x: 150, y: 120, width: 250, height: 140 }])
  view.click(view.button("Undo"))
  expect(view.confirmed()).toEqual([{ ...box, x: 150, y: 120 }])
  view.key(view.canvas, { key: "z", ctrlKey: true })
  expect(view.confirmed()).toEqual([box])
})

test("a selected mark takes a new color and is deleted with its key, and Escape only deselects", async () => {
  const marker = (n: number, color: Mark["color"] = "red", place = n): Mark => ({
    kind: "marker",
    color,
    size: "medium",
    at: { x: place * 100, y: place * 100 },
    n
  })
  const view = await mount([marker(1), marker(2), marker(3)])
  view.click(view.button("Select"))
  view.drag([120, 120], [120, 120])
  view.click(view.button("Blue"))
  expect(view.confirmed()).toEqual([marker(1), marker(2, "blue"), marker(3)])
  view.key(view.canvas, { key: "Delete" })
  expect(view.confirmed()).toEqual([marker(1), marker(2, "red", 3)])
  expect(view.button("Delete mark").disabled).toBe(true)
  view.drag([70, 70], [70, 70])
  expect(view.button("Delete mark").disabled).toBe(false)
  view.key(view.canvas, { key: "Escape" })
  expect(view.cancel).not.toHaveBeenCalled()
  expect(view.button("Delete mark").disabled).toBe(true)
})

test("Shift+click adds marks to the selection, and they take a color and are deleted together", async () => {
  const marker = (n: number, color: Mark["color"] = "red", place = n): Mark => ({
    kind: "marker",
    color,
    size: "medium",
    at: { x: place * 100, y: place * 100 },
    n
  })
  const view = await mount([marker(1), marker(2), marker(3)])
  view.click(view.button("Select"))
  view.drag([70, 70], [70, 70])
  view.shiftClick([170, 170])
  view.click(view.button("Blue"))
  expect(view.confirmed()).toEqual([marker(1, "blue"), marker(2), marker(3, "blue")])
  view.shiftClick([70, 70])
  view.key(view.canvas, { key: "Delete" })
  expect(view.confirmed()).toEqual([marker(1, "blue"), marker(2)])
})

test("a selection box picks the marks inside it, and they move together", async () => {
  const marker = (n: number, place = n * 100): Mark => ({
    kind: "marker",
    color: "red",
    size: "medium",
    at: { x: place, y: place },
    n
  })
  const view = await mount([marker(1), marker(2), marker(3)])
  view.click(view.button("Select"))
  view.drag([40, 40], [140, 140])
  view.drag([70, 70], [80, 80])
  expect(view.confirmed()).toEqual([marker(1, 120), marker(2, 220), marker(3)])
})

test("redo puts back what undo took, from its button, Mod+Shift+Z and Ctrl+Y", async () => {
  const marker = (n: number): Mark => ({ kind: "marker", color: "red", size: "medium", at: { x: n, y: n }, n })
  const view = await mount([marker(1), marker(2)])
  expect(view.button("Redo").disabled).toBe(true)
  view.click(view.button("Undo"))
  view.click(view.button("Redo"))
  expect(view.confirmed()).toEqual([marker(1), marker(2)])
  view.key(view.canvas, { key: "z", ctrlKey: true })
  view.key(view.canvas, { key: "z", ctrlKey: true })
  view.key(view.canvas, { key: "Z", ctrlKey: true, shiftKey: true })
  expect(view.confirmed()).toEqual([marker(1)])
  view.key(view.canvas, { key: "y", ctrlKey: true })
  expect(view.confirmed()).toEqual([marker(1), marker(2)])
  expect(view.button("Redo").disabled).toBe(true)
})

test("Shift draws a square and moves a mark along one axis", async () => {
  const view = await mount()
  const shiftDrag = (from: [number, number], to: [number, number]) => {
    view.pointer("pointerdown", from, { shiftKey: true })
    view.pointer("pointermove", to, { shiftKey: true })
    view.pointer("pointerup", to, { shiftKey: true })
  }
  view.click(view.button("Rectangle"))
  shiftDrag([70, 70], [120, 90])
  view.click(view.button("Select"))
  view.drag([70, 80], [70, 80])
  shiftDrag([70, 80], [100, 85])
  expect(view.confirmed()).toEqual([{ kind: "rect", color: "red", size: "medium", x: 160, y: 100, width: 100, height: 100 }])
})

test("the eraser takes every mark a drag touches in one step, and markers count down", async () => {
  const marker = (n: number, place = n): Mark => ({
    kind: "marker",
    color: "red",
    size: "medium",
    at: { x: place * 100, y: 100 },
    n
  })
  const view = await mount([marker(1), marker(2), marker(3)])
  view.key(view.canvas, { key: "e", code: "KeyE" })
  view.drag([70, 70], [120, 70])
  expect(view.confirmed()).toEqual([marker(1, 3)])
  view.click(view.button("Undo"))
  expect(view.confirmed()).toEqual([marker(1), marker(2), marker(3)])
})

test("G and the fill button highlight new boxes and the selected ones", async () => {
  const view = await mount()
  view.click(view.button("Rectangle"))
  view.key(view.canvas, { key: "g", code: "KeyG" })
  expect(view.button("Highlight fill").getAttribute("aria-pressed")).toBe("true")
  view.drag([70, 70], [120, 120])
  const box: Mark = { kind: "rect", color: "red", size: "medium", x: 100, y: 100, width: 100, height: 100 }
  expect(view.confirmed()).toEqual([{ ...box, fill: true }])
  view.click(view.button("Select"))
  view.drag([95, 95], [95, 95])
  view.click(view.button("Highlight fill"))
  expect(view.confirmed()).toEqual([box])
})

test("tool keys switch tools", async () => {
  const view = await mount()
  const pressed = () => document.querySelector('[aria-label="Tools"] [aria-pressed="true"]')?.getAttribute("aria-label")
  view.key(view.canvas, { key: "r", code: "KeyR" })
  expect(pressed()).toBe("Rectangle")
  view.key(view.canvas, { key: "1", code: "Digit1" })
  expect(pressed()).toBe("Select")
  view.key(view.canvas, { key: "m", code: "KeyM" })
  expect(pressed()).toBe("Numbered marker")
  expect(view.button("Rectangle").title).toBe("Rectangle (R or 2)")
})

test("S then a color key recolors the selection, and Escape leaves picking before it deselects", async () => {
  const marker = (color: Mark["color"]): Mark => ({ kind: "marker", color, size: "medium", at: { x: 100, y: 100 }, n: 1 })
  const view = await mount([marker("red")])
  view.click(view.button("Select"))
  view.drag([70, 70], [70, 70])
  view.key(view.canvas, { key: "s", code: "KeyS" })
  view.key(view.canvas, { key: "w", code: "KeyW" })
  expect(view.confirmed()).toEqual([marker("yellow")])
  view.key(view.canvas, { key: "w", code: "KeyW" })
  expect(view.confirmed()).toEqual([marker("yellow")])
  view.key(view.canvas, { key: "s", code: "KeyS" })
  view.key(view.canvas, { key: "Escape" })
  expect(view.button("Delete mark").disabled).toBe(false)
  view.key(view.canvas, { key: "Escape" })
  expect(view.button("Delete mark").disabled).toBe(true)
  view.key(view.canvas, { key: "Escape" })
  expect(view.cancel).toHaveBeenCalledTimes(1)
})

test("keys size, nudge, duplicate, select all and delete the selection", async () => {
  const box: Mark = { kind: "rect", color: "red", size: "medium", x: 100, y: 100, width: 200, height: 100 }
  const view = await mount([box])
  view.click(view.button("Select"))
  view.drag([70, 95], [70, 95])
  view.key(view.canvas, { key: ">", code: "Period", ctrlKey: true, shiftKey: true })
  view.key(view.canvas, { key: "ArrowRight", code: "ArrowRight" })
  view.key(view.canvas, { key: "ArrowDown", code: "ArrowDown", shiftKey: true })
  const moved: Mark = { ...box, size: "large", x: 102, y: 110 }
  expect(view.confirmed()).toEqual([moved])
  view.key(view.canvas, { key: "d", code: "KeyD", ctrlKey: true })
  expect(view.confirmed()).toEqual([moved, { ...moved, x: 122, y: 130 }])
  view.key(view.canvas, { key: "Escape" })
  view.key(view.canvas, { key: "a", code: "KeyA", ctrlKey: true })
  view.key(view.canvas, { key: "Delete", code: "Delete" })
  expect(view.confirmed()).toEqual([])
})

test("Mod+Delete clears every mark", async () => {
  const view = await mount([{ kind: "marker", color: "red", size: "medium", at: { x: 1, y: 1 }, n: 1 }])
  view.key(view.canvas, { key: "Delete", code: "Delete", ctrlKey: true })
  expect(view.confirmed()).toEqual([])
})

test("? opens the shortcut list", async () => {
  const view = await mount()
  view.key(view.canvas, { key: "?", code: "Slash", shiftKey: true })
  const help = [...document.querySelectorAll('[role="dialog"]')].find((dialog) => dialog.textContent?.includes(HELP_TITLE))
  expect(help?.textContent).toContain("Ctrl+Shift+Z")
})

/** Picks `label` from the size menu, which each test opens once. */
async function pickSize(label: string) {
  const trigger = document.querySelector<HTMLButtonElement>('button[aria-label^="Size:"]')!
  await act(async () => {
    trigger.focus()
    trigger.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 }))
  })
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"]')].find(
    (element) => element.textContent === label
  )!
  await act(async () => {
    item.focus()
    item.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" }))
  })
}

test("the size menu sets the size of new marks", async () => {
  const view = await mount()
  await pickSize("Large")
  expect(view.button("Size: Large")).not.toBeNull()
  view.click(view.button("Numbered marker"))
  view.pointer("pointerdown", [70, 70])
  expect(view.confirmed()?.map((mark) => mark.size)).toEqual(["large"])
})

test("the size menu sets the size of the selected mark", async () => {
  const view = await mount([{ kind: "marker", color: "red", size: "large", at: { x: 100, y: 100 }, n: 1 }])
  view.click(view.button("Select"))
  view.drag([70, 70], [70, 70])
  await pickSize("Small")
  expect(view.confirmed()).toEqual([{ kind: "marker", color: "red", size: "small", at: { x: 100, y: 100 }, n: 1 }])
})

/** Mounts the editor on a 640 by 400 stage, where the image fits at 50%. */
async function mountZoomable() {
  const sized = (name: string, value: number) =>
    Object.defineProperty(HTMLDivElement.prototype, name, { configurable: true, get: () => value })
  sized("clientWidth", 640)
  sized("clientHeight", 400)
  try {
    const view = await mount()
    const stage = view.canvas.parentElement!
    stage.setPointerCapture = () => {}
    const level = () => document.querySelector('button[aria-label^="Zoom to fit"]')?.textContent
    return { ...view, stage, level }
  } finally {
    Reflect.deleteProperty(HTMLDivElement.prototype, "clientWidth")
    Reflect.deleteProperty(HTMLDivElement.prototype, "clientHeight")
  }
}

test("keys, buttons and Mod+wheel zoom, and the zoom level button fits the image again", async () => {
  const view = await mountZoomable()
  expect(view.level()).toBe("50%")
  expect(view.button("Zoom out").disabled).toBe(true)
  view.key(view.canvas, { key: "=", code: "Equal", ctrlKey: true })
  expect(view.level()).toBe("63%")
  view.click(view.button("Zoom in"))
  expect(view.level()).toBe("78%")
  view.click(view.button("Zoom out"))
  expect(view.level()).toBe("63%")
  view.key(view.canvas, { key: "0", code: "Digit0", ctrlKey: true })
  expect(view.level()).toBe("100%")
  const wheel = new WheelEvent("wheel", { deltaY: -100, bubbles: true, cancelable: true })
  Object.defineProperty(wheel, "ctrlKey", { value: true })
  act(() => {
    view.stage.dispatchEvent(wheel)
  })
  expect(view.level()).toBe("128%")
  view.click(document.querySelector<HTMLButtonElement>('button[aria-label^="Zoom to fit"]')!)
  expect(view.level()).toBe("50%")
})

test("Space+drag pans the zoomed image and draws nothing", async () => {
  const view = await mountZoomable()
  view.key(view.canvas, { key: "0", code: "Digit0", ctrlKey: true })
  expect([view.canvas.style.left, view.canvas.style.top]).toEqual(["-320px", "-200px"])
  view.key(view.canvas, { key: " ", code: "Space" })
  view.drag([100, 100], [150, 120])
  act(() => {
    view.canvas.dispatchEvent(new KeyboardEvent("keyup", { key: " ", code: "Space", bubbles: true }))
  })
  expect([view.canvas.style.left, view.canvas.style.top]).toEqual(["-270px", "-180px"])
  expect(view.confirmed()).toEqual([])
})

test("cancel leaves without confirming", async () => {
  const view = await mount()
  view.click([...document.querySelectorAll("button")].find((element) => element.textContent === "Cancel")!)
  expect(view.cancel).toHaveBeenCalledTimes(1)
})
