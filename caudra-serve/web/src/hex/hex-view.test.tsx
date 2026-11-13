import { afterAll, afterEach, beforeAll, expect, mock, spyOn, test } from "bun:test"
import { act, StrictMode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { copiedBytes, COPY_BASE64, COPY_HEX, COPY_TEXT, EMPTY_FILE, GO_TO_OFFSET, HEX_LABEL, HexView, type HexViewProps } from "./hex-view"
import { CHUNK_SIZE, COPY_LIMIT, COPY_TOO_LARGE, INVALID_OFFSET, MISSING_VALUE } from "./model"
import { BYTE_ORDER, INSPECTOR_LABEL } from "./inspector"
import { bytesSource, type HexSource } from "./source"

const HEIGHT = 280
const WIDTH = 900
const heightDescriptor = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!
const widthDescriptor = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth")!
const scrollHeightDescriptor = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight")
const roots: Root[] = []
let width = WIDTH

beforeAll(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => HEIGHT })
  Object.defineProperty(HTMLElement.prototype, "clientWidth", { configurable: true, get: () => width })
  Object.defineProperty(HTMLElement.prototype, "scrollHeight", { configurable: true, get(this: HTMLElement) {
    return Math.max(HEIGHT, parseFloat((this.firstElementChild as HTMLElement)?.style.height ?? "") || 0)
  } })
})
afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  width = WIDTH
})
afterAll(() => {
  Object.defineProperty(HTMLElement.prototype, "clientHeight", heightDescriptor)
  Object.defineProperty(HTMLElement.prototype, "clientWidth", widthDescriptor)
  if (scrollHeightDescriptor) Object.defineProperty(HTMLElement.prototype, "scrollHeight", scrollHeightDescriptor)
  else Reflect.deleteProperty(HTMLElement.prototype, "scrollHeight")
})

async function mount(source: HexSource = bytesSource(new Uint8Array(40).map((_, index) => index + 32)), props: Partial<HexViewProps> = {}) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  await act(async () => root.render(<StrictMode><HexView source={source} {...props} /></StrictMode>))
  const grid = container.querySelector<HTMLDivElement>("[role=grid]")!
  await act(async () => { grid.dispatchEvent(new Event("scroll")) })
  const cell = (offset: number, column = "hex") => grid.querySelector<HTMLElement>(`[data-offset="${offset}"][data-column="${column}"]`)!
  const click = async (element: HTMLElement, shiftKey = false) => { await act(async () => { element.dispatchEvent(new MouseEvent("click", { bubbles: true, shiftKey })) }) }
  const key = async (key: string, init: KeyboardEventInit = {}) => {
    await act(async () => { grid.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key, ...init })) })
    await act(async () => { grid.dispatchEvent(new Event("scroll")) })
  }
  const button = (name: string) => [...container.querySelectorAll("button")].find(button => button.textContent === name)!
  const go = async (text: string) => {
    const input = container.querySelector("input")!
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text)
      input.dispatchEvent(new Event("input", { bubbles: true }))
    })
    await act(async () => { container.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })) })
    await act(async () => { grid.dispatchEvent(new Event("scroll")) })
  }
  return { root, container, grid, cell, click, key, button, go }
}

test("renders byte and ASCII rows, including the partial tail", async () => {
  const view = await mount()
  expect(view.grid.getAttribute("aria-label")).toBe(HEX_LABEL)
  expect(view.grid.getAttribute("aria-rowcount")).toBe("3")
  expect(view.grid.querySelectorAll("[role=row]")).toHaveLength(3)
  expect(view.grid.querySelector('[aria-rowindex="3"]')!.querySelectorAll("[role=gridcell]")).toHaveLength(16)
  expect(view.cell(0).textContent).toBe("20")
  expect(view.cell(33, "ascii").textContent).toBe("A")
  expect(view.container.querySelector("label")!.textContent).toBe(GO_TO_OFFSET)
})

test("large sources only render a viewport of rows", async () => {
  const read = mock(async (_offset: number, length: number) => new Uint8Array(length))
  const view = await mount({ size: 16 * 100_000, read })
  expect(view.grid.getAttribute("aria-rowcount")).toBe("100000")
  const rendered = view.grid.querySelectorAll("[role=row]").length
  expect(rendered).toBeGreaterThan(0)
  expect(rendered).toBeLessThan(30)
  expect(read).toHaveBeenCalledTimes(1)
})

test("narrow containers use eight-byte rows", async () => {
  width = 400
  const view = await mount()
  expect(view.grid.getAttribute("aria-rowcount")).toBe("5")
  expect(view.grid.querySelector("[role=row]")!.querySelectorAll("[role=gridcell]")).toHaveLength(16)
})

test("click and shift-click mirror the selection and cursor in both columns", async () => {
  const view = await mount()
  await view.click(view.cell(2))
  expect(view.cell(2).getAttribute("aria-selected")).toBe("true")
  expect(view.cell(2, "ascii").dataset.cursor).toBe("true")
  expect(view.cell(0).getAttribute("aria-selected")).toBe("false")
  await view.click(view.cell(5, "ascii"), true)
  for (const offset of [2, 3, 4, 5]) for (const column of ["hex", "ascii"]) expect(view.cell(offset, column).getAttribute("aria-selected")).toBe("true")
  expect(view.cell(5).dataset.cursor).toBe("true")
  expect(view.cell(2).dataset.cursor).toBeUndefined()
})

test("pointer dragging extends from the initial byte", async () => {
  const view = await mount()
  await act(async () => { view.cell(2).dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "mouse", button: 0, buttons: 1 })) })
  await act(async () => {
    view.cell(2).dispatchEvent(new PointerEvent("pointerout", { bubbles: true, pointerType: "mouse", buttons: 1, relatedTarget: view.cell(7) }))
    view.cell(7).dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse", buttons: 1, relatedTarget: view.cell(2) }))
  })
  await view.click(view.cell(7))
  expect(view.cell(2).getAttribute("aria-selected")).toBe("true")
  expect(view.cell(7).dataset.cursor).toBe("true")
  expect(view.cell(1).getAttribute("aria-selected")).toBe("false")
})

test("go-to selects parsed offsets and reports invalid input", async () => {
  const view = await mount()
  await view.go("1Fh")
  expect(view.cell(31).dataset.cursor).toBe("true")
  expect(document.activeElement).toBe(view.grid)
  await view.go("not an offset")
  expect(view.container.querySelector("[role=alert]")!.textContent).toBe(INVALID_OFFSET)
  await view.go("999")
  expect(view.cell(39).dataset.cursor).toBe("true")
  expect(view.container.querySelector("[role=alert]")).toBeNull()
})

test("keyboard navigation uses rows, pages, file boundaries and shift ranges", async () => {
  const view = await mount(bytesSource(new Uint8Array(400)))
  await view.key("ArrowRight")
  expect(view.cell(1).dataset.cursor).toBe("true")
  await view.key("ArrowDown", { shiftKey: true })
  expect(view.cell(1).getAttribute("aria-selected")).toBe("true")
  expect(view.cell(17).dataset.cursor).toBe("true")
  await view.key("Home")
  expect(view.cell(16).dataset.cursor).toBe("true")
  await view.key("End")
  expect(view.cell(31).dataset.cursor).toBe("true")
  await view.key("PageDown")
  expect(view.cell(191).dataset.cursor).toBe("true")
  await view.key("PageUp")
  expect(view.cell(31).dataset.cursor).toBe("true")
  await view.key("End", { ctrlKey: true })
  expect(view.container.querySelector("[role=status]")!.textContent).toContain("(399)")
  await view.key("Home", { metaKey: true })
  expect(view.container.querySelector("[role=status]")!.textContent).toContain("(0)")
})

test("copy buttons and Mod+C write the selected bytes", async () => {
  const clipboard = spyOn(navigator.clipboard, "writeText").mockResolvedValue()
  try {
    const view = await mount(bytesSource(new Uint8Array([0, 65, 255])))
    await view.click(view.cell(2), true)
    await view.click(view.button(COPY_HEX))
    expect(clipboard).toHaveBeenLastCalledWith("00 41 FF")
    expect(view.container.textContent).toContain(copiedBytes(3))
    await view.click(view.button(COPY_TEXT))
    expect(clipboard).toHaveBeenLastCalledWith(".A.")
    await view.click(view.button(COPY_BASE64))
    expect(clipboard).toHaveBeenLastCalledWith("AEH/")
    await view.key("c", { metaKey: true })
    expect(clipboard).toHaveBeenLastCalledWith("00 41 FF")
    expect(clipboard).toHaveBeenCalledTimes(4)
  } finally { clipboard.mockRestore() }
})

test("oversized copies are refused before reading the selection", async () => {
  const read = mock(async (_offset: number, length: number) => new Uint8Array(length))
  const clipboard = spyOn(navigator.clipboard, "writeText").mockResolvedValue()
  try {
    const view = await mount({ size: COPY_LIMIT + 1, read })
    await view.key("End", { ctrlKey: true, shiftKey: true })
    const calls = read.mock.calls.length
    await view.click(view.button(COPY_HEX))
    expect(view.container.textContent).toContain(COPY_TOO_LARGE)
    expect(read.mock.calls.length).toBe(calls)
    expect(clipboard).not.toHaveBeenCalled()
  } finally { clipboard.mockRestore() }
})

test("empty files render a message with no cells or reads", async () => {
  const read = mock(async () => new Uint8Array())
  const view = await mount({ size: 0, read })
  expect(view.grid.textContent).toBe(EMPTY_FILE)
  expect(view.grid.getAttribute("aria-rowcount")).toBe("0")
  expect(view.grid.querySelectorAll("[role=gridcell]")).toHaveLength(0)
  expect(view.button(COPY_HEX).disabled).toBe(true)
  expect(read).not.toHaveBeenCalled()
})

test("jumpTo selects its byte again when the nonce changes", async () => {
  const source = bytesSource(new Uint8Array(40))
  const view = await mount(source, { jumpTo: { offset: 30, nonce: 1 } })
  expect(view.cell(30).dataset.cursor).toBe("true")
  await view.click(view.cell(1))
  await act(async () => view.root.render(<StrictMode><HexView source={source} jumpTo={{ offset: 30, nonce: 2 }} /></StrictMode>))
  expect(view.cell(30).dataset.cursor).toBe("true")
})

test("unmount aborts in-flight reads and unloaded bytes have placeholders", async () => {
  const calls: { signal: AbortSignal; resolve: (bytes: Uint8Array) => void }[] = []
  const source: HexSource = { size: 32, read: (_offset, _length, signal) => new Promise(resolve => calls.push({ signal, resolve })) }
  const view = await mount(source)
  expect(view.cell(0).textContent).toBe("··")
  act(() => view.root.unmount())
  roots.splice(roots.indexOf(view.root), 1)
  expect(calls.length).toBeGreaterThan(0)
  expect(calls.every(call => call.signal.aborted)).toBe(true)
  await act(async () => { for (const call of calls) call.resolve(new Uint8Array(32)) })
})

test("touch tapping selects a byte", async () => {
  const view = await mount()
  await act(async () => { view.cell(4).dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "touch", button: 0, buttons: 1 })) })
  expect(view.cell(4).dataset.cursor).toBe("true")
  expect(view.cell(4, "ascii").getAttribute("aria-selected")).toBe("true")
})

test("inspector spans a chunk boundary and switches byte order", async () => {
  const bytes = new Uint8Array(CHUNK_SIZE + 1)
  bytes.set([0x34, 0x12], CHUNK_SIZE - 1)
  const view = await mount(bytesSource(bytes), { jumpTo: { offset: CHUNK_SIZE - 1, nonce: 0 } })
  const inspector = view.container.querySelector<HTMLDetailsElement>(`[aria-label="${INSPECTOR_LABEL}"]`)!
  expect(inspector.open).toBe(false)
  const value = (type: string) => [...inspector.querySelectorAll("tr")].find(row => row.querySelector("th")!.textContent === type)!.querySelector("td")!.textContent
  expect(value("u16")).toBe("4660")
  expect(value("u32")).toBe(MISSING_VALUE)
  await act(async () => {
    const select = inspector.querySelector<HTMLSelectElement>(`select[aria-label="${BYTE_ORDER}"]`)!
    select.value = "big"
    select.dispatchEvent(new Event("change", { bubbles: true }))
  })
  expect(value("u16")).toBe("13330")
})

test("changing source resets the cursor and ignores the old pending data", async () => {
  const calls: { signal: AbortSignal; resolve: (bytes: Uint8Array) => void }[] = []
  const source: HexSource = { size: 32, read: (_offset, _length, signal) => new Promise(resolve => calls.push({ signal, resolve })) }
  const view = await mount(source)
  await view.click(view.cell(12))
  await act(async () => view.root.render(<StrictMode><HexView source={bytesSource(new Uint8Array([0xab]))} /></StrictMode>))
  expect(calls.every(call => call.signal.aborted)).toBe(true)
  await act(async () => { for (const call of calls) call.resolve(new Uint8Array(32)) })
  expect(view.cell(0).textContent).toBe("AB")
  expect(view.cell(0).dataset.cursor).toBe("true")
  expect(view.grid.getAttribute("aria-rowcount")).toBe("1")
})

test("go-to and narrow jumpTo reveal distant rows", async () => {
  width = 400
  const view = await mount(bytesSource(new Uint8Array(CHUNK_SIZE * 2)), { jumpTo: { offset: CHUNK_SIZE, nonce: 0 } })
  expect(view.grid.scrollTop).toBeGreaterThan(0)
  expect(view.cell(CHUNK_SIZE).dataset.cursor).toBe("true")
  await view.go("120000")
  expect(view.cell(120000).dataset.cursor).toBe("true")
  expect(view.cell(CHUNK_SIZE)).toBeNull()
})

test("scrolling far away aborts pending viewport chunks", async () => {
  const calls: { offset: number; length: number; signal: AbortSignal; resolve: (bytes: Uint8Array) => void }[] = []
  const source: HexSource = { size: CHUNK_SIZE * 5, read: (offset, length, signal) => new Promise(resolve => calls.push({ offset, length, signal, resolve })) }
  const view = await mount(source)
  const scroll = async (chunk: number) => {
    await act(async () => {
      const rowHeight = parseFloat(view.grid.querySelector<HTMLElement>("[role=row]")!.style.height)
      view.grid.scrollTop = (chunk * CHUNK_SIZE / 16) * rowHeight
      view.grid.dispatchEvent(new Event("scroll"))
    })
  }
  await scroll(1)
  const away = calls.find(call => call.offset === CHUNK_SIZE)!
  expect(away.signal.aborted).toBe(false)
  await scroll(3)
  expect(away.signal.aborted).toBe(true)
  expect(calls.some(call => call.offset === CHUNK_SIZE * 3)).toBe(true)
  await act(async () => { for (const call of calls) call.resolve(new Uint8Array(call.length)) })
})
