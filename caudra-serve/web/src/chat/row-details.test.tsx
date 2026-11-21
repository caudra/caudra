import { afterEach, describe, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createPortal } from "react-dom"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import type { RowFacts } from "@/chat/count-facts"
import { browserContextMenu, RowDetails, useRowDetailsKey, type DetailsPlacement } from "#web/chat/row-details"
import { detailsLabel, DETAILS_TITLE } from "@/chat/row-actions"
import { DropdownMenuItem } from "#web/components/ui/dropdown-menu"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const ROW = "Read notes.md"
const FACTS: RowFacts = { facts: [{ label: "Tool", value: "file_read" }] }
const NOTHING: RowFacts = { facts: [], notes: [] }
const PANEL = '[data-testid="row-details-panel"]'
const SHIFT_F10: KeyboardEventInit = { key: "F10", shiftKey: true }

function Row({ details, children }: { details: RowFacts; children?: ReactNode }) {
  const key = useRowDetailsKey(details)
  return (
    <section {...key.row}>
      <button type="button">{ROW}</button>
      <RowDetails {...details} label={ROW} placement="gutter" {...key.control} />
      {children}
    </section>
  )
}

let root: Root | null = null

async function mount(details: RowFacts): Promise<HTMLElement> {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  await act(async () => root!.render(<Row details={details} />))
  return container
}

async function dispatched(target: Element, event: Event): Promise<boolean> {
  await act(async () => target.dispatchEvent(event))
  return event.defaultPrevented
}

const press = (target: Element, init: KeyboardEventInit) => dispatched(target, new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }))
const menu = (target: Element) => dispatched(target, new MouseEvent("contextmenu", { bubbles: true, cancelable: true }))
const pointerDown = (target: Element) => dispatched(target, new PointerEvent("pointerdown", { bubbles: true, button: 2, pointerType: "mouse" }))

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

describe("a row's details", () => {
  test("a row with nothing to say draws no ⋮", () => {
    expect(renderToStaticMarkup(<RowDetails {...NOTHING} label={ROW} placement="trailing" />)).toBe("")
  })

  test.each<[DetailsPlacement]>([["gutter"], ["trailing"]])("the %s ⋮ names its row and says it opens a menu", (placement) => {
    const host = document.createElement("div")
    host.innerHTML = renderToStaticMarkup(<RowDetails {...FACTS} label={ROW} placement={placement} />)
    const trigger = host.querySelector<HTMLElement>('[data-testid="row-details"]')!

    expect({
      label: trigger.getAttribute("aria-label"),
      popup: trigger.getAttribute("aria-haspopup"),
      expanded: trigger.getAttribute("aria-expanded"),
      placement: trigger.dataset.placement,
    }).toEqual({ label: detailsLabel(ROW), popup: "menu", expanded: "false", placement })
  })

  test.each<[string, KeyboardEventInit]>([
    ["Shift+F10", { key: "F10", shiftKey: true }],
    ["the context-menu key", { key: "ContextMenu" }],
  ])("%s on a focused control in the row opens its details instead of the browser's menu", async (_name, key) => {
    const container = await mount(FACTS)
    const prevented = await press(container.querySelector("button")!, key)
    const panel = document.querySelector(PANEL)

    expect(prevented).toBe(true)
    expect(panel?.textContent).toContain(DETAILS_TITLE)
    expect(panel?.getAttribute("role")).toBe("menu")
    expect(container.querySelector('[data-testid="row-details"]')?.getAttribute("aria-expanded")).toBe("true")
  })

  test("F10 alone leaves the details closed", async () => {
    const container = await mount(FACTS)

    expect(await press(container.querySelector("button")!, { key: "F10" })).toBe(false)
    expect(document.querySelector(PANEL)).toBeNull()
  })

  test("a row with nothing to say leaves Shift+F10 to the browser", async () => {
    const container = await mount(NOTHING)

    expect(await press(container.querySelector("button")!, SHIFT_F10)).toBe(false)
    expect(document.querySelector(PANEL)).toBeNull()
  })

  test.each<[string, (row: Element, panel: () => Element) => Promise<boolean[]>, boolean[]]>([
    ["the open menu does not handle events through its parent row", async (row, panel) => [await press(row, SHIFT_F10), await menu(panel())], [true, false]],
    ["right clicks keep opening the row menu", async (row) => [await press(row, SHIFT_F10), await menu(row), await menu(row)], [true, true, true]],
    ["a right click after the key opens the row menu", async (row) => [await press(row, SHIFT_F10), await pointerDown(row), await menu(row)], [true, false, true]],
    ["a right click alone opens the row menu", async (row) => [await pointerDown(row), await menu(row)], [false, true]],
  ])("%s", async (_name, steps, held) => {
    const container = await mount(FACTS)

    expect(await steps(container.querySelector("button")!, () => document.querySelector(PANEL)!)).toEqual(held)
  })

  test("Escape closes the details and gives focus back to the ⋮", async () => {
    const container = await mount(FACTS)
    const trigger = container.querySelector<HTMLElement>('[data-testid="row-details"]')!
    await press(container.querySelector("button")!, SHIFT_F10)
    const refocused = new Promise((resolve) => trigger.addEventListener("focus", resolve, { once: true }))
    await press(document.querySelector<HTMLElement>(PANEL)!, { key: "Escape" })
    await refocused

    expect(document.querySelector(PANEL)).toBeNull()
    expect(document.activeElement).toBe(trigger)
  })
})

test("facts describe the menu and the row adds no tab stop", async () => {
  const container = await mount(FACTS)
  expect(container.querySelector("section")?.hasAttribute("tabindex")).toBe(false)
  await press(container.querySelector("button")!, SHIFT_F10)
  const id = document.querySelector(PANEL)!.getAttribute("aria-describedby")!
  expect(document.getElementById(id)?.textContent).toContain("file_read")
})

test.each(["div", "select"])("portaled dialog %s does not open its ancestor row menu", async (tag) => {
  await mount(FACTS)
  const portal = document.createElement("div")
  portal.setAttribute("role", "dialog")
  document.body.append(portal)
  const child = tag === "select" ? <select aria-label="Restore"><option>Files</option></select> : <div>Dialog content</div>
  await act(async () => root!.render(<Row details={FACTS}>{createPortal(child, portal)}</Row>))
  expect(await press(portal.firstElementChild!, SHIFT_F10)).toBe(false)
  expect(await menu(portal.firstElementChild!)).toBe(false)
  expect(document.querySelector(PANEL)).toBeNull()
})

test.each(["a", "img", "input", "textarea", '[contenteditable="true"]', ".cm-editor", ".monaco-editor"])("right-click keeps the browser menu on %s", async (selector) => {
  const container = await mount(FACTS)
  const target = document.createElement(selector.startsWith(".") || selector.startsWith("[") ? "div" : selector)
  if (selector.startsWith(".")) target.className = selector.slice(1)
  if (selector.startsWith("[")) target.setAttribute("contenteditable", "true")
  container.querySelector("section")!.append(target)
  expect(browserContextMenu(target)).toBe(true)
  expect(await menu(target)).toBe(false)
  expect(document.querySelector(PANEL)).toBeNull()
})

test("selected text keeps the browser menu", async () => {
  const container = await mount(FACTS)
  const range = document.createRange()
  range.selectNodeContents(container.querySelector("button")!)
  document.getSelection()!.removeAllRanges()
  document.getSelection()!.addRange(range)
  expect(await menu(container.querySelector("button")!)).toBe(false)
  document.getSelection()!.removeAllRanges()
})

test("the innermost row takes the context menu key", async () => {
  const container = await mount(FACTS)
  function Nested() {
    const outer = useRowDetailsKey(FACTS)
    return <section {...outer.row}><Row details={FACTS} /><RowDetails {...FACTS} label="Outer" placement="gutter" {...outer.control} /></section>
  }
  await act(async () => root!.render(<Nested />))
  await press(container.querySelector("button")!, SHIFT_F10)
  expect(document.querySelectorAll(PANEL)).toHaveLength(1)
  expect(container.querySelector('[aria-label="Actions for Outer"]')?.getAttribute("aria-expanded")).toBe("false")
})

test("menu items support arrow navigation and type-ahead", async () => {
  const container = await mount(FACTS)
  await act(async () => root!.render(<RowDetails {...FACTS} label={ROW} placement="gutter"><DropdownMenuItem>Copy</DropdownMenuItem><DropdownMenuItem>Fork</DropdownMenuItem></RowDetails>))
  await press(container.querySelector("button")!, { key: "Enter" })
  const panel = document.querySelector(PANEL)!
  await press(panel, { key: "Home" })
  expect(document.activeElement?.textContent).toBe("Copy")
  const nextFocused = new Promise((resolve) => panel.querySelectorAll('[role="menuitem"]')[1].addEventListener("focus", resolve, { once: true }))
  await press(document.activeElement!, { key: "ArrowDown" })
  await nextFocused
  expect(document.activeElement?.textContent).toBe("Fork")
  const focused = new Promise((resolve) => panel.querySelector('[role="menuitem"]')!.addEventListener("focus", resolve, { once: true }))
  await press(document.activeElement!, { key: "c" })
  await focused
  expect(document.activeElement?.textContent).toBe("Copy")
})
