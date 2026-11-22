import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CiteSelection } from "#web/chat/cite"
import { CITE_LABEL } from "@/chat/cite-words"
import { seated } from "#web/test/seat"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const SESSION = "session"
const QUOTE = "a line worth citing"
const SCROLLS = 3
const mounted: Root[] = []

afterEach(() => {
  mock.restore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.getSelection()?.removeAllRanges()
  document.body.replaceChildren()
})

function render() {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(seated(<CiteSelection sessionId={SESSION} />)))
}

const nextFrame = () => act(() => new Promise<void>(done => requestAnimationFrame(() => done())))

async function scroll() {
  for (let step = 0; step < SCROLLS; step++) {
    document.body.dispatchEvent(new Event("scroll"))
    await nextFrame()
  }
}

const offer = () => [...document.querySelectorAll("button")].find(button => button.textContent?.includes(CITE_LABEL)) ?? null

test("scrolling with nothing to cite reads no selection", async () => {
  render()
  const selections = spyOn(document, "getSelection")

  await scroll()

  expect(selections).not.toHaveBeenCalled()
})

test("a shown offer follows a scroll", async () => {
  const source = document.body.appendChild(document.createElement("p"))
  source.dataset.cite = "notes.md"
  source.textContent = QUOTE
  render()
  document.getSelection()!.selectAllChildren(source)
  document.dispatchEvent(new Event("selectionchange"))
  await nextFrame()
  expect(offer()).not.toBeNull()
  const selections = spyOn(document, "getSelection")

  await scroll()

  expect(selections).toHaveBeenCalledTimes(SCROLLS)
  expect(offer()).not.toBeNull()
})
