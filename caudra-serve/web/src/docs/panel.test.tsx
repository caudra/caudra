import { afterEach, expect, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type MouseEvent, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { DOCS_PATH, type DocsContents, type DocsFound, type DocsPage } from "@/docs/api"
import { HelpButton } from "#web/docs/help-button"
import { followDocsLink } from "#web/docs/links"
import DocsPanel, { NO_SECTIONS, SIGN_IN } from "#web/docs/panel"
import { appRouter, usePanel } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"

const SETTLE_TIMEOUT_MS = 2000
const SEARCHED = "devic"
const SERVE: DocsPage = {
  slug: "serve",
  title: "Web UI",
  description: "Caudra in a browser.",
  group: "Guides",
  markdown: [
    "# Web UI",
    "",
    "See [modes](https://caudra.ai/docs/permissions/#modes).",
    "",
    "## Devices",
    "",
    "Each signed-in browser.",
  ].join("\n"),
  headings: [
    { level: 1, title: "Web UI", anchor: "web-ui", line: 0 },
    { level: 2, title: "Devices", anchor: "devices", line: 4 },
  ],
}
const PERMISSIONS: DocsPage = {
  slug: "permissions",
  title: "Permissions",
  description: "What runs without asking.",
  group: "Guides",
  markdown: ["# Permissions", "", "Rules first.", "", "## Modes", "", "Ask, auto and plan."].join("\n"),
  headings: [
    { level: 1, title: "Permissions", anchor: "permissions", line: 0 },
    { level: 2, title: "Modes", anchor: "modes", line: 4 },
  ],
}
const BROWSER: DocsPage = {
  slug: "serve/browser",
  title: "Built-in browser",
  description: "A browser inside the web UI.",
  group: "Guides",
  markdown: ["# Built-in browser", "", "Tabs the agent drives."].join("\n"),
  headings: [{ level: 1, title: "Built-in browser", anchor: "built-in-browser", line: 0 }],
}
const DEVICES: DocsPage = {
  slug: "serve/sign-in",
  title: "Sign-in and devices",
  description: "Browsers signed in to the server.",
  group: "Guides",
  markdown: ["# Sign-in and devices", "", "## Devices", "", "Each browser you signed in."].join("\n"),
  headings: [
    { level: 1, title: "Sign-in and devices", anchor: "sign-in-and-devices", line: 0 },
    { level: 2, title: "Devices", anchor: "devices", line: 2 },
  ],
}
const PAGES = [SERVE, DEVICES, BROWSER, PERMISSIONS]
const CONTENTS: DocsContents = {
  version: "0.2.0",
  groups: [
    {
      label: "Guides",
      pages: PAGES.map(({ slug, title, description }) => ({
        slug,
        parent: slug.includes("/") ? slug.split("/")[0]! : null,
        title,
        description,
      })),
    },
  ],
}
const FOUND: DocsFound = {
  matched: 1,
  corrections: [{ typed: SEARCHED, used: "device" }],
  hits: [
    {
      page: "serve",
      pageTitle: "Web UI",
      anchor: "devices",
      title: "Devices",
      snippet: [
        { text: "Each signed-in ", matched: false },
        { text: "browser", matched: true },
      ],
    },
  ],
}
const NOTHING_FOUND: DocsFound = { matched: 0, corrections: [], hits: [] }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const realFetch = globalThis.fetch
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  globalThis.fetch = realFetch
})

/** The server's manual: its contents, three pages and one search answer.
 * Anything else, such as the event stream, never answers. */
async function serveDocs(path: string): Promise<Response> {
  if (path === DOCS_PATH) return Response.json(CONTENTS)
  if (path.startsWith(`${DOCS_PATH}/search?`)) return Response.json(path.includes("nothing") ? NOTHING_FOUND : FOUND)
  const page = PAGES.find((page) => path === `${DOCS_PATH}/pages/${encodeURIComponent(page.slug)}`)
  return page ? Response.json(page) : new Promise(() => undefined)
}

async function mount(children: ReactNode, connection: "online" | "signed-out" = "online", at = "/") {
  globalThis.fetch = serveDocs as typeof globalThis.fetch
  const store: AppStore = createAppStore({
    fetch: serveDocs,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection })
  const router = appRouter(createMemoryHistory({ initialEntries: [at] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <TooltipProvider>{children}</TooltipProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { store, router }
}

const shown = () => document.body.textContent ?? ""

async function settled(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
  }
}

function button(label: string, within = "body"): HTMLButtonElement {
  const found = [...document.querySelectorAll<HTMLButtonElement>(`${within} button`)].find(
    (button) => button.textContent === label || button.getAttribute("aria-label") === label
  )
  if (!found) throw new Error(`no ${label} button`)
  return found
}

async function click(element: HTMLElement) {
  await act(async () => element.click())
}

function search(words: string) {
  const field = document.querySelector<HTMLInputElement>('[aria-label="Search the docs"]')!
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, words)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

test("the reader follows a docs link, then steps back and forward through the places read", async () => {
  const { store, router } = await mount(<DocsPanel />)
  await settled(() => shown().includes("Caudra docs"))

  await click(button("Web UI", 'nav[aria-label="Docs contents"]'))
  await settled(() => shown().includes("Each signed-in browser."))
  await click(document.querySelector<HTMLAnchorElement>('[data-testid="docs-reader"] a')!)
  await settled(() => shown().includes("Ask, auto and plan."))
  expect(store.getState().docsPlace).toEqual({ doc: "permissions", section: "modes" })
  expect(router.state.location.search).toMatchObject({ panel: "docs", doc: "permissions", section: "modes" })

  await click(button("Back"))
  await settled(() => shown().includes("Each signed-in browser."))
  expect(store.getState().docsPlace).toEqual({ doc: "serve", section: null })
  await click(button("Forward"))
  await settled(() => shown().includes("Ask, auto and plan."))
  expect(store.getState().docsForward).toEqual([])
})

test("a subpage opens from the contents by its nested slug", async () => {
  const { store, router } = await mount(<DocsPanel />)
  await settled(() => shown().includes("Caudra docs"))

  await click(button("Built-in browser", 'nav[aria-label="Docs contents"]'))
  await settled(() => shown().includes("Tabs the agent drives."))

  expect(store.getState().docsPlace).toEqual({ doc: "serve/browser", section: null })
  expect(router.state.location.search).toMatchObject({ panel: "docs", doc: "serve/browser" })
})

/** Lays the open page out as a browser would, scrolled so that `reading`
 * starts just below the reader's top and the sections before it above. */
function scrollTo(reading: string) {
  const reader = document.querySelector<HTMLElement>('[data-testid="docs-reader"]')!
  for (const [name, value] of Object.entries({ scrollTop: 200, clientHeight: 300, scrollHeight: 2000 })) {
    Object.defineProperty(reader, name, { configurable: true, value })
  }
  reader.getBoundingClientRect = () => new DOMRect(0, 0, 400, 300)
  const sections = [...reader.querySelectorAll<HTMLElement>("[data-docs-anchor]")]
  const at = sections.findIndex((section) => section.dataset.docsAnchor === reading)
  sections.forEach((section, index) => {
    section.getBoundingClientRect = () => new DOMRect(0, (index - at) * 200 + 8, 400, 200)
  })
  reader.dispatchEvent(new Event("scroll"))
}

test("scrolling to a section makes it the place, without a Back step or a scroll of its own", async () => {
  const { store, router } = await mount(<DocsPanel />)
  await settled(() => shown().includes("Caudra docs"))
  await click(button("Web UI", 'nav[aria-label="Docs contents"]'))
  await settled(() => shown().includes("Each signed-in browser."))
  const back = store.getState().docsBack
  const scrollIntoView = spyOn(Element.prototype, "scrollIntoView").mockImplementation(() => undefined)
  let scrolledIntoView: number
  try {
    scrollTo("devices")
    await settled(() => store.getState().docsPlace.section === "devices")
    expect(document.querySelector('[data-testid="docs-place"]')!.textContent).toBe("Web UI › Devices")
    expect(document.querySelector('nav[aria-label="Docs contents"] [aria-current="location"]')!.textContent).toBe("Devices")
    expect(router.state.location.search.section).toBeUndefined()
    await settled(() => router.state.location.search.section === "devices")
  } finally {
    scrolledIntoView = scrollIntoView.mock.calls.length
    scrollIntoView.mockRestore()
  }

  expect(store.getState().docsBack).toBe(back)
  expect(scrolledIntoView).toBe(0)
  expect(router.state.location.search).toMatchObject({ panel: "docs", doc: "serve", section: "devices" })
})

test("opening another page mid-scroll is not undone by the section scrolling reached", async () => {
  const { store, router } = await mount(<DocsPanel />)
  await settled(() => shown().includes("Caudra docs"))
  await click(button("Web UI", 'nav[aria-label="Docs contents"]'))
  await settled(() => shown().includes("Each signed-in browser."))
  scrollTo("devices")
  await settled(() => store.getState().docsPlace.section === "devices")
  await click(button("Permissions", 'nav[aria-label="Docs contents"]'))
  await settled(() => shown().includes("Rules first."))

  expect(store.getState().docsPlace).toEqual({ doc: "permissions", section: null })
  expect(router.state.location.search).toMatchObject({ doc: "permissions" })
  expect(router.state.location.search.section).toBeUndefined()
})

/** The Docs panel while the link names it, as the workspace shows it. */
function WhileOpen() {
  const { panel } = usePanel()
  return panel === "docs" ? <DocsPanel /> : null
}

test("closing the panel mid-scroll keeps the section in the link without reopening it", async () => {
  const { store, router } = await mount(<WhileOpen />)
  await act(async () => router.navigate({ to: "/", search: { panel: "docs", doc: "serve" } }))
  await settled(() => shown().includes("Each signed-in browser."))
  scrollTo("devices")
  await settled(() => store.getState().docsPlace.section === "devices")
  await act(async () => router.navigate({ to: "/", search: (previous) => ({ ...previous, panel: "chat" }), replace: true }))

  expect(router.state.location.search).toMatchObject({ panel: "chat", doc: "serve", section: "devices" })
  expect(document.querySelector('[data-testid="docs-panel"]')).toBeNull()
})

test("a section's link button copies its address on the site", async () => {
  const copied: string[] = []
  const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard")
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: async (text: string) => void copied.push(text) },
  })
  try {
    await mount(<DocsPanel />)
    await settled(() => shown().includes("Caudra docs"))
    await click(button("Web UI", 'nav[aria-label="Docs contents"]'))
    await settled(() => shown().includes("Each signed-in browser."))
    await click(button("Copy link to Devices"))
    await click(button("Copy link to Web UI"))
  } finally {
    if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard)
    else delete (navigator as { clipboard?: Clipboard }).clipboard
  }

  expect(copied).toEqual(["https://caudra.ai/docs/serve/#devices", "https://caudra.ai/docs/serve/"])
})

test("a search marks the words it found, says what it corrected, and opens the section chosen", async () => {
  const { store } = await mount(<DocsPanel />)
  search(SEARCHED)
  const results = () => document.querySelector('[aria-label="Docs search results"]')
  await settled(() => results() !== null)

  expect(shown()).toContain("Showing results for device.")
  expect([...results()!.querySelectorAll("mark")].map((mark) => mark.textContent)).toEqual(["browser"])
  await click(results()!.querySelector("button")!)
  expect(store.getState()).toMatchObject({ docsQuery: "", docsPlace: { doc: "serve", section: "devices" } })
})

test("a search nothing matches says so", async () => {
  await mount(<DocsPanel />)
  search("nothing")
  await settled(() => shown().includes(NO_SECTIONS))
})

test("signed out, the panel asks to sign in", async () => {
  await mount(<DocsPanel />, "signed-out")
  expect(shown()).toContain(SIGN_IN)
})

test("a help button opens the Docs panel at its topic's section", async () => {
  const { store, router } = await mount(<HelpButton topic="devices" label="devices" />)
  await click(button("Help with devices"))
  expect(store.getState().docsPlace).toEqual({ doc: "serve/sign-in", section: "devices" })
  expect(router.state.location.search).toMatchObject({ panel: "docs", doc: "serve/sign-in", section: "devices" })
})

test("a help button opened after a search shows its section, not the search", async () => {
  const { store, router } = await mount(
    <>
      <HelpButton topic="devices" label="devices" />
      <HelpButton address="permissions#modes" label="modes" />
      <WhileOpen />
    </>
  )
  const results = () => document.querySelector('[aria-label="Docs search results"]')
  await click(button("Help with devices"))
  await settled(() => shown().includes("Each browser you signed in."))
  search(SEARCHED)
  await settled(() => results() !== null)
  await act(async () => router.navigate({ to: "/", search: (previous) => ({ ...previous, panel: "chat" }), replace: true }))

  await click(button("Help with modes"))
  await settled(() => shown().includes("Ask, auto and plan."))
  expect(store.getState().docsQuery).toBe("")
  expect(results()).toBeNull()
})

test.each([
  ["the workspace", "/"],
  ["a server page, which stays", "/hub/devices"],
])("a help button with an address opens the Docs panel from %s", async (_, at) => {
  const { store, router } = await mount(<HelpButton address="permissions#modes" label="modes" />, "online", at)
  await click(button("Help with modes"))
  expect(store.getState().docsPlace).toEqual({ doc: "permissions", section: "modes" })
  expect(router.state.location).toMatchObject({ pathname: at, search: { panel: "docs", doc: "permissions", section: "modes" } })
})

test("the Docs panel closing beside a server page leaves its place in the link and stays closed", async () => {
  const { router } = await mount(<DocsPanel />, "online", "/hub/devices?panel=docs&doc=serve&section=devices")
  await settled(() => shown().includes("Each signed-in browser."))
  await act(async () => router.navigate({ to: ".", search: { doc: "serve", section: "devices" } }))
  await act(async () => new Promise((resolve) => setTimeout(resolve, 0)))
  expect(router.state.location).toMatchObject({ pathname: "/hub/devices", search: { doc: "serve", section: "devices" } })
  expect(router.state.location.search).not.toHaveProperty("panel")
})

test.each([
  ["a plain click on a docs link", "https://caudra.ai/docs/serve/#devices", {}, true],
  ["a click with a modifier", "https://caudra.ai/docs/serve/#devices", { ctrlKey: true }, false],
  ["a middle click", "https://caudra.ai/docs/serve/#devices", { button: 1 }, false],
  ["a plain click on another site", "https://example.com/docs/serve/", {}, false],
  ["a plain click on a relative link", "serve", {}, false],
])("%s opens in the panel: %p", (_, href, modifiers, followed) => {
  const opened: unknown[] = []
  let prevented = false
  const event = {
    button: 0,
    metaKey: false,
    ctrlKey: false,
    shiftKey: false,
    altKey: false,
    ...modifiers,
    preventDefault: () => {
      prevented = true
    },
  } as unknown as MouseEvent
  followDocsLink(event, href, (place) => opened.push(place))
  expect([opened.length === 1, prevented]).toEqual([followed, followed])
})
