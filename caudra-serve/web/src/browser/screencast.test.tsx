import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test"
import { act, createRef } from "react"
import { createRoot, type Root } from "react-dom/client"
import Screencast, { type BrowserViewProps, type ScreencastHandle, type ScreenFrame } from "./screencast"
import type { Frame } from "./client"
import type { ClientMessage } from "@/browser/schema"

const HEADER: Frame["header"] = {
  seq: 1,
  ts: 0,
  width: 1280,
  height: 800,
  level: 0,
  offsetTop: 0,
  scrollX: 0,
  scrollY: 0,
  still: false
}
const FRAME: Frame = { header: HEADER, jpeg: new Uint8Array([1, 2, 3]) }
const bitmapDescriptor = Object.getOwnPropertyDescriptor(globalThis, "createImageBitmap")
const roots: Root[] = []
const draw = mock(() => {})
const closed = mock(() => {})
let context: ReturnType<typeof spyOn>

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  draw.mockClear()
  closed.mockClear()
  context = spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation((() => ({
    drawImage: draw
  })) as unknown as HTMLCanvasElement["getContext"])
  Object.defineProperty(globalThis, "createImageBitmap", {
    configurable: true,
    writable: true,
    value: async () => ({ width: 1280, height: 657, close: closed })
  })
})

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.innerHTML = ""
  context.mockRestore()
  if (bitmapDescriptor) Object.defineProperty(globalThis, "createImageBitmap", bitmapDescriptor)
  else Reflect.deleteProperty(globalThis, "createImageBitmap")
})

function mount(enabled = true, props: Partial<BrowserViewProps> = {}) {
  const sent: ClientMessage[] = []
  let deliver: (frame: ScreenFrame) => void = () => {}
  let subscribed = false
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(
      <Screencast
        enabled={enabled}
        cursor={null}
        selection="selected text"
        send={(message) => {
          sent.push(message)
        }}
        ack={(message) => {
          sent.push(message)
        }}
        subscribe={(listener) => {
          deliver = listener
          subscribed = true
          return () => {
            subscribed = false
          }
        }}
        {...props}
      />
    )
  )
  const canvas = container.querySelector("canvas")!
  const keyboard = container.querySelector("textarea")!
  return {
    container,
    root,
    canvas,
    keyboard,
    sent,
    frame: (frame: ScreenFrame = FRAME) => deliver(frame),
    subscribed: () => subscribed
  }
}

test("uses header CSS geometry even when the first JPEG has a different height, and ACKs after drawing", async () => {
  const view = mount()
  view.frame()
  expect(view.sent).toEqual([])
  await act(async () => {})
  expect(view.canvas.style.aspectRatio).toBe("1280 / 800")
  expect(view.canvas.width).toBe(1280)
  expect(view.canvas.height).toBe(657)
  expect(draw).toHaveBeenCalledTimes(1)
  expect(closed).toHaveBeenCalledTimes(1)
  expect(view.sent).toEqual([{ type: "ack", seq: 1 }])
})

const GRAB = { on: true, pick: () => {}, cancel: () => {} }

test.each([
  ["takes the page's cursor", true, undefined, "pointer"],
  ["leaves grab mode's own cursor", true, GRAB, ""],
  ["leaves a read-only canvas its own cursor", false, undefined, ""],
] as const)("the canvas %s", (_name, enabled, grab, shown) => {
  const view = mount(enabled, { pageCursor: "pointer", grab })

  expect(view.canvas.style.cursor).toBe(shown)
})

test("the canvas drops the page's cursor once a new tab has none", () => {
  const view = mount(true, { pageCursor: "text" })
  act(() =>
    view.root.render(
      <Screencast enabled cursor={null} pageCursor={null} selection="" send={() => {}} ack={() => {}} subscribe={() => () => {}} />
    )
  )

  expect(view.canvas.style.cursor).toBe("")
})

const AGENT_CURSOR = { x: 640, y: 400, action: "click" }
const SHOWN_WIDTH = 640

test.each([
  ["marks where the agent points on a screen that draws no pointer", true, { left: "320px", top: "200px" }],
  ["leaves a page that draws its own pointer unmarked", false, null],
] as const)("the stage %s", async (_name, marksCursor, shown) => {
  const rect = spyOn(HTMLCanvasElement.prototype, "getBoundingClientRect").mockReturnValue(
    new DOMRect(0, 0, SHOWN_WIDTH, SHOWN_WIDTH / 2),
  )
  try {
    const view = mount(true, { cursor: AGENT_CURSOR, marksCursor })
    view.frame()
    await act(async () => {})
    const marker = view.container.querySelector<HTMLElement>("[data-testid=agent-pointer]")

    expect(marker && { left: marker.style.left, top: marker.style.top }).toEqual(shown)
  } finally {
    rect.mockRestore()
  }
})

test("keeps the canvas backing store across frames of the same size", async () => {
  const view = mount()
  view.frame()
  await act(async () => {})
  const resized = mock(() => {})
  for (const side of ["width", "height"] as const) {
    const value = view.canvas[side]
    Object.defineProperty(view.canvas, side, { get: () => value, set: resized })
  }
  view.frame({ ...FRAME, header: { ...HEADER, seq: 2 } })
  await act(async () => {})
  expect(draw).toHaveBeenCalledTimes(2)
  expect(resized).not.toHaveBeenCalled()
})

test("disposes a decoded bitmap without drawing or ACKing into an unmounted viewer", async () => {
  const view = mount()
  view.frame()
  act(() => view.root.unmount())
  roots.splice(roots.indexOf(view.root), 1)
  await act(async () => {})
  expect(view.subscribed()).toBe(false)
  expect(draw).not.toHaveBeenCalled()
  expect(closed).toHaveBeenCalledTimes(1)
  expect(view.sent).toEqual([])
})

test("a bad image releases flow control and displays a decode failure", async () => {
  Object.defineProperty(globalThis, "createImageBitmap", {
    configurable: true,
    value: async () => {
      throw new Error("Invalid JPEG")
    }
  })
  const view = mount()
  await act(async () => {
    view.frame()
  })
  expect(view.container.querySelector('[role="alert"]')?.textContent).toContain("Could not decode")
  expect(view.sent).toContainEqual({ type: "ack", seq: 1 })
})

test("page shortcuts never reach the app, while toolbar keys retain native behavior", () => {
  const view = mount()
  const appKey = mock(() => {})
  window.addEventListener("keydown", appKey)
  act(() => view.canvas.focus())
  try {
    act(() =>
      view.keyboard.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "k",
          code: "KeyK",
          ctrlKey: true,
          bubbles: true,
          cancelable: true
        })
      )
    )
    expect(appKey).not.toHaveBeenCalled()
    expect(view.sent).toContainEqual(
      expect.objectContaining({ type: "key", key: "k", modifiers: 2 })
    )
    const event = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })
    view.container.querySelector("button")!.dispatchEvent(event)
    expect(event.defaultPrevented).toBe(false)
    expect(appKey).toHaveBeenCalledTimes(1)
  } finally {
    window.removeEventListener("keydown", appKey)
  }
})

test("touch forwards both fingers with stable IDs rather than zooming the canvas", async () => {
  const view = mount()
  await act(async () => {
    view.frame()
  })
  spyOn(view.canvas, "getBoundingClientRect").mockReturnValue({
    left: 10,
    top: 20,
    width: 640,
    height: 400
  } as DOMRect)
  const event = new Event("touchstart", { bubbles: true, cancelable: true })
  Object.defineProperty(event, "touches", {
    value: [
      { clientX: 330, clientY: 220, identifier: 7 },
      { clientX: 410, clientY: 260, identifier: 8 }
    ]
  })
  act(() => view.canvas.dispatchEvent(event))
  expect(event.defaultPrevented).toBe(true)
  expect(view.sent).toContainEqual({
    type: "touch",
    event: "touchStart",
    points: [
      { x: 640, y: 400, id: 7 },
      { x: 800, y: 480, id: 8 }
    ]
  })
})

test("an agent-owned view neither captures touch nor forwards keyboard input", () => {
  const view = mount(false)
  const touch = new Event("touchstart", { bubbles: true, cancelable: true })
  act(() => {
    view.canvas.dispatchEvent(touch)
    view.keyboard.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true }))
  })
  expect(touch.defaultPrevented).toBe(false)
  expect(view.sent).toEqual([])
  expect(view.canvas.tabIndex).toBe(-1)
})

test("the keyboard relay can delete repeatedly without relying on physical key events", () => {
  const view = mount()
  for (let i = 0; i < 2; i++) {
    expect(view.keyboard.value.length).toBeGreaterThan(0)
    act(() => {
      view.keyboard.value = ""
      view.keyboard.dispatchEvent(
        new InputEvent("input", { inputType: "deleteContentBackward", bubbles: true })
      )
    })
  }
  expect(
    view.sent.map((message) => message.type === "key" && [message.event, message.key])
  ).toEqual([
    ["keyDown", "Backspace"],
    ["keyUp", "Backspace"],
    ["keyDown", "Backspace"],
    ["keyUp", "Backspace"]
  ])
})

test("text insertion strips the relay anchor and lets unidentified virtual keys edit locally", () => {
  const view = mount()
  const key = new KeyboardEvent("keydown", {
    key: "Unidentified",
    keyCode: 229,
    bubbles: true,
    cancelable: true
  })
  act(() => {
    view.keyboard.dispatchEvent(key)
    view.keyboard.value += "語"
    view.keyboard.dispatchEvent(
      new InputEvent("input", { inputType: "insertText", data: "語", bubbles: true })
    )
  })
  expect(key.defaultPrevented).toBe(false)
  expect(view.sent).toEqual([{ type: "insertText", text: "語" }])
})

test("leaving the browser keyboard releases held keys", () => {
  const view = mount()
  act(() => {
    view.keyboard.focus()
    view.keyboard.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Shift",
        code: "ShiftLeft",
        shiftKey: true,
        bubbles: true
      })
    )
    view.keyboard.blur()
  })
  expect(view.sent).toContainEqual(
    expect.objectContaining({ type: "key", event: "keyUp", key: "Shift", modifiers: 0 })
  )
})

test("a second quick click sends a double click, and a drag names its held button", () => {
  const view = mount()
  const pointer = (type: string, init: PointerEventInit) =>
    view.canvas.dispatchEvent(
      new PointerEvent(type, { pointerType: "mouse", bubbles: true, cancelable: true, ...init })
    )
  act(() => {
    for (let i = 0; i < 2; i++) {
      pointer("pointerdown", { button: 0, buttons: 1 })
      pointer("pointerup", { button: 0, buttons: 0 })
    }
    pointer("pointermove", { button: -1, buttons: 1 })
  })
  expect(
    view.sent.flatMap((message) =>
      message.type === "mouse" ? [[message.event, message.button, message.clickCount]] : []
    )
  ).toEqual([
    ["mousePressed", "left", 1],
    ["mouseReleased", "left", 1],
    ["mousePressed", "left", 2],
    ["mouseReleased", "left", 2],
    ["mouseMoved", "left", 0]
  ])
})

const RELEASE = "Release keyboard"
const KEYBOARD = "Keyboard"
const buttonNamed = (view: ReturnType<typeof mount>, name: string) =>
  [...view.container.querySelectorAll("button")].find((button) => button.textContent === name)

test("Release keyboard shows while the page holds the keyboard and takes no focus when pressed", () => {
  const view = mount()
  expect(buttonNamed(view, RELEASE)).toBeUndefined()
  act(() => view.canvas.focus())
  const release = buttonNamed(view, RELEASE)!
  const press = new PointerEvent("pointerdown", { bubbles: true, cancelable: true })
  act(() => release.dispatchEvent(press))
  expect(press.defaultPrevented).toBe(true)
  act(() => release.click())
  expect(document.activeElement).not.toBe(view.canvas)
  expect(buttonNamed(view, RELEASE)).toBeUndefined()
})

test.each([
  [false, undefined],
  [true, KEYBOARD]
])("a touch screen gets a Keyboard button: %p", (touch, shown) => {
  const media = spyOn(window, "matchMedia").mockImplementation(
    (query) => ({ matches: touch, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList
  )
  try {
    expect(buttonNamed(mount(), KEYBOARD)?.textContent).toBe(shown)
  } finally {
    media.mockRestore()
  }
})

const SCREEN = { width: 1280, height: 800 }
const RECTS = [
  [0, 0, 1280, 800],
  [40, 60, 200, 100],
] as const

test("a screen's rectangles draw in the order they came, where they belong, even when a later one decodes first", async () => {
  const decodes = RECTS.map(() => Promise.withResolvers<{ width: number; height: number; close: () => void }>())
  let decoding = 0
  Object.defineProperty(globalThis, "createImageBitmap", { configurable: true, value: () => decodes[decoding++]!.promise })
  const view = mount()
  RECTS.forEach((rect, seq) => view.frame({ header: { seq, ...SCREEN, rect }, jpeg: new Uint8Array([seq]) }))
  const bitmaps = RECTS.map(([, , width, height]) => ({ width, height, close: closed }))
  await act(async () => {
    decodes[1]!.resolve(bitmaps[1]!)
  })
  expect(draw).not.toHaveBeenCalled()
  await act(async () => {
    decodes[0]!.resolve(bitmaps[0]!)
  })
  expect(draw.mock.calls).toEqual(RECTS.map((rect, index) => [bitmaps[index], ...rect]) as never)
  expect([view.canvas.width, view.canvas.height]).toEqual([SCREEN.width, SCREEN.height])
  expect(view.sent).toEqual(RECTS.map((_, seq) => ({ type: "ack", seq })))
})

test("on a screen that takes no touch, a tap clicks where it landed", async () => {
  const view = mount(true, { touchAsMouse: true })
  await act(async () => view.frame())
  spyOn(view.canvas, "getBoundingClientRect").mockReturnValue({ left: 0, top: 0, width: 1280, height: 800 } as DOMRect)
  for (const type of ["touchstart", "touchend"]) {
    const tap = new Event(type, { bubbles: true, cancelable: true })
    const finger = { clientX: 100, clientY: 50, identifier: 1 }
    Object.defineProperties(tap, { changedTouches: { value: [finger] }, touches: { value: type === "touchstart" ? [finger] : [] } })
    act(() => view.canvas.dispatchEvent(tap))
  }
  expect(view.sent.flatMap((message) => (message.type === "mouse" ? [[message.event, message.x, message.y]] : []))).toEqual([
    ["mouseMoved", 100, 50],
    ["mousePressed", 100, 50],
    ["mouseReleased", 100, 50],
  ])
})

test("where a key press types, Ctrl+C reaches the screen as a key rather than copying the page", () => {
  const view = mount(true, { typedAsText: true })
  const copy = new KeyboardEvent("keydown", { key: "c", code: "KeyC", ctrlKey: true, bubbles: true, cancelable: true })
  act(() => {
    view.keyboard.focus()
    view.keyboard.dispatchEvent(copy)
  })
  expect(copy.defaultPrevented).toBe(true)
  expect(view.sent).toContainEqual(expect.objectContaining({ type: "key", event: "keyDown", key: "c", modifiers: 2 }))
})

test("a rectangle that fails to decode asks for a fresh screen instead of acknowledging it", async () => {
  Object.defineProperty(globalThis, "createImageBitmap", {
    configurable: true,
    value: async () => {
      throw new Error("Invalid JPEG")
    }
  })
  const refresh = mock(() => {})
  const view = mount(true, { refresh })
  await act(async () => {
    view.frame()
  })
  expect(refresh).toHaveBeenCalledTimes(1)
  expect(view.sent).toEqual([])
})

test.each<[string, ScreenFrame["header"]["codec"], string, boolean]>([
  ["a frame without a codec decodes as a JPEG", undefined, "image/jpeg", true],
  ["a lossless still decodes as a PNG", "png", "image/png", true],
  ["a frame that fails to decode is heard as failed", "png", "image/png", false],
])("%s", async (_, codec, type, decodes) => {
  const types: string[] = []
  Object.defineProperty(globalThis, "createImageBitmap", {
    configurable: true,
    value: async (blob: Blob) => {
      types.push(blob.type)
      if (!decodes) throw new Error("Invalid PNG")
      return { width: 1280, height: 800, close: closed }
    }
  })
  const heard: [ScreenFrame["header"], number | null][] = []
  const view = mount(true, { refresh: () => {}, onDecode: (header, ms) => heard.push([header, ms]) })
  const header = { ...HEADER, codec }
  await act(async () => {
    view.frame({ header, jpeg: FRAME.jpeg })
  })
  expect(types).toEqual([type])
  expect(heard.map(([seen, ms]) => [seen, ms === null])).toEqual([[header, !decodes]])
})

test("where a key press types, letters from the keyboard go only as text, so they type once", () => {
  const view = mount(true, { typedAsText: true })
  act(() => {
    view.keyboard.focus()
    view.keyboard.dispatchEvent(new KeyboardEvent("keydown", { key: "a", code: "KeyA", bubbles: true, cancelable: true }))
    view.keyboard.value += "a"
    view.keyboard.dispatchEvent(new InputEvent("input", { inputType: "insertText", data: "a", bubbles: true }))
    view.keyboard.dispatchEvent(new KeyboardEvent("keyup", { key: "a", code: "KeyA", bubbles: true, cancelable: true }))
  })
  expect(view.sent).toEqual([{ type: "insertText", text: "a" }])
})

test("a view that says the keyboard is held itself hears focus instead of showing the stage's hint", () => {
  const heard: boolean[] = []
  const handle = createRef<ScreencastHandle>()
  let released = 0
  const view = mount(true, { onFocusChange: (focused) => heard.push(focused), handle, onRelease: () => released++ })
  act(() => view.canvas.focus())
  expect(buttonNamed(view, RELEASE)).toBeUndefined()
  act(() => handle.current!.release())

  expect([heard, released, document.activeElement === view.canvas]).toEqual([[false, true, false], 1, false])
  expect(handle.current!.canvas()).toBe(view.canvas)
})

test.each([
  ["says what the agent's pointer does", true, 1],
  ["leaves the agent's pointer unsaid", false, 0],
] as const)("the stage %s", (_name, agentAction, shown) => {
  const view = mount(true, { cursor: AGENT_CURSOR, agentAction })
  expect(view.container.querySelectorAll(".browser-agent-action")).toHaveLength(shown)
})

test("what a view draws over the canvas sits in the stage", () => {
  const view = mount(true, { children: <span data-testid="over-screen" /> })
  expect(view.container.querySelector(".browser-stage [data-testid=over-screen]")).not.toBeNull()
})
