import type { StateCreator } from "zustand/vanilla"

import {
  inboxApi,
  InboxRefused,
  MessagingUnavailable,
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
  type InboxSummary,
  type ItemKind,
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
/** How far the summary can be trusted: not read yet, current, the last one read before a failure, or not served by
 * the hub. */
export type InboxSummaryState = "checking" | "ready" | "stale" | "unavailable"
/** The general inbox, or one kind's own queue. */
type ListKey = ItemKind | null

export interface InboxState {
  /** Once listed. */
  inboxListing: InboxListing | null
  /** What the hub last refused, beside the list it keeps. */
  inboxError: string | null
  /** Reads the first page again, dropping the pages read after it. */
  refreshInbox: () => Promise<void>
  /** Reads the page after the last one read. */
  moreInbox: () => Promise<void>
  /** Each kind's own queue as far as the page read it, which the hub pages apart from the rest. */
  inboxQueues: Partial<Record<ItemKind, InboxListing>>
  /** Reads the first page of `kind`'s queue again. */
  refreshInboxQueue: (kind: ItemKind) => Promise<void>
  /** Reads the page of `kind`'s queue after the last one read. */
  moreInboxQueue: (kind: ItemKind) => Promise<void>
  /** How many items of each kind the owner acts on wait in all, once read; null until then, while the hub serves no
   * summary, and once cleared. */
  inboxSummary: InboxSummary | null
  inboxSummaryState: InboxSummaryState
  /** Keeps `inboxSummary` current until the returned function stops it: reads it now, as the hub says the inbox
   * changed, after each decision, and as a session starts or stops waiting. */
  followInboxSummary: () => () => void
  /** Forgets the summary, dropping any read still on its way. */
  clearInboxSummary: () => void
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
  /** The owner lets the work of `space` wait until its budget starts over,
   * then the inbox again. Throws what the hub said. */
  putOffBudget: (space: string) => Promise<void>
  /** Reads the inbox, or only `kind`'s queue, again each time the hub says it may have changed, until the returned
   * function stops it. */
  followInbox: (kind?: ItemKind) => () => void
  /** Keeps commission `id` current while a card shows it: reads it now when
   * the page has no copy, then again each time the hub says something
   * changed, until the returned function stops it. */
  showCommission: (id: string) => () => void
  /** A report or outcome on commission `id` reached a chat: reads it again
   * when a card shows it. */
  heardOfCommission: (id: string) => void
  /** The events stream told the inbox's `version`: reads what is followed again when it moved. */
  hearInbox: (version: number) => void
}

/** Adds `by` to `key`'s count in `counts`, dropping the key at zero. */
function tally<K>(counts: Map<K, number>, key: K, by: 1 | -1) {
  const next = (counts.get(key) ?? 0) + by
  if (next > 0) counts.set(key, next)
  else counts.delete(key)
}

/** The sessions that wait for their owner now, as one key that changes when they do. */
export function blockedSessions(state: Pick<AppState, "statuses">): string {
  return Object.values(state.statuses)
    .filter((status) => typeof status.state === "object" && status.state !== null)
    .map((status) => status.session)
    .sort()
    .join(" ")
}

export function createInboxSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], InboxState> {
  return (set, get, store) => {
    const api = inboxApi(fetch, storage)
    /** The latest first-page read of each list, so an answer that lands after a newer one is dropped. */
    const listReads = new Map<ListKey, number>()
    let commissionsRead = 0
    let reading: Promise<void> | null = null
    let again = false
    let inboxFollowers = 0
    /** How many views follow each kind's queue. */
    const queueFollowers = new Map<ItemKind, number>()
    /** How many cards show each commission. */
    const shown = new Map<string, number>()
    /** Each commission being read again, and whether another read was asked for meanwhile. */
    const rereading = new Map<string, boolean>()
    /** The inbox version the events stream last told. */
    let inboxVersion: number | null = null
    let summaryFollowers = 0
    /** Counts clears, so a summary read before one is dropped. */
    let summaryEpoch = 0
    let summaryRead: AbortController | null = null
    let summaryAgain = false
    /** Stops reading the summary as sessions start or stop waiting. */
    let stopBlocked: (() => void) | null = null

    function listingOf(key: ListKey): InboxListing | null {
      return key === null ? get().inboxListing : (get().inboxQueues[key] ?? null)
    }

    function keepListing(key: ListKey, listing: InboxListing) {
      set(key === null ? { inboxListing: listing, inboxError: null } : { inboxQueues: { ...get().inboxQueues, [key]: listing }, inboxError: null })
    }

    async function readList(key: ListKey) {
      const attempt = (listReads.get(key) ?? 0) + 1
      listReads.set(key, attempt)
      try {
        const page = await api.list(undefined, key ?? undefined)
        if (attempt === listReads.get(key)) keepListing(key, { kind: "listed", items: page.items, next: page.next, more: page.more })
      } catch (error) {
        if (attempt !== listReads.get(key)) return
        if (error instanceof MessagingUnavailable) keepListing(key, { kind: "unavailable" })
        else set({ inboxError: failureText(error, get().refresh) })
      }
    }

    async function readMore(key: ListKey) {
      const current = listingOf(key)
      if (current?.kind !== "listed" || current.next === null) return
      const attempt = listReads.get(key)
      try {
        const page = await api.list(current.next, key ?? undefined)
        if (attempt === listReads.get(key)) keepListing(key, { ...current, items: [...current.items, ...page.items], next: page.next })
      } catch (error) {
        if (attempt === listReads.get(key)) set({ inboxError: failureText(error, get().refresh) })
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

    /** The inbox, the queues followed, and the commissions once read. */
    async function readAgain() {
      await Promise.all([readList(null), ...[...queueFollowers.keys()].map(readList), get().commissionListing === null ? undefined : refreshCommissions()])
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

    /** One summary read at a time, and one more after it when asked meanwhile. */
    function readSummary() {
      if (summaryRead !== null) {
        summaryAgain = true
        return
      }
      const epoch = summaryEpoch
      const read = new AbortController()
      summaryRead = read
      void api
        .summary(read.signal)
        .then(
          (summary) => {
            if (epoch === summaryEpoch) set({ inboxSummary: summary, inboxSummaryState: "ready" })
          },
          (error) => {
            if (epoch !== summaryEpoch) return
            if (error instanceof MessagingUnavailable) set({ inboxSummary: null, inboxSummaryState: "unavailable" })
            else set({ inboxSummaryState: "stale" })
          },
        )
        .finally(() => {
          if (summaryRead !== read) return
          summaryRead = null
          if (!summaryAgain) return
          summaryAgain = false
          if (summaryFollowers > 0) readSummary()
        })
    }

    /** A decision may have changed what waits: the lists, and the summary while followed. */
    function decided() {
      changed()
      if (summaryFollowers > 0) readSummary()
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

    /** The hub said something may have changed: what the inbox, its queues, the summary and the cards show. */
    function heard() {
      if (inboxFollowers > 0 || queueFollowers.size > 0) changed()
      if (summaryFollowers > 0) readSummary()
      for (const id of shown.keys()) reread(id)
    }

    return {
      inboxListing: null,
      inboxError: null,
      refreshInbox: () => readList(null),
      moreInbox: () => readMore(null),
      inboxQueues: {},
      refreshInboxQueue: readList,
      moreInboxQueue: readMore,
      inboxSummary: null,
      inboxSummaryState: "checking",
      followInboxSummary: () => {
        summaryFollowers++
        if (summaryFollowers === 1) {
          readSummary()
          let blocked = blockedSessions(get())
          stopBlocked = store.subscribe((state, previous) => {
            if (state.statuses === previous.statuses) return
            const now = blockedSessions(state)
            if (now === blocked) return
            blocked = now
            readSummary()
          })
        }
        return once(() => {
          summaryFollowers--
          if (summaryFollowers > 0) return
          stopBlocked?.()
          stopBlocked = null
        })
      },
      clearInboxSummary: () => {
        summaryEpoch++
        summaryRead?.abort()
        summaryRead = null
        summaryAgain = false
        set({ inboxSummary: null, inboxSummaryState: "checking" })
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
          decided()
        }
      },
      dismissCommission: async (commission) => {
        try {
          await api.dismissCommission(commission.id)
        } finally {
          decided()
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
          decided()
        }
      },
      putOffBudget: async (space) => {
        try {
          await api.putOffBudget(space)
        } finally {
          decided()
        }
      },
      reviewHeld: (row) => api.review(row),
      decideHeld: async (row, review, decision) => {
        try {
          return await api.decide(row, review, decision)
        } finally {
          decided()
        }
      },
      followInbox: (kind) => {
        if (kind === undefined) inboxFollowers++
        else tally(queueFollowers, kind, 1)
        return once(() => {
          if (kind === undefined) inboxFollowers--
          else tally(queueFollowers, kind, -1)
        })
      },
      showCommission: (id) => {
        const first = !shown.has(id)
        tally(shown, id, 1)
        if (first && get().commissionViews[id] === undefined) reread(id)
        return once(() => tally(shown, id, -1))
      },
      heardOfCommission: (id) => {
        if (shown.has(id)) reread(id)
      },
      hearInbox: (version) => {
        if (version === inboxVersion) return
        inboxVersion = version
        heard()
      },
    }
  }
}
