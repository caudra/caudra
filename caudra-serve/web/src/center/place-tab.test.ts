import { afterEach, expect, test } from "bun:test"

import { placeTab, TAB_RELOADED } from "./place-tab"

function slot() {
  return document.body.appendChild(document.createElement("div"))
}

function heard(content: HTMLElement) {
  const events: string[] = []
  content.addEventListener(TAB_RELOADED, (event) => events.push(event.type))
  return events
}

afterEach(() => document.body.replaceChildren())

test("a tab placed for the first time reloads nothing", () => {
  const content = document.createElement("div")
  const events = heard(content)

  placeTab(slot(), content)

  expect(events).toEqual([])
})

test("a browser that cannot move nodes reloads the tab's frames and says so", () => {
  const content = document.createElement("div")
  const events = heard(content)
  placeTab(slot(), content)
  const next = slot()
  Object.defineProperty(next, "moveBefore", { value: undefined })

  placeTab(next, content)

  expect(content.parentElement).toBe(next)
  expect(events).toEqual([TAB_RELOADED])
})

test("a browser that moves nodes keeps the tab's frames", () => {
  const content = document.createElement("div")
  const events = heard(content)
  placeTab(slot(), content)
  const next = slot()
  Object.defineProperty(next, "moveBefore", { value: (node: Node) => next.appendChild(node) })

  placeTab(next, content)

  expect(content.parentElement).toBe(next)
  expect(events).toEqual([])
})

test("a tab whose pane left the page reloads even where nodes can move", () => {
  const content = document.createElement("div")
  const events = heard(content)
  const first = slot()
  placeTab(first, content)
  first.remove()
  const next = slot()
  Object.defineProperty(next, "moveBefore", { value: (node: Node) => next.appendChild(node) })

  placeTab(next, content)

  expect(events).toEqual([TAB_RELOADED])
})
