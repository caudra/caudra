import { afterEach, describe, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { BoundedText } from "#web/chat/show-more"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const VIEW_PX = 100
const LINE_PX = 20
const CLASS = "tool-tail"

let root: Root | null = null

/** A pre that is `VIEW_PX` tall and `LINE_PX` per line of its text, scrolled where it was put. */
function measured(pre: HTMLPreElement) {
  Object.defineProperty(pre, "clientHeight", { configurable: true, get: () => VIEW_PX })
  Object.defineProperty(pre, "scrollHeight", { configurable: true, get: () => (pre.textContent ?? "").split("\n").length * LINE_PX })
  Object.defineProperty(pre, "scrollTop", { configurable: true, writable: true, value: 0 })
}

function lines(count: number): string {
  return Array.from({ length: count }, (_, index) => `line ${index}`).join("\n")
}

async function mount(text: string, live: boolean): Promise<HTMLPreElement> {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  await act(async () => root!.render(<BoundedText text={text} className={CLASS} live={live} />))
  const pre = container.querySelector("pre")!
  measured(pre)
  return pre
}

const show = (text: string, live: boolean) => act(async () => root!.render(<BoundedText text={text} className={CLASS} live={live} />))

async function scrollTo(pre: HTMLPreElement, top: number) {
  pre.scrollTop = top
  await act(async () => pre.dispatchEvent(new Event("scroll")))
}

const end = (pre: HTMLPreElement) => pre.scrollHeight - pre.clientHeight

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

describe("a box whose text grows while live", () => {
  test("keeps its end in view", async () => {
    const pre = await mount(lines(10), true)
    await show(lines(20), true)
    expect(pre.scrollTop).toBe(pre.scrollHeight)
  })

  test("stays where the reader scrolled it back, and follows again once they reach the end", async () => {
    const pre = await mount(lines(10), true)
    await show(lines(20), true)
    await scrollTo(pre, 0)
    await show(lines(30), true)
    expect(pre.scrollTop).toBe(0)

    await scrollTo(pre, end(pre))
    await show(lines(40), true)
    expect(pre.scrollTop).toBe(pre.scrollHeight)
  })

  test("a settled box is left at its start", async () => {
    const pre = await mount(lines(10), false)
    await show(lines(20), false)
    expect(pre.scrollTop).toBe(0)
  })

  test.each([true, false])("the last chunk settles with the reader following: %p", async (following) => {
    const pre = await mount(lines(10), true)
    await scrollTo(pre, following ? end(pre) : 0)
    await show(lines(20), false)
    expect(pre.scrollTop).toBe(following ? pre.scrollHeight : 0)
  })
})
