import { describe, expect, test } from "bun:test"
import { createStore } from "zustand/vanilla"
import { createBrowserSlice, type BrowserState } from "@/store/browser"
import type { AppState } from "@/store"
import { fromFrame, frameQueue, type FrameMessage, type ToFrame } from "./dom-messages"
import { domTouches, installInput } from "./dom-frame/input"
import { MAX_HOVER_LABEL_CHARS } from "./dom-frame/limits"
import { decodeRegion, browserClient } from "./client"
import { MAX_DOM_REGIONS, regionHeaderSchema, type DomInput } from "@/browser/schema"
import golden from "./fixtures/golden.json"

const TARGET = { doc: "document", generation: 1, node: 7, fx: 0.5, fy: 0.5 }
const INPUT = { type: "input", input: { kind: "focus", target: TARGET } } as const
const STATE: ToFrame = { type: "state", enabled: true, selection: "", grabbing: false }
const FIRST: ToFrame = { type: "domBatch", doc: TARGET.doc, generation: 1, events: [] }

describe("opaque DOM frame messages", () => {
  test("accepts only the current iframe window", () => {
    expect(fromFrame({ source: window, data: INPUT }, window)).toEqual(INPUT)
    expect(fromFrame({ source: null, data: INPUT }, window)).toBeNull()
    expect(fromFrame({ source: {} as Window, data: INPUT }, window)).toBeNull()
    expect(fromFrame({ source: window, data: INPUT }, null)).toBeNull()
  })

  test.each([
    { type: "navigate", url: "/" },
    { type: "ready", script: "forged" },
    { type: "input", input: { kind: "unknown" } },
    { type: "input", input: { kind: "focus", target: { ...TARGET, generation: 1.5 } } },
    { type: "input", input: { kind: "focus", target: { ...TARGET, doc: 4 } } },
    { type: "input", input: { kind: "focus", target: { ...TARGET, fx: Infinity } } },
    { type: "input", input: { kind: "wheel", target: TARGET, dx: NaN, dy: 0 } },
    {
      type: "input",
      input: { kind: "touch", event: "touchStart", points: [{ target: { ...TARGET, fy: "0" } }] }
    },
    { type: "regions", nodes: Array.from({ length: MAX_DOM_REGIONS + 1 }, (_, i) => i) },
    { type: "fallback", reason: "unknown" },
    { type: "stats", batches: 0, events: 0, applyMs: Infinity },
    { type: "pick", target: TARGET, keep: false, selector: "#forged" },
    { type: "hover", box: null, label: "x".repeat(MAX_HOVER_LABEL_CHARS + 1) },
    { type: "menu", x: 0, y: 0, target: null, link: "javascript:alert(1)", text: "", selection: "" }
  ])("drops malformed or unknown messages: %j", (data) => {
    expect(fromFrame({ source: window, data }, window)).toBeNull()
  })

  test("queues until ready, then preserves event order without replaying on duplicate ready", () => {
    const received: ToFrame[] = []
    const queue = frameQueue(
      (message) => received.push(message),
      () => {
        throw new Error("Unexpected overflow")
      }
    )
    queue.push(STATE)
    queue.push(FIRST)
    expect(received).toEqual([])
    queue.ready()
    queue.ready()
    queue.push({ type: "domInputResult", seq: 1, error: null })
    expect(received).toEqual([STATE, FIRST, { type: "domInputResult", seq: 1, error: null }])
  })

  test("fails closed when a frame never becomes ready", () => {
    let failures = 0
    const received: ToFrame[] = []
    const queue = frameQueue(
      (message) => received.push(message),
      () => failures++
    )
    for (let i = 0; i < 100; i++) queue.push(FIRST)
    queue.ready()
    expect(failures).toBe(1)
    expect(received).toEqual([])
  })

  test("decodes the actual Rust region header", () => {
    expect(decodeRegion(new Uint8Array(golden.region))).toEqual({
      header: regionHeaderSchema.parse(golden.regionHeader),
      jpeg: new Uint8Array([255, 216, 255, 217])
    })
    expect(decodeRegion(new Uint8Array(golden.frame))).toBeNull()
  })

  test("trades the capability for the frame URL without putting the device token in it", async () => {
    const sent: unknown[] = []
    const client = browserClient(
      "p",
      async (path, init) => {
        sent.push([path, JSON.parse(String(init?.body))])
        return Response.json({ url: "/f/self/browser/p/dom/frame/cap?ticket=single-use" })
      },
      { protocol: "https:", host: "caudra.test" }
    )
    expect(await client.domFrame("cap")).toBe("/f/self/browser/p/dom/frame/cap?ticket=single-use")
    expect(sent).toEqual([["/api/n/self/browser/p/dom/frame-ticket", { capability: "cap" }]])
  })
})

function memoryStorage() {
  const values = new Map<string, string>()
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => {
      values.set(key, value)
    },
    removeItem: (key: string) => {
      values.delete(key)
    }
  }
}

const browserStore = (storage: ReturnType<typeof memoryStorage>) =>
  createStore<AppState>()((...args) => createBrowserSlice(storage)(...args) as AppState)

test("a device keeps the screencast it chose over the DOM view default", () => {
  const storage = memoryStorage()
  expect(browserStore(storage).getState().browserView).toBe("dom")
  browserStore(storage).getState().chooseBrowserView("screencast", null)
  expect(browserStore(storage).getState().browserView).toBe("screencast")
})

test("fallback stays with its tab, preserves the device choice, and requires an explicit retry", () => {
  const storage = memoryStorage()
  const store = browserStore(storage)
  store.getState().chooseBrowserView("dom", "p:tab")
  store.getState().fallbackBrowserView("p:tab", "tooLarge")
  const state: BrowserState = store.getState()
  expect(state.browserView).toBe("dom")
  expect(state.browserFallbacks).toEqual({ "p:tab": "tooLarge" })
  expect(state.browserFallbacks["p:other"]).toBeUndefined()
  store.getState().chooseBrowserView("dom", "p:tab")
  expect(store.getState().browserFallbacks).toEqual({})
  expect(browserStore(storage).getState().browserView).toBe("dom")
})

describe("DOM touch and text", () => {
  test.each(["touchstart", "touchmove", "touchend", "touchcancel"] as const)(
    "maps %s to the server touch contract",
    (event) => {
      const touches =
        event === "touchend" || event === "touchcancel"
          ? []
          : [
              { identifier: 8, clientX: 20, clientY: 30 },
              { identifier: 9, clientX: 40, clientY: 50 }
            ]
      const result = domTouches(event, touches, (x, y) => ({ ...TARGET, fx: x / 100, fy: y / 100 }))
      expect(result).toEqual({
        kind: "touch",
        event: (
          {
            touchstart: "touchStart",
            touchmove: "touchMove",
            touchend: "touchEnd",
            touchcancel: "touchCancel"
          } as const
        )[event],
        points: touches.map((touch) => ({
          id: touch.identifier,
          target: { ...TARGET, fx: touch.clientX / 100, fy: touch.clientY / 100 }
        }))
      })
    }
  )
  test("cancels a gesture instead of reusing a detached touch target", () => {
    expect(
      domTouches("touchmove", [{ identifier: 1, clientX: 1, clientY: 1 }], () => null)
    ).toEqual({ kind: "touch", event: "touchCancel", points: [] })
  })
  test("relays keyboard text and IME once, with composition selection offsets", () => {
    const field = document.createElement("input")
    document.body.append(field)
    const messages: DomInput[] = []
    const compose = (type: string, data = "") =>
      field.dispatchEvent(Object.assign(new Event(type, { bubbles: true }), { data }))
    const { stop } = install({ input: (message) => messages.push(message) })
    try {
      field.dispatchEvent(
        new InputEvent("beforeinput", {
          bubbles: true,
          cancelable: true,
          inputType: "insertText",
          data: "phone"
        })
      )
      compose("compositionstart")
      compose("compositionupdate", "語")
      field.dispatchEvent(
        new InputEvent("beforeinput", {
          bubbles: true,
          inputType: "insertCompositionText",
          isComposing: true,
          data: "語"
        })
      )
      compose("compositionend", "語")
      field.dispatchEvent(
        new InputEvent("beforeinput", {
          bubbles: true,
          inputType: "insertFromComposition",
          data: "語"
        })
      )
      expect(messages).toEqual([
        { kind: "text", text: "phone" },
        { kind: "ime", text: "語", selStart: 1, selEnd: 1 },
        { kind: "text", text: "語" }
      ])
    } finally {
      stop()
      field.remove()
    }
  })
  test.each([
    ["mouse", ["mousePressed", "mouseReleased"]],
    ["pen", ["mousePressed", "mouseReleased"]],
    ["touch", []]
  ])("relays a %s press and release as mouse input, and leaves touch to touch events", (pointerType, events) => {
    const button = document.createElement("button")
    document.body.append(button)
    const messages: DomInput[] = []
    const { stop } = install({ input: (message) => messages.push(message) })
    try {
      for (const type of ["pointerdown", "pointerup"])
        button.dispatchEvent(new PointerEvent(type, { bubbles: true, cancelable: true, pointerType, button: 0 }))
      const sent: string[] = messages.map((message) => (message.kind === "mouse" ? message.event : message.kind))
      expect(sent).toEqual(events)
    } finally {
      stop()
      button.remove()
    }
  })
})

type InputOptions = Parameters<typeof installInput>[0]
function install(options: Partial<InputOptions>) {
  return installInput({
    aim: () => TARGET,
    input: () => {},
    enabled: () => true,
    selection: () => "",
    localScroll: new Map(),
    remoteScroll: new Map(),
    composition: { node: null },
    applying: () => false,
    moved: () => {},
    grabbing: () => false,
    post: () => {},
    ...options
  })
}

describe("DOM grab and menu", () => {
  const page = (html: string) => {
    const root = document.createElement("div")
    root.innerHTML = html
    document.body.append(root)
    return root
  }
  const nextFrame = () => new Promise((resolve) => requestAnimationFrame(resolve))

  test("picks instead of forwarding input while grabbing, and Shift keeps picking", () => {
    const root = page(`<button id="save">Save</button>`)
    const button = root.querySelector("button")!
    const inputs: DomInput[] = []
    const posted: FrameMessage[] = []
    const { stop } = install({
      input: (message) => inputs.push(message),
      grabbing: () => true,
      post: (message) => posted.push(message)
    })
    try {
      const pointer = (type: string) =>
        button.dispatchEvent(
          new PointerEvent(type, { bubbles: true, cancelable: true, pointerType: "mouse" })
        )
      pointer("pointerdown")
      pointer("pointerup")
      button.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }))
      button.dispatchEvent(
        new MouseEvent("click", { bubbles: true, cancelable: true, shiftKey: true })
      )
      button.dispatchEvent(
        new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key: "a" })
      )
      button.dispatchEvent(
        new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key: "Escape" })
      )
      expect(inputs).toEqual([])
      expect(posted).toEqual([
        { type: "pick", target: TARGET, keep: false },
        { type: "pick", target: TARGET, keep: true },
        { type: "grabCancel" }
      ])
    } finally {
      stop()
      root.remove()
    }
  })

  test("names the hovered element and clears the highlight once grabbing ends", async () => {
    const root = page(`<p id="lead" class="intro wide extra">Hello</p>`)
    const paragraph = root.querySelector("p")!
    let grabbing = true
    const posted: FrameMessage[] = []
    const { stop, refresh } = install({
      grabbing: () => grabbing,
      post: (message) => posted.push(message)
    })
    try {
      paragraph.dispatchEvent(
        new PointerEvent("pointermove", { bubbles: true, pointerType: "mouse" })
      )
      await nextFrame()
      expect(posted).toHaveLength(1)
      expect(posted[0]).toMatchObject({ type: "hover", label: "p#lead.intro.wide 0×0" })
      grabbing = false
      refresh()
      await nextFrame()
      refresh()
      await nextFrame()
      expect(posted.slice(1)).toEqual([{ type: "hover", box: null, label: "" }])
    } finally {
      stop()
      root.remove()
    }
  })

  test("opens the menu with the element, its web link, its text, and the selection", () => {
    const root = page(
      `<a href="https://example.com/docs"><span>Docs</span></a><a href="javascript:alert(1)">Bad</a>`
    )
    const [good, bad] = root.querySelectorAll("a")
    const posted: FrameMessage[] = []
    const { stop } = install({
      enabled: () => false,
      selection: () => "picked words",
      post: (message) => posted.push(message)
    })
    try {
      for (const node of [good!.firstElementChild!, bad!])
        node.dispatchEvent(
          new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 4, clientY: 8 })
        )
      expect(posted).toEqual([
        {
          type: "menu",
          x: 4,
          y: 8,
          target: TARGET,
          link: "https://example.com/docs",
          text: "Docs",
          selection: "picked words"
        },
        {
          type: "menu",
          x: 4,
          y: 8,
          target: TARGET,
          link: null,
          text: "Bad",
          selection: "picked words"
        }
      ])
      for (const message of posted)
        expect(fromFrame({ source: window, data: message }, window)).toEqual(message)
    } finally {
      stop()
      root.remove()
    }
  })
})
