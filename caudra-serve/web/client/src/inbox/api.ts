import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import { DEVICE_TOKEN, type Fetch, type TokenStorage } from "@/store/shell"

export const INBOX_PATH = "/api/inbox"
export const INBOX_EVENTS_PATH = "/api/inbox/events"
export const INBOX_SUMMARY_PATH = "/api/inbox/summary"
export const INBOX_EVENT = "inbox"
export const COMMISSIONS_PATH = "/api/commissions"
/** A hub may lack an inbox or fail to start its mail router. */
const MESSAGING_UNAVAILABLE_STATUSES = [404, 503]
const MAIL_UNAVAILABLE = "mail_unavailable"
export const ITEM_NOT_FOUND = "inbox_item_not_found"
export const STALE_REVIEW = "stale_review"
const HOLDER_UNREACHABLE = "holder_unreachable"
const DECISION_REFUSED = "decision_refused"
const COMMISSION_NOT_FOUND = "commission_not_found"
export const REVISION_CONFLICT = "revision_conflict"
export const WRONG_STATE = "wrong_state"
const REASON_REQUIRED = "reason_required"
const TEXT_REQUIRED = "text_required"
const TOO_LARGE = "too_large"
export const CHANGED_TEXT = "The commission changed since you read it. Look at it again before you decide."
export const STALE_TEXT = "The message changed since you opened it. Review it again."
export const GONE_TEXT = "The message is no longer held. Someone may have decided it already."
export const UNREACHABLE_TEXT = "The machine holding the message is not linked to the hub. Try again once it is."
export const WORK_CHANGED_TEXT = "The work changed since you read it. Look at it again."
export const WORK_GONE_TEXT = "The hub no longer has this work."
const REASONS: Record<string, string> = {
  [ITEM_NOT_FOUND]: GONE_TEXT,
  [STALE_REVIEW]: STALE_TEXT,
  [HOLDER_UNREACHABLE]: UNREACHABLE_TEXT,
  [DECISION_REFUSED]: "The recipient's inbound policy refused the decision.",
  [MAIL_UNAVAILABLE]: "The hub could not read its message queue.",
  [COMMISSION_NOT_FOUND]: "The hub no longer has this commission.",
  [REVISION_CONFLICT]: CHANGED_TEXT,
  [WRONG_STATE]: "The commission moved on, so this no longer applies to it.",
  [REASON_REQUIRED]: "Give a reason.",
  [TEXT_REQUIRED]: "Write the guidance first.",
  [TOO_LARGE]: "Guidance takes at most 4 KiB.",
}
/** What a refusal of a review of paused work means, where it differs from mail. */
const WORK_REASONS: Record<string, string> = {
  ...REASONS,
  [ITEM_NOT_FOUND]: WORK_GONE_TEXT,
  [STALE_REVIEW]: WORK_CHANGED_TEXT,
}
const EVENT_FIELD = "event:"
const DATA_FIELD = "data:"
const EVENT_END = /\r?\n\r?\n/

const millis = z.number().int().nonnegative()

export const itemKindSchema = z.enum(["held", "queue_problem", "expired", "dead_lettered", "approval", "commission", "commission_failed", "work_review"])

const senderSchema = z.object({
  sender_name: z.string(),
  sender_handle: z.string().nullable(),
  sender_machine: z.object({ id: z.string(), label: z.string() }).nullable(),
  external: z.boolean(),
  webhook: z.boolean(),
  text: z.string(),
  thread_topic: z.string().optional(),
})

export const commissionStateSchema = z.enum(["requested", "accepted", "in_progress", "completed", "failed", "declined", "cancelled"])

/** Where the commission's latest attempt runs: the session that claimed it, on which node. */
const commissionLiveSchema = z.object({
  session: z.string(),
  node: z.string(),
  attempt: z.number().int().positive(),
  claimed_ms: millis,
  finished_ms: millis.optional(),
})

/** A report the assignee sent, or guidance it was sent. */
const commissionNoteSchema = z.object({
  seq: z.number().int().nonnegative(),
  kind: z.enum(["progress", "question", "blocked", "guidance"]),
  author: z.string().nullable(),
  body: z.string(),
  interrupt: z.boolean().optional(),
  created_ms: millis,
})

/** The node the browser reaches the attempt's session on: `self`, or a linked node's id. */
const watchPlaceSchema = z.object({ node: z.string(), machine: z.string().optional() })

const commissionSchema = z.object({
  id: z.string(),
  requester: z.string(),
  assignee: z.string(),
  state: commissionStateSchema,
  approval: z.enum(["none", "pending", "approved", "rejected"]),
  deadline_ms: millis.nullable(),
  result: z.string().nullable(),
  reason: z.string().nullable(),
  progress: z.string().nullable(),
  revision: z.number().int().positive(),
  created_ms: millis,
  updated_ms: millis,
  text: z.string().nullable(),
  requester_alias: z.string().nullable(),
  assignee_alias: z.string().nullable(),
  live: commissionLiveSchema.optional(),
  notes: z.array(commissionNoteSchema).default([]),
  watch: watchPlaceSchema.optional(),
})

const guidedSchema = z.object({ commission: commissionSchema, note: commissionNoteSchema, downgraded: z.boolean().default(false) })

const commissionListSchema = z.object({
  items: z.array(commissionSchema),
  next: z.string().nullable(),
})

/** A consumer group's work paused for the owner to retry or cancel. */
const pausedWorkSchema = z.object({
  group: z.string(),
  name: z.string(),
  revision: z.number().int().nonnegative(),
})

const itemSchema = z.object({
  kind: itemKindSchema,
  row: z.number().int().nullable(),
  agent: z.string().nullable(),
  alias: z.string().nullable(),
  sender: senderSchema.nullable(),
  reason: z.string().nullable(),
  created_ms: millis,
  expires_ms: millis.nullable(),
  finished_ms: millis.nullable(),
  attempts: z.number().int().nonnegative(),
  session: z.string().nullable(),
  node: z.string().nullable(),
  block: z.enum(["permission", "question", "auth", "plan", "secret"]).nullable(),
  commission: commissionSchema.nullable(),
  work: pausedWorkSchema.nullable(),
})

/** How many items of each kind the list stops at a cap wait beyond it. */
const unlistedSchema = z.object({
  commission: z.number().int().nonnegative(),
  commission_failed: z.number().int().nonnegative(),
  work_review: z.number().int().nonnegative(),
})

const listSchema = z.object({
  items: z.array(itemSchema),
  next: z.number().int().nullable(),
  more: unlistedSchema.default({ commission: 0, commission_failed: 0, work_review: 0 }),
})

const tally = z.number().int().nonnegative()

/** How many of each kind the owner acts on wait in all, and the approvals Inbox can open, by node and session. */
const summarySchema = z.object({
  held: tally,
  commission: tally,
  commission_failed: tally,
  work_review: tally,
  approvals: z.array(z.object({ node: z.string(), session: z.string(), block: z.string() })),
})

const screeningKindSchema = z.enum(["not_screened", "would_flag", "flagged", "incomplete"])

/** What content screening on the holding machine made of the message, for its owner. */
const screeningSchema = z.object({
  kind: screeningKindSchema,
  details: z.array(z.string()).default([]),
})

/** Matches the labels the terminal shows. */
export const SCREENING_LABELS: Record<ScreeningKind, string> = {
  not_screened: "not screened",
  would_flag: "screening would flag",
  flagged: "flagged by screening",
  incomplete: "screening incomplete",
}

const reviewSchema = z.object({
  revision: z.string(),
  token: z.number().int().nonnegative(),
  text: z.string(),
  summary: z.object({
    sender_name: z.string(),
    sender_machine: z.string().optional(),
    external: z.boolean(),
    ingress_token: z.string().optional(),
    reason: z.string(),
    screening: screeningSchema.optional(),
  }),
})

const decidedSchema = z.object({ result: z.enum(["queued", "rejected"]) })
const workReviewedSchema = z.object({ state: z.string() })

export type ItemKind = z.infer<typeof itemKindSchema>
export type InboxSender = z.infer<typeof senderSchema>
export type InboxItem = z.infer<typeof itemSchema>
export type InboxPage = z.infer<typeof listSchema>
export type Unlisted = z.infer<typeof unlistedSchema>
export type InboxSummary = z.infer<typeof summarySchema>
export type HeldReview = z.infer<typeof reviewSchema>
export type ScreeningKind = z.infer<typeof screeningKindSchema>
export type Decision = "approve" | "reject"
export type Decided = z.infer<typeof decidedSchema>["result"]
export type CommissionState = z.infer<typeof commissionStateSchema>
export type CommissionView = z.infer<typeof commissionSchema>
export type CommissionPage = z.infer<typeof commissionListSchema>
export type CommissionNote = z.infer<typeof commissionNoteSchema>
export type CommissionLive = z.infer<typeof commissionLiveSchema>
export type WatchPlace = z.infer<typeof watchPlaceSchema>
export type Guided = z.infer<typeof guidedSchema>
/** The owner's guidance for a commission's assignee, sent at the revision the page read. */
export interface CommissionGuidance {
  text: string
  interrupt: boolean
}
/** What the owner does with a commission; a rejection and a cancel say why. */
export type CommissionAction = "approve" | "reject" | "cancel"
export type PausedWork = z.infer<typeof pausedWorkSchema>
/** What the owner does with paused work: hand it to the group again, or give up on it. */
export type WorkAction = "retry" | "cancel"

export class MessagingUnavailable extends Error {}

/** A refusal the hub explained, keeping its reason. */
export class InboxRefused extends Error {
  readonly reason: string

  constructor(reason: string, message: string) {
    super(message)
    this.reason = reason
  }
}

export interface InboxApi {
  /** The page before `before`, of only `kind` when it names one. */
  list: (before?: number, kind?: ItemKind) => Promise<InboxPage>
  summary: (signal?: AbortSignal) => Promise<InboxSummary>
  review: (row: number) => Promise<HeldReview>
  decide: (row: number, review: Pick<HeldReview, "token" | "revision">, decision: Decision) => Promise<Decided>
  commissions: (before?: string) => Promise<CommissionPage>
  /** One commission, with its latest notes. */
  commission: (id: string) => Promise<CommissionView>
  /** The commissions the agent `requester`, an id or messaging name, asked for. */
  commissionsOf: (requester: string) => Promise<CommissionPage>
  guideCommission: (commission: Pick<CommissionView, "id" | "revision">, guidance: CommissionGuidance) => Promise<Guided>
  decideCommission: (commission: Pick<CommissionView, "id" | "revision">, action: CommissionAction, reason?: string) => Promise<CommissionView>
  /** Takes a failed or declined commission out of the inbox. */
  dismissCommission: (id: string) => Promise<void>
  reviewWork: (work: PausedWork, action: WorkAction) => Promise<void>
}

export function itemPath(row: number, action: "review" | "decision"): string {
  return `${INBOX_PATH}/${row}/${action}`
}

export function commissionPath(id: string, action?: CommissionAction | "guide" | "dismiss"): string {
  const path = `${COMMISSIONS_PATH}/${encodeURIComponent(id)}`
  return action === undefined ? path : `${path}/${action}`
}

export function workPath(name: string): string {
  return `${INBOX_PATH}/work/${encodeURIComponent(name)}`
}

const reasonSchema = z.object({ reason: z.string(), detail: z.string().optional() })

function explained(refused: Refused, reasons: Record<string, string>): Error {
  let said: z.infer<typeof reasonSchema> | undefined
  try {
    said = reasonSchema.safeParse(JSON.parse(refused.message)).data
  } catch {
    return refused
  }
  if (said === undefined) return refused
  if (said.detail !== undefined) return new InboxRefused(said.reason, said.detail)
  return Object.hasOwn(reasons, said.reason) ? new InboxRefused(said.reason, reasons[said.reason]) : refused
}

/** The hub's inbox, as the signed-in browser. Listing throws `MessagingUnavailable`
 * when the hub cannot serve the inbox. */
export function inboxApi(fetch: Fetch, storage: TokenStorage): InboxApi {
  const signed = signedIn(fetch, storage)
  async function send(path: string, init?: RequestInit, listing = false, reasons = REASONS): Promise<Response> {
    try {
      return await signed(path, init)
    } catch (error) {
      if (!(error instanceof Refused)) throw error
      if (listing && MESSAGING_UNAVAILABLE_STATUSES.includes(error.status)) throw new MessagingUnavailable(error.message)
      throw explained(error, reasons)
    }
  }
  return {
    list: async (before, kind) => {
      const query = new URLSearchParams()
      if (before !== undefined) query.set("before", String(before))
      if (kind !== undefined) query.set("kinds", kind)
      const search = query.toString()
      return listSchema.parse(await (await send(search === "" ? INBOX_PATH : `${INBOX_PATH}?${search}`, undefined, true)).json())
    },
    summary: async (signal) => summarySchema.parse(await (await send(INBOX_SUMMARY_PATH, { signal }, true)).json()),
    review: async (row) => reviewSchema.parse(await (await send(itemPath(row, "review"))).json()),
    decide: async (row, review, decision) => {
      const body = JSON.stringify({ decision, token: review.token, revision: review.revision })
      const response = await send(itemPath(row, "decision"), { method: "POST", headers: { "Content-Type": "application/json" }, body })
      return decidedSchema.parse(await response.json()).result
    },
    commissions: async (before) => {
      const query = before === undefined ? "" : `?before=${before}`
      return commissionListSchema.parse(await (await send(`${COMMISSIONS_PATH}${query}`, undefined, true)).json())
    },
    commission: async (id) => commissionSchema.parse(await (await send(commissionPath(id))).json()),
    commissionsOf: async (requester) =>
      commissionListSchema.parse(await (await send(`${COMMISSIONS_PATH}?requester=${encodeURIComponent(requester)}`, undefined, true)).json()),
    guideCommission: async (commission, { text, interrupt }) => {
      const body = JSON.stringify({ text, revision: commission.revision, ...(interrupt ? { interrupt } : {}) })
      const response = await send(commissionPath(commission.id, "guide"), { method: "POST", headers: { "Content-Type": "application/json" }, body })
      return guidedSchema.parse(await response.json())
    },
    decideCommission: async (commission, action, reason) => {
      const body = JSON.stringify({ revision: commission.revision, ...(reason === undefined ? {} : { reason }) })
      const response = await send(commissionPath(commission.id, action), { method: "POST", headers: { "Content-Type": "application/json" }, body })
      return commissionSchema.parse(await response.json())
    },
    dismissCommission: async (id) => {
      await send(commissionPath(id, "dismiss"), { method: "POST" })
    },
    reviewWork: async (work, action) => {
      const body = JSON.stringify({ action, revision: work.revision })
      workReviewedSchema.parse(await (await send(workPath(work.name), { method: "POST", headers: { "Content-Type": "application/json" }, body }, false, WORK_REASONS)).json())
    },
  }
}

/** How many `inbox` events `text` holds, and what is left of one still arriving. */
export function inboxEvents(text: string): { count: number; rest: string } {
  const blocks = text.split(EVENT_END)
  const rest = blocks.pop() ?? ""
  const count = blocks.filter((block) => {
    const lines = block.split(/\r?\n/)
    return lines.some((line) => line.startsWith(EVENT_FIELD) && line.slice(EVENT_FIELD.length).trim() === INBOX_EVENT) && lines.some((line) => line.startsWith(DATA_FIELD))
  }).length
  return { count, rest }
}

/** Reads `GET /api/inbox/events` until it ends or `signal` aborts, calling
 * `onChange` each time the inbox may have changed, the first time as it opens. */
export async function readInboxEvents(fetch: Fetch, storage: TokenStorage, signal: AbortSignal, onChange: () => void): Promise<void> {
  const token = storage.getItem(DEVICE_TOKEN)
  const response = await fetch(INBOX_EVENTS_PATH, { headers: token ? { Authorization: `Bearer ${token}` } : {}, signal })
  if (!response.ok || response.body === null) throw new Refused((await response.text()) || response.statusText, response.status)
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader()
  signal.addEventListener("abort", () => void reader.cancel(signal.reason).catch(() => undefined), { once: true })
  let pending = ""
  for (;;) {
    const { done, value } = await reader.read()
    if (done) return
    const { count, rest } = inboxEvents(pending + value)
    pending = rest
    if (count > 0) onChange()
  }
}
