import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import { useDragToDismiss } from "#web/lib/drag-dismiss"
import { rubberBand } from "#web/lib/edge-swipe"
import { drag, hold, lift, settled, tap, type At, type Finger } from "#web/test/touch"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const WIDTH = 300
const Y = 400
const LEFT = [250, 239, 180, 120, 100]
/** What index.css leaves of any transition under reduced effects or reduced motion. */
const NO_TRANSITIONS = { transitionProperty: "all", transitionDuration: "0s", transitionDelay: "0s" }
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function Sheet({ dismiss, press }: { dismiss: () => void; press: () => void }) {
  const [open, setOpen] = useState(true)
  const drag = useDragToDismiss<HTMLElement>({ axis: "x", direction: -1, onDismiss: () => { dismiss(); setOpen(false) } })
  if (!open) return <button onClick={() => setOpen(true)}>Open</button>
  return <aside ref={drag.target} data-testid="sheet">
    <div {...drag.surface} data-testid="surface"><button onClick={press}>Row</button></div>
  </aside>
}

async function mount() {
  const dismiss = mock(() => undefined)
  const press = mock(() => undefined)
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(<Sheet dismiss={dismiss} press={press} />))
  sized()
  return { dismiss, press }
}

const sized = () => Object.defineProperty(sheet(), "clientWidth", { value: WIDTH })

const sheet = () => document.querySelector<HTMLElement>('[data-testid="sheet"]')!
const opener = () => document.querySelector("button")!
const row = () => document.querySelector("button")!
const onRow = (init?: PointerEventInit): Finger => ({ target: row(), init })
const across = (xs: number[]): At[] => xs.map(x => [x, Y])
const translated = (x: number) => `translateX(${x}px)`

test("a drag past the threshold slides the sheet out, then dismisses it with its closing animation off", async () => {
  const { dismiss } = await mount()
  await hold(across(LEFT), onRow())
  expect(sheet().style.transform).toBe(translated(-139))
  expect(sheet().style.transition).toBe("none")

  await lift([100, Y], onRow())
  expect(sheet().style.transform).toBe(translated(-WIDTH))
  expect(dismiss).not.toHaveBeenCalled()
  const leaving = sheet()
  await settled(leaving)
  expect(leaving.style.animation).toBe("none")
  expect(dismiss).toHaveBeenCalledTimes(1)
})

test("a sheet opened again after a drag dismissed it drags away again from where it rests", async () => {
  const { dismiss } = await mount()
  await drag(across(LEFT), onRow())
  await settled(sheet())
  await act(async () => opener().click())
  sized()

  await hold(across(LEFT), onRow())
  expect(sheet().style.transform).toBe(translated(-139))
  await lift([100, Y], onRow())
  await settled(sheet())
  expect(dismiss).toHaveBeenCalledTimes(2)
})

test("a short, slow drag springs back, and the click it ends with does nothing", async () => {
  const { dismiss, press } = await mount()
  await drag(across([250, 239, 235, 231, 227]), onRow())
  expect(sheet().style.transform).toBe("")
  await settled(sheet())

  expect(sheet().style.transition).toBe("")
  expect(dismiss).not.toHaveBeenCalled()
  await tap(row())
  expect(press).not.toHaveBeenCalled()
  await tap(row())
  expect(press).toHaveBeenCalledTimes(1)
})

test("a key's click after a drag that lifted with none goes through", async () => {
  const { press } = await mount()
  await drag(across([250, 239, 235, 231, 227]), onRow())
  await settled(sheet())

  await act(async () => row().click())
  expect(press).toHaveBeenCalledTimes(1)
})

test("a short flick dismisses", async () => {
  const { dismiss } = await mount()
  await drag(across([250, 239, 220, 180]), onRow())
  await settled(sheet())
  expect(dismiss).toHaveBeenCalledTimes(1)
})

test("a drag the other way stretches and springs back", async () => {
  const { dismiss } = await mount()
  await hold(across([100, 111, 200]), onRow())
  expect(sheet().style.transform).toBe(translated(rubberBand(89, WIDTH)))

  await lift([200, Y], onRow())
  await settled(sheet())
  expect(sheet().style.transform).toBe("")
  expect(dismiss).not.toHaveBeenCalled()
})

test.each<[string, number[], number]>([
  ["a drag past the threshold dismisses", LEFT, 1],
  ["a short, slow drag springs back", [250, 239, 235, 231, 227], 0],
])("with transitions taken away, as reduced motion does, %s without waiting for one", async (_, xs, dismissals) => {
  const computed = globalThis.getComputedStyle
  const style = spyOn(globalThis, "getComputedStyle").mockImplementation((element, pseudo) =>
    element === sheet() ? NO_TRANSITIONS as unknown as CSSStyleDeclaration : computed(element, pseudo))
  try {
    const { dismiss } = await mount()
    await drag(across(xs), onRow())
    expect(dismiss).toHaveBeenCalledTimes(dismissals)
    if (!dismissals) expect(sheet().style.transform).toBe("")
  } finally {
    style.mockRestore()
  }
})

test.each<[string, At[], PointerEventInit]>([
  ["a mostly downward move", [[250, Y], [248, Y + 20], [100, Y + 30]], {}],
  ["a mouse", across(LEFT), { pointerType: "mouse" }],
])("%s leaves the sheet alone", async (_, points, init) => {
  const { dismiss, press } = await mount()
  await drag(points, onRow(init))

  expect(sheet().style.transform).toBe("")
  expect(dismiss).not.toHaveBeenCalled()
  await tap(row())
  expect(press).toHaveBeenCalledTimes(1)
})
