import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot } from "react-dom/client"

import type { CenterTab } from "@/center/model"
import { leaveNeedsAsking, useLeaveGuard } from "#web/components/leave-guard"
import { EMPTY_DRAFT } from "@/composer/draft"
import { SELF_NODE } from "@/lib/node"
import { StoreContext, type AppStore } from "@/store"

const SESSION = "open-session"
const OTHER = "other-session"
const TERMINAL: CenterTab = { kind: "terminal", id: 1, node: SELF_NODE }
const CHAT: CenterTab = { kind: "chat", session: SESSION, node: SELF_NODE }
const OTHER_CHAT: CenterTab = { kind: "chat", session: OTHER, node: SELF_NODE }
const INCOGNITO: CenterTab = { kind: "incognito", id: "private" }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => document.body.replaceChildren())

function state({ drafts = {}, tabs = [CHAT] }: { drafts?: Record<string, string>; tabs?: CenterTab[] } = {}) {
  return {
    drafts: Object.fromEntries(Object.entries(drafts).map(([id, text]) => [id, { ...EMPTY_DRAFT, text }])),
    center: { tabs: Object.fromEntries(tabs.map((tab, index) => [`tab-${index}`, tab])) },
  }
}

function focusedField(tag: "input" | "textarea", value: string, parent: Element = document.body) {
  const element = document.createElement(tag)
  element.value = value
  parent.append(element)
  element.focus()
  return element
}

function terminalScreen() {
  const screen = document.createElement("div")
  screen.className = "xterm"
  document.body.append(screen)
  return screen
}

test.each([
  ["a chat tab's session has an unsent prompt", () => leaveNeedsAsking(state({ drafts: { [SESSION]: "half a thought" } }), null), true],
  ["a chat beside it has one", () => leaveNeedsAsking(state({ drafts: { [OTHER]: "half a thought" }, tabs: [CHAT, OTHER_CHAT] }), null), true],
  ["only a session with no tab has a prompt", () => leaveNeedsAsking(state({ drafts: { [OTHER]: "saved for later" } }), null), false],
  ["the open session's prompt is blank", () => leaveNeedsAsking(state({ drafts: { [SESSION]: "  " } }), null), false],
  ["a terminal tab is open", () => leaveNeedsAsking(state({ tabs: [CHAT, TERMINAL] }), null), true],
  ["an incognito chat is open", () => leaveNeedsAsking(state({ tabs: [CHAT, INCOGNITO] }), null), true],
  ["the focused field holds text", () => leaveNeedsAsking(state(), focusedField("input", "query")), true],
  ["the focused field is empty", () => leaveNeedsAsking(state(), focusedField("textarea", "")), false],
  ["a read-only field holds text", () => leaveNeedsAsking(state(), Object.assign(focusedField("input", "fixed"), { readOnly: true })), false],
  ["a terminal's hidden input holds text", () => leaveNeedsAsking(state(), focusedField("textarea", "ls", terminalScreen())), false],
  ["nothing would go", () => leaveNeedsAsking(state(), document.body), false],
] as const)("leaving asks first when %s", (_, asks, expected) => {
  expect(asks()).toBe(expected)
})

test("the guard has the browser ask before an unload that would lose work, and only then", async () => {
  let shown = state()
  const flush = mock(() => {})
  const store = { getState: () => ({ ...shown, untitled: { flush } }) } as unknown as AppStore
  function Guard() {
    useLeaveGuard()
    return null
  }
  const root = createRoot(document.createElement("div"))
  await act(async () =>
    root.render(
      <StoreContext.Provider value={store}>
        <Guard />
      </StoreContext.Provider>
    )
  )
  const unload = () => {
    const event = new Event("beforeunload", { cancelable: true })
    window.dispatchEvent(event)
    return event.defaultPrevented
  }

  const calm = unload()
  shown = state({ tabs: [TERMINAL] })
  const asked = unload()
  window.dispatchEvent(new Event("pagehide"))
  act(() => root.unmount())
  window.dispatchEvent(new Event("pagehide"))

  expect(flush).toHaveBeenCalledTimes(1)
  expect([calm, asked, unload()]).toEqual([false, true, false])
})
