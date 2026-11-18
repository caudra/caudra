import { afterEach, beforeEach, expect, spyOn, test } from "bun:test"
import { act, useState } from "react"
import HtmlMarkdown from "#web/chat/html-markdown"
import { tabId } from "@/center/model"
import { IntegrationContentProvider } from "./content"
import { MarkdownTextarea } from "./markdown-textarea"
import { COMPLETION_DELAY_MS, COMPLETION_LIMIT } from "./completion"
import { cleanup, CONNECTION, DESCRIPTOR, HOST, mount, REPO } from "./testing"
import type { Capabilities } from "@/integrations/schema"

const CAPABILITIES: Capabilities = { ...DESCRIPTOR.capabilities, mentions: true, reference_sigils: [{ sigil: "#", kinds: ["issue", "change_request"] }, { sigil: "!", kinds: ["change_request"] }], autolinks: [{ form: "number", sigil: "#", kinds: ["issue", "change_request"], url: "https://{host}/{repo}/issues/{number}" }] }
const TITLE = "Fix reconnect"
const REFERENCE = { kind: "change_request", number: 7, title: TITLE, state: "open", draft: false, url: `https://${HOST}/${REPO}/review/7` }
const nativeSetTimeout = globalThis.setTimeout
const nativeClearTimeout = globalThis.clearTimeout
const timers = new Map<number, () => void>()
let nextTimer = -1
let setSpy: ReturnType<typeof spyOn>
let clearSpy: ReturnType<typeof spyOn>
beforeEach(() => {
  setSpy = spyOn(globalThis, "setTimeout").mockImplementation(((handler: (...args: unknown[]) => void, delay?: number, ...args: unknown[]) => {
    if (delay !== COMPLETION_DELAY_MS) return nativeSetTimeout(handler, delay, ...args)
    const id = nextTimer--
    timers.set(id, () => { if (typeof handler === "function") handler(...args) })
    return id as unknown as ReturnType<typeof setTimeout>
  }) as typeof setTimeout)
  clearSpy = spyOn(globalThis, "clearTimeout").mockImplementation(id => {
    if (timers.delete(Number(id))) return
    nativeClearTimeout(id as ReturnType<typeof setTimeout>)
  })
})
afterEach(() => { cleanup(); timers.clear(); setSpy.mockRestore(); clearSpy.mockRestore() })
const flush = () => act(async () => { const callbacks = [...timers.values()]; timers.clear(); callbacks.forEach(callback => callback()) })
const textarea = () => document.querySelector("textarea")!
const options = () => [...document.querySelectorAll<HTMLElement>('[role="option"]')]
async function type(value: string) {
  await act(async () => {
    const input = textarea()
    input.focus()
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, value)
    input.setSelectionRange(value.length, value.length)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}
const key = (key: string, isComposing = false) => act(async () => { textarea().dispatchEvent(new KeyboardEvent("keydown", { key, isComposing, bubbles: true, cancelable: true })) })
function Editor({ capabilities = CAPABILITIES }: { capabilities?: Capabilities }) {
  const [value, setValue] = useState("")
  return <IntegrationContentProvider host={HOST} repo={REPO} capabilities={capabilities}><MarkdownTextarea aria-label="Comment" value={value} onValueChange={setValue} /></IntegrationContentProvider>
}

test("autocomplete debounces and caps references, navigates with arrows and accepts with Enter or Tab", async () => {
  const calls: URL[] = []
  await mount(<Editor />, async path => {
    calls.push(new URL(path, "http://localhost"))
    return Response.json({ items: Array.from({ length: 10 }, (_, index) => ({ ...REFERENCE, number: 7 + index, draft: index === 1 })) })
  })
  await type("See #")
  await type("See #7")
  expect(calls).toHaveLength(0)
  expect(timers.size).toBe(1)
  await flush()
  expect(calls[0]?.searchParams.get("query")).toBe("7")
  expect(calls[0]?.searchParams.get("repo")).toBe(REPO)
  expect(options()).toHaveLength(COMPLETION_LIMIT)
  expect(options()[1]?.textContent).toContain("draft")
  await key("ArrowDown"); await key("Enter")
  expect(textarea().value).toBe("See #8 ")
  expect(textarea().selectionStart).toBe(textarea().value.length)
  expect(options()).toHaveLength(0)
  await type("!"); await flush(); await key("Tab")
  expect(textarea().value).toBe("!7 ")
})

test("mentions insert logins, Escape dismisses, and IME neither queries nor accepts", async () => {
  const calls: URL[] = []
  await mount(<Editor />, async path => { calls.push(new URL(path, "http://localhost")); return Response.json({ items: [{ login: "charles", name: "Charles", team: false }] }) })
  await type("@char"); await flush()
  expect(calls[0]?.pathname).toBe("/api/integrations/mentions")
  await key("Enter", true)
  expect(textarea().value).toBe("@char")
  await key("Escape")
  expect(options()).toHaveLength(0)
  await type("@charl"); await flush(); await key("Enter")
  expect(textarea().value).toBe("@charles ")
  await act(async () => textarea().dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true })))
  await type("@ch"); await flush()
  expect(calls).toHaveLength(2)
  await act(async () => textarea().dispatchEvent(new CompositionEvent("compositionend", { bubbles: true })))
  await flush()
  expect(calls).toHaveLength(3)
})

test("capabilities gate autocomplete and late results never replace a newer query", async () => {
  let finish!: (response: Response) => void
  const { container } = await mount(<Editor />, async () => new Promise(resolve => { finish = resolve }))
  await type("#7"); await flush()
  await type("plain text")
  await act(async () => finish(Response.json({ items: [REFERENCE] })))
  expect(container.querySelector('[role="listbox"]')).toBeNull()
  cleanup()
  const calls: string[] = []
  await mount(<Editor capabilities={DESCRIPTOR.capabilities} />, async path => { calls.push(path); return Response.json({ items: [] }) })
  await type("#7 @char !7"); await flush()
  expect(calls).toHaveLength(0)
})

test.each(["See #7", `[Request](${REFERENCE.url})`])("a confirmed request link opens a center tab while modifiers stay native: %s", async text => {
  const { store } = await mount(<IntegrationContentProvider host={HOST} repo={REPO} capabilities={CAPABILITIES}><HtmlMarkdown text={text} prefix="links" /></IntegrationContentProvider>, async () => Response.json({ items: [REFERENCE] }))
  await act(async () => store.setState({ integrations: { connections: [CONNECTION], integrations: [DESCRIPTOR] } }))
  const anchor = document.querySelector("a")!
  const modified = new MouseEvent("click", { ctrlKey: true, bubbles: true, cancelable: true })
  let intercepted = true
  document.addEventListener("click", event => { intercepted = event.defaultPrevented; event.preventDefault() }, { once: true })
  await act(async () => anchor.dispatchEvent(modified))
  expect(intercepted).toBe(false)
  const click = new MouseEvent("click", { bubbles: true, cancelable: true })
  await act(async () => anchor.dispatchEvent(click))
  expect(click.defaultPrevented).toBe(true)
  expect(store.getState().center.tabs[tabId({ kind: "change-request", host: HOST, repo: REPO, number: 7 })]).toMatchObject({ kind: "change-request", number: 7 })
})
