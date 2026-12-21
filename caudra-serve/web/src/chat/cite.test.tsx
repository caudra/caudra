import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CiteSelection } from "#web/chat/cite"
import { editorSelectionContext, selectedContext, UNCITED, watchEditorSelection } from "#web/chat/cite-source"
import { CITE_LABEL } from "@/chat/cite-words"
import { seated } from "#web/test/seat"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const SESSION = "session"
const QUOTE = "a line worth citing"
const SCROLLS = 3
const OWN_LABEL = "app standup@a1b2c3:app.ts:2"
const mounted: Root[] = []

afterEach(() => {
  mock.restore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.getSelection()?.removeAllRanges()
  document.body.replaceChildren()
})

/** A chat's offer beside `beside`, as a chat pane holds its messages. */
function render(beside?: ReactNode) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(seated(<>{beside}<CiteSelection sessionId={SESSION} /></>)))
}

async function selectSource() {
  document.getSelection()!.selectAllChildren(document.querySelector("[data-cite]")!)
  document.dispatchEvent(new Event("selectionchange"))
  await nextFrame()
}

const nextFrame = () => act(() => new Promise<void>(done => requestAnimationFrame(() => done())))

async function scroll() {
  for (let step = 0; step < SCROLLS; step++) {
    document.body.dispatchEvent(new Event("scroll"))
    await nextFrame()
  }
}

const offers = () => [...document.querySelectorAll("button")].filter(button => button.textContent?.includes(CITE_LABEL))
const offer = () => offers()[0] ?? null
const source = <p data-cite="notes.md">{QUOTE}</p>

test("scrolling with nothing to cite reads no selection", async () => {
  render()
  const selections = spyOn(document, "getSelection")

  await scroll()

  expect(selections).not.toHaveBeenCalled()
})

test("a shown offer follows a scroll", async () => {
  render(source)
  await selectSource()
  expect(offer()).not.toBeNull()
  const selections = spyOn(document, "getSelection")

  await scroll()

  expect(selections).toHaveBeenCalledTimes(SCROLLS)
  expect(offer()).not.toBeNull()
})

test("only the chat beside a selection offers to cite it, not one kept open behind another", async () => {
  render(source)
  render()

  await selectSource()

  expect(offers()).toHaveLength(1)
})

test("a conversation marked uncited offers nothing to cite", async () => {
  render(<div {...{ [UNCITED]: "" }}>{source}</div>)

  await selectSource()

  expect(offers()).toEqual([])
  expect(selectedContext()).toBeNull()
})

test("an editor that cites its own way names what the composer quotes, from the page's selection or the editor's", () => {
  const host = document.body.appendChild(document.createElement("div"))
  host.dataset.cite = "app.ts"
  host.textContent = QUOTE
  const own = { label: OWN_LABEL, text: QUOTE }
  const unwatch = watchEditorSelection(host, () => ({ text: QUOTE, from: 2, to: 2 }), () => own)
  document.getSelection()!.selectAllChildren(host)

  expect(selectedContext()).toEqual(own)
  expect(editorSelectionContext(document.body)).toEqual(own)
  unwatch()
})
