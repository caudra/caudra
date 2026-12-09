import { afterEach, expect, test } from "bun:test"
import { RouterContextProvider, createMemoryHistory } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ProvidersPage } from "#web/providers/providers-page"
import { appRouter } from "#web/router"
import { useProviders, type ProviderManager } from "@/headless/use-providers"
import { nodePrefix } from "@/lib/node"
import type { Provider } from "@/providers/api"
import { P } from "@/providers/text"
import { capabilitiesPath } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"

const NODE = testNodeId("gpu")
const PATH = `${nodePrefix(NODE)}/manage/providers`
const entries = (["custom", "builtin", "hub_defined"] as const).map((kind): Provider => ({
  kind, slug: kind, display_name: kind, toml: `[${kind}]\n`, api_key: "unset", saved_credentials: true, references: [], problems: [], written: kind === "custom", hub: kind === "hub_defined" ? "home" : null,
  definition: { display_name: kind, protocol: "openai", base_url: "https://example.com/v1", api_key_env: null, default_model: null, discover_models: false, models: [], purposes: {}, model_defaults: null },
}))
const schema = { provider: [{ name: "display_name", type: "string", default: "", description: "Name", choices: [], secret: false, applies_to: "both", min: null, max: null }], purposes: [], model: [], model_entry: [] }
let root: Root
globalThis.IS_REACT_ACT_ENVIRONMENT = true
afterEach(() => { act(() => root.unmount()); document.body.replaceChildren() })

async function mount(ui: ReactNode, write?: (path: string, init?: RequestInit) => Response) {
  const store = createAppStore({
    fetch: async (url, init) => {
      const path = String(url)
      if (init?.method && init.method !== "GET") return write!(path, init)
      if (path === capabilitiesPath(NODE)) return Response.json({ version: 1, operations: ["providers.read", "providers.write"] })
      if (path === PATH) return Response.json({ providers: entries, revision: "first" })
      if (path === `${PATH}/schema`) return Response.json(schema)
      throw new Error(path)
    },
    storage: { getItem: () => null, setItem: () => {}, removeItem: () => {} }, openSocket: () => new Promise(() => {}), route: { read: () => null, write: () => {} }, schedule: queueMicrotask, newPromptId: () => crypto.randomUUID(), setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/nodes/${NODE}/providers`] }))
  await router.load()
  root = createRoot(document.body.appendChild(document.createElement("div")))
  await act(async () => root.render(<RouterContextProvider router={router}><StoreContext.Provider value={store}>{ui}</StoreContext.Provider></RouterContextProvider>))
}
const button = (parent: ParentNode, label: string) => [...parent.querySelectorAll("button")].find((b) => b.textContent === label)!
const click = (el: HTMLElement) => act(async () => el.click())
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]')!
const row = (kind: string) => document.querySelector(`[data-provider="${kind}"]`)!
const openEditor = async (kind: string) => {
  await act(async () => { button(row(kind), kind === "hub_defined" ? P.view : P.edit).click(); await import("#web/providers/provider-editor") })
}

test("groups by source and opens the hub definition without write actions", async () => {
  await mount(<ProvidersPage node={NODE} />)
  for (const entry of entries) expect(row(entry.kind).closest("section")?.getAttribute("aria-label")).toBe(P[entry.kind])
  await openEditor("hub_defined")
  expect(dialog().textContent).toContain("Defined by home")
  expect(dialog().querySelector("fieldset")?.disabled).toBe(true)
  expect(button(dialog(), P.save)).toBeUndefined()
})

test("a refused deletion names the holders and leaves the provider in the list", async () => {
  await mount(<ProvidersPage node={NODE} />, () => Response.json({ error: "Still lent", kind: "lent", nodes: ["lab", "gpu"] }, { status: 409 }))
  await click(button(row("custom"), P.delete))
  await click(button(dialog(), P.delete))
  expect(dialog().querySelector('[role="alert"]')?.textContent).toContain("lab, gpu")
  await click(button(dialog(), P.cancel))
  expect(row("custom")).not.toBeNull()
})

test("switching to TOML asks before dropping unsaved form edits", async () => {
  await mount(<ProvidersPage node={NODE} />)
  await openEditor("custom")
  const input = dialog().querySelector("input")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "New name")
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  const switchTab = () => act(async () => { button(dialog(), P.toml).dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })) })
  await switchTab()
  expect(document.body.textContent).toContain(P.discardDetail)
  await click(button(document, P.cancel))
  expect(input.value).toBe("New name")
  await switchTab()
  await act(async () => { button(document, P.confirmDiscard).click(); await import("#web/composer/paste-editor-body") })
  expect(document.querySelector(".cm-content")?.textContent).toContain("[custom]")
})

test("the hook sequences form, TOML and delete against each reply's revision and blocks writes after 412 until reload", async () => {
  let manager!: ProviderManager
  function Probe() { manager = useProviders(NODE); return null }
  const sent: string[] = []
  await mount(<Probe />, (path, init) => {
    sent.push(`${init?.method} ${path} ${new Headers(init?.headers).get("If-Match")}`)
    if (sent.length === 2) return Response.json({ kind: "stale", error: "changed" }, { status: 412 })
    return Response.json({ revision: String(sent.length), created: false, credentials_deleted: 0 })
  })
  await act(async () => { await manager.save("custom", {}) })
  await act(async () => { await manager.saveToml("custom", "[custom]") })
  expect(manager.stale).toBe(true)
  await act(async () => { expect(await manager.remove("custom", false)).toBe(false); await manager.reload() })
  await act(async () => { await manager.saveToml("custom", "[custom]") })
  await act(async () => { await manager.remove("custom", true) })
  expect(sent).toEqual([`PUT ${PATH}/custom "first"`, `PUT ${PATH}/custom/toml "1"`, `PUT ${PATH}/custom/toml "first"`, `DELETE ${PATH}/custom "3"`])
  expect(manager.data?.revision).toBe("4")
})
