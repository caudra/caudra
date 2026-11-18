import { afterEach, expect, jest, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { LONG_PRESS_MS, useLongPress } from "#web/lib/long-press"
import { hold, lift, tap, touch, type At } from "#web/test/touch"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const AT: At = [100, 100]
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function Row({ menu, press }: { menu: () => void; press: () => void }) {
  return <div {...useLongPress(menu)}><button onClick={press}>Row</button><input aria-label="Title" /></div>
}

async function mount() {
  jest.useFakeTimers()
  const menu = mock(() => undefined)
  const press = mock(() => undefined)
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<Row menu={menu} press={press} />))
  return { menu, press }
}

const row = () => document.querySelector("button")!
const wait = (ms: number) => act(async () => jest.advanceTimersByTime(ms))
const field = () => document.querySelector("input")!

test("a finger resting on the row opens its menu, and the click it lifts with does nothing", async () => {
  const { menu, press } = await mount()
  await hold([AT], { target: row() })
  await wait(LONG_PRESS_MS - 1)
  expect(menu).not.toHaveBeenCalled()
  await wait(1)
  expect(menu).toHaveBeenCalledTimes(1)

  await lift(AT, { target: row() })
  await tap(row())
  expect(press).not.toHaveBeenCalled()
  await tap(row())
  expect(press).toHaveBeenCalledTimes(1)
})

test("a key's click after a press that lifted with none goes through", async () => {
  const { press } = await mount()
  await hold([AT], { target: row() })
  await wait(LONG_PRESS_MS)
  await lift(AT, { target: row() })

  await act(async () => row().click())
  expect(press).toHaveBeenCalledTimes(1)
})

test.each<[string, () => Promise<void>]>([
  ["lifted early", () => lift(AT, { target: row() })],
  ["that scrolls", () => act(async () => touch("pointermove", [AT[0], AT[1] + 20], { target: row() }))],
  ["joined by a second finger", () => act(async () => touch("pointerdown", AT, { target: row(), init: { pointerId: 2, isPrimary: false } }))],
])("a finger %s opens no menu", async (_, interrupt) => {
  const { menu } = await mount()
  await hold([AT], { target: row() })
  await interrupt()
  await wait(LONG_PRESS_MS)
  expect(menu).not.toHaveBeenCalled()
})

test("a finger held in a text field opens no menu", async () => {
  const { menu } = await mount()
  await hold([AT], { target: field() })
  await wait(LONG_PRESS_MS)
  expect(menu).not.toHaveBeenCalled()
})

test("a mouse held down opens no menu, and its click goes through", async () => {
  const { menu, press } = await mount()
  await hold([AT], { target: row(), init: { pointerType: "mouse" } })
  await wait(LONG_PRESS_MS)
  expect(menu).not.toHaveBeenCalled()
  await tap(row())
  expect(press).toHaveBeenCalledTimes(1)
})
