import type { FrameMessage, Hover } from "../dom-messages"
import { clickCounter, keyMessage, modifiers, mouseButton, wheelDelta } from "../input"
import type { DomInput, DomTarget } from "@/browser/schema"
import { MAX_HOVER_LABEL_CHARS, MAX_LINK_CHARS, MAX_MENU_TEXT_CHARS } from "./limits"

const LOCAL_SCROLL_HOLD_MS = 400
const ESCAPE_WINDOW_MS = 600
const TOUCH_EVENTS = {
  touchstart: "touchStart",
  touchmove: "touchMove",
  touchend: "touchEnd",
  touchcancel: "touchCancel"
} as const
const POINTER_EVENTS = {
  pointerdown: "mousePressed",
  pointermove: "mouseMoved",
  pointerup: "mouseReleased"
} as const
const PICKERS = new Set(["color", "date", "datetime-local", "month", "time", "week", "range"])
const CLIPBOARD_SHORTCUTS = new Set(["c", "v", "x"])
const IME_PROCESS_KEY_CODE = 229
const CTRL_MODIFIER = 1 << 1
const BACKSPACE = { key: "Backspace", code: "Backspace", keyCode: 8 }
const DELETE = { key: "Delete", code: "Delete", keyCode: 46 }
const ENTER = { key: "Enter", code: "Enter", keyCode: 13 }
const CUT = { key: "x", code: "KeyX", keyCode: 88, modifiers: CTRL_MODIFIER }
type KeyInput = Extract<DomInput, { kind: "key" }>
type KeyFields = Omit<KeyInput, "kind" | "event">
const MAX_LABEL_CLASSES = 2
const SIDES = ["top", "right", "bottom", "left"] as const
const WEB_LINK = /^https?:\/\//i
type TouchPoint = Pick<Touch, "identifier" | "clientX" | "clientY">
type Aim = (node: Node, x?: number, y?: number) => DomTarget | null
type GrabMessage = Extract<FrameMessage, { type: "hover" | "pick" | "grabCancel" | "menu" }>
export const NO_HOVER: Hover = { box: null, label: "" }

function elementOf(node: Node | null | undefined) {
  return node instanceof Element ? node : (node?.parentElement ?? null)
}

function elementAt(x: number, y: number) {
  let node = document.elementFromPoint(x, y)
  while (node?.shadowRoot) {
    const inner = node.shadowRoot.elementFromPoint(x, y)
    if (!inner || inner === node) break
    node = inner
  }
  return node
}

/** Where `element` sits in the frame, with its margin and padding, and a short name for it. */
export function hoverOf(element: Element): Hover {
  const rect = element.getBoundingClientRect()
  const style = getComputedStyle(element)
  const sides = (box: "margin" | "padding") =>
    SIDES.map((side) => parseFloat(style.getPropertyValue(`${box}-${side}`)) || 0) as [
      number,
      number,
      number,
      number
    ]
  const id = element.id ? `#${element.id}` : ""
  const classes = Array.from(element.classList, (name) => `.${name}`)
    .slice(0, MAX_LABEL_CLASSES)
    .join("")
  const size = `${Math.round(rect.width)}×${Math.round(rect.height)}`
  const name = `${element.localName}${id}${classes}`.slice(
    0,
    MAX_HOVER_LABEL_CHARS - size.length - 1
  )
  return {
    box: {
      x: rect.x,
      y: rect.y,
      width: rect.width,
      height: rect.height,
      margin: sides("margin"),
      padding: sides("padding")
    },
    label: `${name} ${size}`
  }
}

function linkOf(element: Element | null) {
  const href = element?.closest("a[href],area[href]")?.getAttribute("href") ?? ""
  return WEB_LINK.test(href) && href.length <= MAX_LINK_CHARS ? href : null
}

export function domTouches(
  event: keyof typeof TOUCH_EVENTS,
  touches: Iterable<TouchPoint>,
  resolve: (x: number, y: number) => DomTarget | null
): Extract<DomInput, { kind: "touch" }> {
  const points = []
  for (const touch of touches) {
    const target = resolve(touch.clientX, touch.clientY)
    if (!target) return { kind: "touch", event: "touchCancel", points: [] }
    points.push({ target, id: touch.identifier })
  }
  return { kind: "touch", event: TOUCH_EVENTS[event], points }
}

export function isPicker(node: EventTarget | null): node is HTMLInputElement | HTMLSelectElement {
  return (
    node instanceof HTMLSelectElement ||
    (node instanceof HTMLInputElement && PICKERS.has(node.type))
  )
}

export function installInput(options: {
  aim: Aim
  input: (input: DomInput) => void
  enabled: () => boolean
  selection: () => string
  localScroll: Map<number, number>
  remoteScroll: Map<number, { left: number; top: number }>
  composition: { node: number | null }
  applying: () => boolean
  moved: () => void
  grabbing: () => boolean
  post: (message: GrabMessage) => void
}) {
  const {
    aim,
    input,
    enabled,
    selection,
    localScroll,
    remoteScroll,
    composition,
    applying,
    moved,
    grabbing,
    post
  } = options
  const abort = new AbortController()
  let hovered: Element | null = null
  let shown = false
  let hoverFrame = 0
  const refresh = () => {
    if (hoverFrame) return
    hoverFrame = requestAnimationFrame(() => {
      hoverFrame = 0
      const element = grabbing() && hovered?.isConnected ? hovered : null
      if (!element && !shown) return
      shown = !!element
      post({ type: "hover", ...(element ? hoverOf(element) : NO_HOVER) })
    })
  }
  const hover = (element: Element | null) => {
    hovered = element
    refresh()
  }
  const pick = (node: Node | undefined, x: number, y: number, keep: boolean) => {
    const target = node && aim(node, x, y)
    if (target) post({ type: "pick", target, keep })
  }
  const menu = (node: Node | undefined, x: number, y: number) => {
    const element = elementOf(node)
    post({
      type: "menu",
      x,
      y,
      target: node ? aim(node, x, y) : null,
      link: linkOf(element),
      text: ((element instanceof HTMLElement ? element.innerText : element?.textContent) ?? "")
        .trim()
        .slice(0, MAX_MENU_TEXT_CHARS),
      selection: (selection() || window.getSelection()?.toString() || "").slice(
        0,
        MAX_MENU_TEXT_CHARS
      )
    })
  }
  const listen = <K extends keyof DocumentEventMap>(
    type: K,
    handler: (event: DocumentEventMap[K]) => void,
    passive = false
  ) => {
    document.addEventListener(type, handler, { capture: true, passive, signal: abort.signal })
  }
  const targetOf = (event: Event) => event.composedPath()[0] as Node | undefined
  let drag: DomTarget | null = null
  let escape = 0
  const countClick = clickCounter()
  const heldKeys = new Map<string, KeyInput>()
  const press = (key: KeyFields, down: Partial<KeyFields> = {}) => {
    input({ kind: "key", event: "keyDown", ...key, ...down })
    input({ kind: "key", event: "keyUp", ...key })
  }
  const sendKey = (event: KeyboardEvent, down: boolean) => {
    const { type: _, ...key } = keyMessage(event, down)
    const message = { kind: "key" as const, ...key }
    input(message)
    if (down) heldKeys.set(event.code, { ...message, event: "keyUp", text: undefined })
    else heldKeys.delete(event.code)
  }
  const select = (node: Node | undefined) => {
    if (
      !(node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement) ||
      node.selectionStart === null
    )
      return
    const target = aim(node)
    if (target)
      input({
        kind: "select",
        target,
        start: node.selectionStart,
        end: node.selectionEnd ?? node.selectionStart,
        direction: node.selectionDirection
      })
  }
  for (const type of Object.keys(POINTER_EVENTS) as (keyof typeof POINTER_EVENTS)[])
    listen(type, (event) => {
      if (grabbing()) {
        if (type !== "pointermove") event.preventDefault()
        if (event.pointerType !== "touch") hover(elementOf(targetOf(event)))
        return
      }
      if (!enabled() || event.pointerType !== "mouse") return
      const node = targetOf(event)
      if (!node || isPicker(node)) return
      const target = aim(node, event.clientX, event.clientY)
      if (!target) return
      if (type === "pointerup" && drag) {
        input({ kind: "drag", target: drag, to: target })
        drag = null
      } else
        input({
          kind: "mouse",
          target,
          event: POINTER_EVENTS[type],
          button: mouseButton(event),
          buttons: event.buttons,
          clickCount: countClick(event),
          modifiers: modifiers(event)
        })
      if (type === "pointerup") select(node)
    })
  listen("dragstart", (event) => {
    event.preventDefault()
    const node = targetOf(event)
    if (enabled() && !grabbing() && node) drag = aim(node, event.clientX, event.clientY)
  })
  for (const type of Object.keys(TOUCH_EVENTS) as (keyof typeof TOUCH_EVENTS)[])
    listen(
      type,
      (event) => {
        if (grabbing()) {
          const [touch] = event.touches
          if (touch) hover(elementAt(touch.clientX, touch.clientY))
          return
        }
        if (!enabled() || isPicker(targetOf(event) ?? null)) return
        const message = domTouches(type, Array.from(event.touches), (x, y) => {
          const node = elementAt(x, y)
          return node ? aim(node, x, y) : null
        })
        input(message)
      },
      true
    )
  listen("click", (event) => {
    const node = targetOf(event)
    if (grabbing()) {
      event.preventDefault()
      pick(node, event.clientX, event.clientY, event.shiftKey)
    } else if (!enabled() || (node instanceof Element && node.closest("a,area")))
      event.preventDefault()
  })
  listen("contextmenu", (event) => {
    event.preventDefault()
    menu(targetOf(event), event.clientX, event.clientY)
  })
  for (const type of ["auxclick", "submit"] as const)
    listen(type, (event) => event.preventDefault())
  listen(
    "wheel",
    (event) => {
      const node = targetOf(event)
      const target = node && aim(node, event.clientX, event.clientY)
      if (enabled() && target)
        input({
          kind: "wheel",
          target,
          ...wheelDelta(event, innerHeight),
          modifiers: modifiers(event)
        })
    },
    true
  )
  listen(
    "scroll",
    (event) => {
      moved()
      refresh()
      const node = event.target
      if (!(node instanceof Node)) return
      const target = aim(node)
      const element = node === document ? document.scrollingElement : node
      if (!target || !(element instanceof Element)) return
      const position = { left: element.scrollLeft, top: element.scrollTop }
      const remote = remoteScroll.get(target.node)
      if (
        remote &&
        Math.abs(remote.left - position.left) < 1 &&
        Math.abs(remote.top - position.top) < 1
      ) {
        remoteScroll.delete(target.node)
        return
      }
      if (!enabled() || applying()) return
      localScroll.set(target.node, performance.now() + LOCAL_SCROLL_HOLD_MS)
      input({ kind: "scroll", target, ...position })
    },
    true
  )
  listen("focusin", (event) => {
    const node = targetOf(event)
    const target = node && aim(node)
    if (enabled() && !applying() && target) input({ kind: "focus", target })
  })
  listen("change", (event) => {
    const node = targetOf(event)
    if (enabled() && node && isPicker(node)) {
      const target = aim(node)
      if (target) input({ kind: "value", target, value: node.value })
    }
  })
  for (const type of ["keydown", "keyup"] as const)
    listen(type, (event) => {
      if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) return
      if (grabbing()) {
        event.preventDefault()
        if (type === "keydown" && event.key === "Escape") post({ type: "grabCancel" })
        return
      }
      if (
        !enabled() ||
        event.isComposing ||
        composition.node !== null ||
        event.keyCode === IME_PROCESS_KEY_CODE ||
        event.key === "Unidentified"
      )
        return
      if ((event.ctrlKey || event.metaKey) && CLIPBOARD_SHORTCUTS.has(event.key.toLowerCase()))
        return
      event.preventDefault()
      if (type === "keydown" && event.key === "Escape") {
        const now = performance.now()
        if (escape && now - escape < ESCAPE_WINDOW_MS) {
          if (document.activeElement instanceof HTMLElement) document.activeElement.blur()
          parent.focus()
          escape = 0
          return
        }
        escape = now
      }
      sendKey(event, type === "keydown")
    })
  listen("beforeinput", (event) => {
    if (
      !enabled() ||
      event.isComposing ||
      composition.node !== null ||
      event.inputType === "insertFromComposition"
    )
      return
    if (event.cancelable) event.preventDefault()
    if (event.inputType === "insertText" && event.data) input({ kind: "text", text: event.data })
    else if (event.inputType === "deleteContentBackward") press(BACKSPACE)
    else if (event.inputType === "deleteContentForward") press(DELETE)
    else if (event.inputType === "insertLineBreak" || event.inputType === "insertParagraph")
      press(ENTER, { text: "\r" })
  })
  listen("compositionstart", (event) => {
    const node = targetOf(event)
    composition.node = enabled() && node ? (aim(node)?.node ?? null) : null
  })
  listen("compositionupdate", (event) => {
    if (composition.node !== null)
      input({
        kind: "ime",
        text: event.data,
        selStart: event.data.length,
        selEnd: event.data.length
      })
  })
  listen("compositionend", (event) => {
    if (composition.node !== null)
      input(
        event.data
          ? { kind: "text", text: event.data }
          : { kind: "ime", text: "", selStart: 0, selEnd: 0 }
      )
    composition.node = null
  })
  listen("paste", (event) => {
    if (!enabled()) return
    event.preventDefault()
    const text = event.clipboardData?.getData("text/plain")
    if (text) input({ kind: "text", text })
  })
  for (const type of ["copy", "cut"] as const)
    listen(type, (event) => {
      event.preventDefault()
      event.clipboardData?.setData(
        "text/plain",
        selection() || window.getSelection()?.toString() || ""
      )
      if (type === "cut" && enabled()) press(CUT, { commands: ["cut"] })
    })
  const release = () => {
    for (const key of heldKeys.values()) input(key)
    heldKeys.clear()
    input({ kind: "touch", event: "touchCancel", points: [] })
  }
  window.addEventListener("blur", release, { signal: abort.signal })
  return {
    refresh,
    stop: () => {
      abort.abort()
      cancelAnimationFrame(hoverFrame)
    }
  }
}
