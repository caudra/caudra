import type { StateCreator } from "zustand/vanilla"
import { integrationsClient } from "@/integrations/client"
import type { Integrations } from "@/integrations/schema"
import type { ReviewDraft } from "@/integrations/change-requests/drafts"
import type { AppState } from "@/store"
import { DEVICE_TOKEN, type Fetch, type TokenStorage } from "@/store/shell"

export interface IntegrationsState {
  integrations: Integrations | null
  integrationsError: Error | null
  integrationsClient: ReturnType<typeof integrationsClient>
  refreshIntegrations: () => Promise<void>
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
    return {
      integrations: null, integrationsError: null, integrationsClient: client, refreshIntegrations,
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
