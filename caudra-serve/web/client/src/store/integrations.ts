import type { StateCreator } from "zustand/vanilla"
import { integrationsClient } from "@/integrations/client"
import type { Connection, Integrations } from "@/integrations/schema"
import type { ReviewDraft } from "@/integrations/change-requests/drafts"
import type { AppState } from "@/store"
import { DEVICE_TOKEN, type Fetch, type TokenStorage } from "@/store/shell"

/** Where the recheck of one connection stands, while it runs or once it failed. */
export type ConnectionCheck = { state: "checking" } | { state: "failed"; error: Error }

export interface IntegrationsState {
  integrations: Integrations | null
  integrationsError: Error | null
  integrationsClient: ReturnType<typeof integrationsClient>
  refreshIntegrations: () => Promise<void>
  /** Each connection's recheck under way or failed, by id. A finished one leaves. */
  connectionChecks: Record<string, ConnectionCheck>
  /** Reads the list, then rechecks every connection in it at once, except one whose recheck still runs, and reads the
   * list again once they all answered. Each row takes its own answer as it comes. */
  recheckConnections: () => Promise<void>
  changeRequestTitles: Record<string, string>
  setChangeRequestTitle: (id: string, title: string) => void
  reviewDrafts: Record<string, ReviewDraft>
  setReviewDraft: (id: string, draft: ReviewDraft | null) => void
  issueConnection: string | null
  setIssueConnection: (id: string) => void
}

export function createIntegrationsSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], IntegrationsState> {
  return (set, get) => {
    const client = integrationsClient({ fetch, token: () => storage.getItem(DEVICE_TOKEN) })
    let pending: Promise<void> | null = null
    const refreshIntegrations = () => {
      if (pending) return pending
      pending = client.list().then(
        integrations => { set({ integrations, integrationsError: null }) },
        error => { set({ integrationsError: error instanceof Error ? error : new Error(String(error)) }) },
      ).finally(() => { pending = null })
      return pending
    }
    const checks = new Map<string, Promise<void>>()
    const setCheck = (id: string, check: ConnectionCheck | null) => set(state => {
      const connectionChecks = { ...state.connectionChecks }
      if (check) connectionChecks[id] = check
      else delete connectionChecks[id]
      return { connectionChecks }
    })
    const checked = (answer: Connection) => set(state => state.integrations ? {
      integrations: { ...state.integrations, connections: state.integrations.connections.map(held => held.id === answer.id ? answer : held) },
    } : {})
    const check = (id: string) => {
      setCheck(id, { state: "checking" })
      const running = client.probe(id).then(
        answer => { checked(answer); setCheck(id, null) },
        error => { setCheck(id, { state: "failed", error: error instanceof Error ? error : new Error(String(error)) }) },
      ).finally(() => { checks.delete(id) })
      checks.set(id, running)
      return running
    }
    const recheckConnections = async () => {
      await refreshIntegrations()
      const started = (get().integrations?.connections ?? []).filter(connection => !checks.has(connection.id)).map(connection => check(connection.id))
      if (started.length === 0) return
      await Promise.all(started)
      await refreshIntegrations()
    }
    return {
      integrations: null, integrationsError: null, integrationsClient: client, refreshIntegrations,
      connectionChecks: {}, recheckConnections,
      changeRequestTitles: {},
      reviewDrafts: {},
      issueConnection: null,
      setIssueConnection: issueConnection => set({ issueConnection }),
      setReviewDraft: (id, draft) => set(state => {
        const reviewDrafts = { ...state.reviewDrafts }
        if (draft) reviewDrafts[id] = draft
        else delete reviewDrafts[id]
        return { reviewDrafts }
      }),
      setChangeRequestTitle: (id, title) => {
        if (get().changeRequestTitles[id] !== title) set(state => ({ changeRequestTitles: { ...state.changeRequestTitles, [id]: title } }))
      },
    }
  }
}
