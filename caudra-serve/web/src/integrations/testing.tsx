import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { ShellContext } from "@/components/shell"
import { TooltipProvider } from "@/components/ui/tooltip"
import { randomId } from "@/lib/random-id"
import { appRouter } from "@/router"
import { createAppStore, StoreContext } from "@/store"
import type { Fetch } from "@/store/shell"
import type { ChangeRequest, ChangeRequestDetail, Connection, Descriptor } from "./schema"

export const HOST = "forge.example.test"
export const REPO = "team/project"
export const TIME = "2026-11-10T12:00:00Z"
export const LATER = "2026-11-11T12:00:00Z"
export const DESCRIPTOR: Descriptor = {
  id: "forge", name: "Forge", default_host: HOST, host_label: "Host", host_placeholder: HOST, sources: ["token", "cli"],
  fields: [{ id: "token", label: "Access token", secret: true, placeholder: "Token" }, { id: "login", label: "Login", secret: false, placeholder: "Account" }],
  token_url: `https://${HOST}/tokens`,
  capabilities: { change_requests: true, create_change_requests: true, review: true, issues: false, merge_methods: ["merge", "squash"], resolve_threads: true, drafts: true, change_request_noun: "pull request" },
}
export const CONNECTION: Connection = { id: "connection", integration: DESCRIPTOR.id, host: HOST, source: "token", account: { login: "alex", name: null, url: null }, status: "connected", detail: null }
export const REQUEST: ChangeRequest = {
  number: 12, title: "Fix reconnect", url: `https://${HOST}/${REPO}/pull/12`, state: "open", draft: false, author: CONNECTION.account,
  head_ref: "fix-reconnect", head_sha: "abc123", base_ref: "main", created_at: TIME, updated_at: LATER, comments: 0, checks: "success", review_decision: "approved", additions: 4, deletions: 2, changed_files: 1,
}
export const DETAIL: ChangeRequestDetail = { ...REQUEST, body: "A reconnect fix.", mergeable: "clean", permissions: { comment: true, review: true, merge: true, resolve: true, close: true }, comments_list: [], reviews: [] }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
export function cleanup() {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
}

export async function mount(node: ReactNode, fetch: Fetch, openIntegrations = () => {}) {
  const store = createAppStore({
    fetch, storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}), route: { read: () => null, write: () => {} },
    schedule: flush => queueMicrotask(flush), newPromptId: randomId, setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}><StoreContext.Provider value={store}>
      <ShellContext.Provider value={{ openPalette: () => {}, newSession: () => {}, openHelp: () => {}, openDevices: () => {}, openNodes: () => {}, openIntegrations, openIssues: () => {} }}>
        <TooltipProvider>{node}</TooltipProvider>
      </ShellContext.Provider>
    </StoreContext.Provider></RouterContextProvider>,
  ))
  return { store, container, router }
}

export const button = (label: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent?.includes(label))!
export const click = (element: HTMLElement) => act(async () => { element.click() })
