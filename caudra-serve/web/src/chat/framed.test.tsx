import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { useFramed, type Source } from "@/chat/framed"

const FIRST = "first"
const NEXT = "next"
const frames: FrameRequestCallback[] = []
const mounted: Root[] = []

beforeEach(() => {
  spyOn(globalThis, "requestAnimationFrame").mockImplementation((callback) => frames.push(callback))
  spyOn(globalThis, "cancelAnimationFrame").mockImplementation(() => undefined)
})

afterEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  frames.length = 0
  mock.restore()
})

function store(value: string): Source<string> & { set: (next: string) => void } {
  const heard = new Set<() => void>()
  return {
    get: () => value,
    subscribe: (listener) => {
      heard.add(listener)
      return () => heard.delete(listener)
    },
    set: (next) => {
      value = next
      for (const listener of heard) listener()
    },
  }
}

function Reader({ source }: { source: Source<string> }) {
  return <p>{useFramed(source, (state) => state ?? "", "reader")}</p>
}

test("a value read in a frame draws before the frame goes on to lay the page out", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  const source = store(FIRST)
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<Reader source={source} />))
  frames.splice(0).forEach((frame) => frame(0))
  globalThis.IS_REACT_ACT_ENVIRONMENT = false

  source.set(NEXT)
  frames.splice(0).forEach((frame) => frame(0))
  await Promise.resolve()

  expect(document.body.textContent).toBe(NEXT)
})
