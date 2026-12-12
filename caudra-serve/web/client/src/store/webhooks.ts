import type { StateCreator } from "zustand/vanilla"

import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"
import { mailTokensApi, MessagingUnavailable, type CreatedMailToken, type MailToken, type NewMailToken, type TokenChange } from "@/webhooks/api"

/** The hub's webhook tokens, or `unavailable` while it routes no mail. */
export type WebhookListing = { kind: "listed"; tokens: MailToken[] } | { kind: "unavailable" }

/** Whether the hub has webhooks to manage: it routes mail, and listed its tokens. */
export function webhooksOn(state: Pick<WebhooksState, "webhookListing">): boolean {
  return state.webhookListing?.kind === "listed"
}

export interface WebhooksState {
  /** Once listed. */
  webhookListing: WebhookListing | null
  /** What the hub last refused, beside the list it keeps. */
  webhooksError: string | null
  refreshWebhooks: () => Promise<void>
  /** Creates a token and answers its secret to the caller alone: the store
   * never holds it. Throws what the hub said. */
  createWebhook: (token: NewMailToken) => Promise<CreatedMailToken>
  /** Throws what the hub said. */
  changeWebhook: (id: string, change: TokenChange) => Promise<void>
  /** Refuses the token's requests from then on. */
  revokeWebhook: (id: string) => Promise<void>
}

export function createWebhooksSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], WebhooksState> {
  return (set, get) => {
    const api = mailTokensApi(fetch, storage)
    let listing = 0

    async function refreshWebhooks() {
      const attempt = ++listing
      try {
        const tokens = await api.list()
        if (attempt === listing) set({ webhookListing: { kind: "listed", tokens }, webhooksError: null })
      } catch (error) {
        if (attempt !== listing) return
        if (error instanceof MessagingUnavailable) set({ webhookListing: { kind: "unavailable" }, webhooksError: null })
        else set({ webhooksError: failureText(error, get().refresh) })
      }
    }

    return {
      webhookListing: null,
      webhooksError: null,
      refreshWebhooks,
      createWebhook: async (token) => {
        const created = await api.create(token)
        await refreshWebhooks()
        return created
      },
      changeWebhook: async (id, change) => {
        await api.change(id, change)
        await refreshWebhooks()
      },
      revokeWebhook: async (id) => {
        try {
          await api.revoke(id)
        } catch (error) {
          set({ webhooksError: failureText(error, get().refresh) })
          return
        }
        await refreshWebhooks()
      },
    }
  }
}
