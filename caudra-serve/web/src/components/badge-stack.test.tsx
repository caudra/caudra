import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { BadgeStack, EDGE_GAP, MAX_LAYERS, OPEN_DELAY, stackLabel } from "#web/components/badge-stack"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const NAMES = ["main", "v2", "v2.1", "v3"]
const NOUN = "refs"
const LABEL = stackLabel(NAMES, NOUN)
const MORE = NAMES.length - 1

let root: Root | null = null

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

async function mountStack() {
  const parentClick = mock(() => {})
  const host = document.createElement("div")
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(<div onClick={parentClick}>
    <BadgeStack label={LABEL} shape="pill" front={<span>{NAMES[0]}</span>} back={NAMES.slice(1).map(name => <span>{name}</span>)} more={MORE}>
      {close => NAMES.map(name => <button key={name} type="button" onClick={close}>{name}</button>)}
    </BadgeStack>
  </div>))
  return { parentClick }
}

const pile = () => document.querySelector<HTMLButtonElement>(".badge-stack-pile")!
const fanned = () => [...document.querySelectorAll(`[role="group"][aria-label="${LABEL}"] button`)].map(button => button.textContent)
const pointer = (type: "pointerover" | "pointerout") => act(async () => { pile().dispatchEvent(new PointerEvent(type, { bubbles: true, pointerType: "mouse", relatedTarget: document.body })) })

test("a folded stack shows its front badge, at most two layers and a count of the rest, and no fan", async () => {
  await mountStack()

  expect(pile().getAttribute("aria-label")).toBe("4 refs: main, v2, v2.1, v3")
  expect(pile().getAttribute("aria-expanded")).toBe("false")
  expect(document.querySelectorAll(".badge-stack-layer")).toHaveLength(MAX_LAYERS)
  expect(document.querySelector(".badge-stack-more")!.textContent).toBe(`+${MORE}`)
  expect(fanned()).toEqual([])
})

test.each([
  ["Escape", () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }))],
  ["a click elsewhere", () => document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }))],
  ["a fanned badge's close", () => document.querySelector<HTMLButtonElement>('[role="group"] button')!.click()],
])("a click fans the stack out until %s folds it", async (_name, fold) => {
  const { parentClick } = await mountStack()

  await act(async () => pile().click())
  expect(pile().getAttribute("aria-expanded")).toBe("true")
  expect(fanned()).toEqual(NAMES)
  await act(async () => fold())

  expect(fanned()).toEqual([])
  expect(parentClick).not.toHaveBeenCalled()
})

test("the mouse fans the stack out once it rests on it, and leaving folds it", async () => {
  jest.useFakeTimers()
  try {
    await mountStack()

    await pointer("pointerover")
    expect(fanned()).toEqual([])
    await act(async () => { jest.advanceTimersByTime(OPEN_DELAY) })
    expect(fanned()).toEqual(NAMES)
    await pointer("pointerout")

    expect(fanned()).toEqual([])
  } finally {
    jest.useRealTimers()
  }
})

const VIEWPORT_PX = 400
const FAN_LEFT_PX = 350
const FAN_WIDTH_PX = 200
const ROW_PX = 20

test("a stack near the right edge fans out to the left, as wide as the window leaves room for", async () => {
  Object.defineProperty(document.documentElement, "clientWidth", { configurable: true, get: () => VIEWPORT_PX })
  const rect = spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    return this.classList.contains("badge-stack-fan") ? new DOMRect(FAN_LEFT_PX, 0, FAN_WIDTH_PX, ROW_PX) : new DOMRect(0, 0, VIEWPORT_PX, ROW_PX)
  })
  try {
    await mountStack()
    await act(async () => pile().click())

    const fan = document.querySelector<HTMLElement>(".badge-stack-fan")!
    expect(fan.style.getPropertyValue("--fan-room")).toBe(`${VIEWPORT_PX - 2 * EDGE_GAP}px`)
    expect(fan.style.getPropertyValue("--fan-shift")).toBe(`${VIEWPORT_PX - EDGE_GAP - FAN_LEFT_PX - FAN_WIDTH_PX}px`)
  } finally {
    rect.mockRestore()
    delete (document.documentElement as { clientWidth?: number }).clientWidth
  }
})
