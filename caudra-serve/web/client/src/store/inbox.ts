import type { StateCreator } from "zustand/vanilla"

import {
  inboxApi,
  InboxRefused,
  MessagingUnavailable,
  readInboxEvents,
  REVISION_CONFLICT,
  WRONG_STATE,
  type CommissionAction,
  type CommissionGuidance,
  type CommissionView,
  type Guided,
  type Decided,
  type Decision,
  type HeldReview,
  type InboxItem,
  type PausedWork,
  type Unlisted,
  type WorkAction,
} from "@/inbox/api"
import { once } from "@/lib/once"
import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

/** Refusals that mean the commission changed since the page read it. */
const STALE_COMMISSION = [REVISION_CONFLICT, WRONG_STATE]

/** The hub's inbox as far as the page read it, or `unavailable` while the hub routes no mail. */
export type InboxListing = { kind: "listed"; items: InboxItem[]; next: number | null; more: Unlisted } | { kind: "unavailable" }
/** The hub's commissions as far as the page read them, newest request first. */
export type CommissionListing = { items: CommissionView[]; next: string | null }

export interface InboxState {
  /** Once listed. */
  inboxListing: InboxListing | null
  /** What the hub last refused, beside the list it keeps. */
  inboxError: string | null
  /** Reads the first page again, dropping the pages read after it. */
  refreshInbox: () => Promise<void>
  /** Reads the page after the last one read. */
  moreInbox: () => Promise<void>
  /** Asks the machine holding the message for its review. Throws what the hub said. */
  reviewHeld: (row: number) => Promise<HeldReview>
  /** Hands the owner's decision to the machine holding the message, under
   * the review it answers. Throws what the hub said. */
  decideHeld: (row: number, review: HeldReview, decision: Decision) => Promise<Decided>
  /** Once read: the inbox lists only the commissions awaiting approval. */
  commissionListing: CommissionListing | null
  /** Reads the first page of commissions again. */
  refreshCommissions: () => Promise<void>
  moreCommissions: () => Promise<void>
  /** The owner's `action` on `commission` at the revision the page read,
   * then both lists again. Throws what the hub said. */
  decideCommission: (commission: CommissionView, action: CommissionAction, reason?: string) => Promise<CommissionView>
  /** Takes the failed or declined `commission` out of the inbox, then
   * reads it again. Throws what the hub said. */
  dismissCommission: (commission: CommissionView) => Promise<void>
  /** Each commission the page read on its own, by id, as the hub last told it. */
  commissionViews: Record<string, CommissionView>
  /** Reads commission `id` from the hub into `commissionViews`. Throws what the hub said. */
  readCommission: (id: string) => Promise<CommissionView>
  /** Reads the commissions the agent `requester` asked for into
   * `commissionViews`, newest first, answering their ids. */
  readCommissionsOf: (requester: string) => Promise<string[]>
  /** Sends the owner's guidance to the assignee of `commission` at the
   * revision the page read. A stale revision reads the commission again
   * before it throws, so the next try goes out at the current one. */
  guideCommission: (commission: CommissionView, guidance: CommissionGuidance) => Promise<Guided>
  /** The owner retries or cancels paused group work as the page read it,
   * then the inbox again. Throws what the hub said. */
  reviewWork: (work: PausedWork, action: WorkAction) => Promise<void>
  /** Reads the inbox again each time the hub says it may have changed, until
   * the returned function stops it. */
  followInbox: () => () => void
  /** Keeps commission `id` current while a card shows it: reads it now when
   * the page has no copy, then again each time the hub says something
   * changed, until the returned function stops it. */
  showCommission: (id: string) => () => void
  /** A report or outcome on commission `id` reached a chat: reads it again
   * when a card shows it. */
  heardOfCommission: (id: string) => void
}

export function createInboxSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], InboxState> {
  return (set, get) => {
    const api = inboxApi(fetch, storage)
    let listing = 0
    let commissionsRead = 0
    let reading: Promise<void> | null = null
    let again = false
    let inboxFollowers = 0
    /** How many cards show each commission. */
    const shown = new Map<string, number>()
    /** Each commission being read again, and whether another read was asked for meanwhile. */
    const rereading = new Map<string, boolean>()
    let events: AbortController | null = null
    /** The events stream failed, so cards leave it closed until none shows or the inbox opens it. */
    let eventsFailed = false

    async function refreshInbox() {
      const attempt = ++listing
      try {
        const page = await api.list()
        if (attempt === listing) set({ inboxListing: { kind: "listed", items: page.items, next: page.next, more: page.more }, inboxError: null })
      } catch (error) {
        if (attempt !== listing) return
        if (error instanceof MessagingUnavailable) set({ inboxListing: { kind: "unavailable" }, inboxError: null })
        else set({ inboxError: failureText(error, get().refresh) })
      }
    }

    async function refreshCommissions() {
      const attempt = ++commissionsRead
      try {
        const page = await api.commissions()
        if (attempt === commissionsRead) set({ commissionListing: { items: page.items, next: page.next }, inboxError: null })
      } catch (error) {
        if (attempt === commissionsRead && !(error instanceof MessagingUnavailable)) set({ inboxError: failureText(error, get().refresh) })
      }
    }

    function keep(view: CommissionView): CommissionView {
      set({ commissionViews: { ...get().commissionViews, [view.id]: view } })
      return view
    }

    /** Reads commission `id` again after a refusal that says the page's copy
     * is stale, without holding the refusal back for it. */
    function rereadAfter(id: string, error: unknown) {
      if (!(error instanceof InboxRefused) || !STALE_COMMISSION.includes(error.reason)) return
      api.commission(id).then(keep, () => undefined)
    }

    /** The inbox, and the commissions once read. */
    async function readAgain() {
      await Promise.all([refreshInbox(), get().commissionListing === null ? undefined : refreshCommissions()])
    }

    /** One read at a time, and one more after it when the hub told of a change meanwhile. */
    function changed() {
      if (reading !== null) {
        again = true
        return
      }
      reading = readAgain().finally(() => {
        reading = null
        if (again) {
          again = false
          changed()
        }
      })
    }

    /** One read of commission `id` at a time, and one more after it when asked meanwhile. */
    function reread(id: string) {
      if (rereading.has(id)) {
        rereading.set(id, true)
        return
      }
      rereading.set(id, false)
      void api
        .commission(id)
        .then(keep, () => undefined)
        .finally(() => {
          const more = rereading.get(id)
          rereading.delete(id)
          if (more && shown.has(id)) reread(id)
        })
    }

    /** The hub said something may have changed: what the inbox and the cards show. */
    function heard() {
      if (inboxFollowers > 0) changed()
      for (const id of shown.keys()) reread(id)
    }

    /** Opens the one events stream the inbox and the cards share, unless it is open. */
    function listen() {
      if (events !== null) return
      const stop = new AbortController()
      events = stop
      void (async () => {
        while (!stop.signal.aborted) {
          try {
            await readInboxEvents(fetch, storage, stop.signal, heard)
          } catch {
            break
          }
        }
        if (events !== stop) return
        events = null
        eventsFailed = true
      })()
    }

    /** Closes the events stream once neither the inbox nor a card wants it. */
    function quiet() {
      if (inboxFollowers > 0 || shown.size > 0) return
      events?.abort()
      events = null
      eventsFailed = false
    }

    return {
      inboxListing: null,
      inboxError: null,
      refreshInbox,
      moreInbox: async () => {
        const current = get().inboxListing
        if (current?.kind !== "listed" || current.next === null) return
        const attempt = listing
        try {
          const page = await api.list(current.next)
          if (attempt === listing) set({ inboxListing: { ...current, items: [...current.items, ...page.items], next: page.next }, inboxError: null })
        } catch (error) {
          if (attempt === listing) set({ inboxError: failureText(error, get().refresh) })
        }
      },
      commissionListing: null,
      refreshCommissions,
      moreCommissions: async () => {
        const current = get().commissionListing
        if (current === null || current.next === null) return
        const attempt = commissionsRead
        try {
          const page = await api.commissions(current.next)
          if (attempt === commissionsRead) set({ commissionListing: { items: [...current.items, ...page.items], next: page.next }, inboxError: null })
        } catch (error) {
          if (attempt === commissionsRead) set({ inboxError: failureText(error, get().refresh) })
        }
      },
      decideCommission: async (commission, action, reason) => {
        try {
          return keep(await api.decideCommission(commission, action, reason))
        } catch (error) {
          rereadAfter(commission.id, error)
          throw error
        } finally {
          changed()
        }
      },
      dismissCommission: async (commission) => {
        try {
          await api.dismissCommission(commission.id)
        } finally {
          changed()
        }
      },
      commissionViews: {},
      readCommission: async (id) => keep(await api.commission(id)),
      readCommissionsOf: async (requester) => {
        const page = await api.commissionsOf(requester)
        set({ commissionViews: { ...get().commissionViews, ...Object.fromEntries(page.items.map((view) => [view.id, view])) } })
        return page.items.map((view) => view.id)
      },
      guideCommission: async (commission, guidance) => {
        try {
          const guided = await api.guideCommission(commission, guidance)
          keep(guided.commission)
          return guided
        } catch (error) {
          rereadAfter(commission.id, error)
          throw error
        }
      },
      reviewWork: async (work, action) => {
        try {
          await api.reviewWork(work, action)
        } finally {
          changed()
        }
      },
      reviewHeld: (row) => api.review(row),
      decideHeld: async (row, review, decision) => {
        try {
          return await api.decide(row, review, decision)
        } finally {
          changed()
        }
      },
      followInbox: () => {
        inboxFollowers++
        listen()
        return once(() => {
          inboxFollowers--
          quiet()
        })
      },
      showCommission: (id) => {
        const cards = shown.get(id) ?? 0
        shown.set(id, cards + 1)
        if (cards === 0 && get().commissionViews[id] === undefined) reread(id)
        if (!eventsFailed) listen()
        return once(() => {
          const left = shown.get(id)! - 1
          if (left > 0) shown.set(id, left)
          else shown.delete(id)
          quiet()
        })
      },
      heardOfCommission: (id) => {
        if (shown.has(id)) reread(id)
      },
    }
  }
}
