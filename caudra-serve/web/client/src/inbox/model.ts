import type { CommissionAction, CommissionState, CommissionView, Decision, InboxItem, InboxSender, InboxSummary, ItemKind, WorkAction } from "@/inbox/api"
import type { Period } from "@/spaces/refusal"

/** The kinds the inbox shows, in its order, each under its heading. */
export const SECTIONS: { kind: ItemKind; title: string }[] = [
  { kind: "approval", title: "Waiting for you" },
  { kind: "budget", title: "Spent budgets" },
  { kind: "commission", title: "Commissions to approve" },
  { kind: "commission_failed", title: "Failed commissions" },
  { kind: "work_review", title: "Paused group work" },
  { kind: "held", title: "Held for review" },
  { kind: "queue_problem", title: "Not delivered yet" },
  { kind: "expired", title: "Expired" },
  { kind: "dead_lettered", title: "Undeliverable" },
]

/** The kinds the owner acts on, which the hub's summary counts in full, in the inbox's order. */
export const ACTION_KINDS = ["approval", "budget", "commission", "commission_failed", "work_review", "held"] as const satisfies readonly ItemKind[]
export type ActionKind = (typeof ACTION_KINDS)[number]

export const NO_COMMISSIONS = "No agent has commissioned another yet."
export const EMPTY_INBOX = "Nothing waits on you."
export const NO_PAUSED_WORK = "No group work waits for you."
export const MESSAGING_UNAVAILABLE = "The inbox is unavailable on this hub."
export const COMMISSION_DISMISSED = "Dismissed."
export const HELD_DECIDED: Record<Decision, string> = { approve: "Approved.", reject: "Rejected." }
export const COMMISSION_DECIDED: Record<CommissionAction, string> = {
  approve: "Approved. The assignee still decides whether to accept it.",
  reject: "Rejected. Its requester is told why.",
  cancel: "Cancelled. Its requester is told why.",
}
export const WORK_REVIEWED: Record<WorkAction, string> = {
  retry: "Retried. A member of the group takes it next.",
  cancel: "Cancelled.",
}
export const RAISE_BUDGET = "Raise the budget"
/** The answer that lets the work wait, by the period of the budget. */
export const PUT_OFF: Record<Period, string> = { day: "Continue tomorrow", week: "Continue next week", month: "Continue next month" }
export const BUDGET_PUT_OFF = "The work waits until the budget starts over."
export const WEBHOOK_LABEL = "Webhook"
export const SCRIPT_LABEL = "Script"
const BLOCKS: Record<NonNullable<InboxItem["block"]>, string> = {
  permission: "Waits for a permission",
  question: "Waits for an answer",
  auth: "Waits for a sign-in",
  plan: "Waits for a plan review",
  secret: "Waits for a secret",
  provider: "Waits for its model provider",
}
const BLOCKED = "Waits for you"
export const STATE_LABELS: Record<CommissionState, string> = {
  requested: "Requested",
  accepted: "Accepted",
  in_progress: "In progress",
  completed: "Completed",
  failed: "Failed",
  declined: "Declined",
  cancelled: "Cancelled",
}
const FINISHED: CommissionState[] = ["completed", "failed", "declined", "cancelled"]
const GUIDED: CommissionState[] = ["accepted", "in_progress"]
const REMOTE = "Remote"
export const UNTRUSTED = "untrusted agent output"
const UNNAMED = "an agent without a name"
const NO_AGENT = "no agent"

/** Who sent the mail, as in "deploy-bot (@deployer)". */
export function senderName(sender: InboxSender): string {
  return sender.sender_handle ? `${sender.sender_name} (@${sender.sender_handle})` : sender.sender_name
}

/** The thread a held reply belongs to, as in "Reply in a ci.failures thread". */
export function threadContext(sender: Pick<InboxSender, "thread_topic">): string | null {
  return sender.thread_topic === undefined ? null : `Reply in a ${sender.thread_topic} thread`
}

/** What kind of sender a script or webhook was, which no session sent. */
export function senderKind(sender: InboxSender): string | null {
  if (sender.webhook) return WEBHOOK_LABEL
  return sender.external ? SCRIPT_LABEL : null
}

/** The agent the mail waits for, by the name it answers to when it has one,
 * the consumer group whose work paused, or the space whose budget is spent. */
export function recipient(item: Pick<InboxItem, "alias" | "agent" | "work" | "budget">): string {
  if (item.work) return `Group ${item.work.group}`
  if (item.budget) return item.budget.name
  return item.alias ? `@${item.alias}` : (item.agent ?? NO_AGENT)
}

/** Why the item waits: the hub's reason, or what an approval waits for. */
export function why(item: Pick<InboxItem, "kind" | "reason" | "block">): string | null {
  if (item.kind === "approval") return item.block ? BLOCKS[item.block] : BLOCKED
  return item.reason
}

/** Who asked whom, as in "@planner → @builder". */
export function parties(commission: CommissionView): string {
  const named = (alias: string | null) => (alias ? `@${alias}` : UNNAMED)
  return `${named(commission.requester_alias)} → ${named(commission.assignee_alias)}`
}

/** Whether the request waits for the owner's approval, which approves or rejects it. */
export function awaitsApproval(commission: Pick<CommissionView, "state" | "approval">): boolean {
  return commission.state === "requested" && commission.approval === "pending"
}

/** Whether the owner may still cancel it. */
export function cancellable(commission: Pick<CommissionView, "state">): boolean {
  return !FINISHED.includes(commission.state)
}

/** Whether the assignee takes guidance: only while it accepted the work or works on it. */
export function guidable(commission: Pick<CommissionView, "state">): boolean {
  return GUIDED.includes(commission.state)
}

/** Whether a machine ever started on it, so a live view has a session to show. */
export function watchable(commission: { live?: object }): boolean {
  return commission.live !== undefined
}

/** The latest word on the work: why it ended, its result, the newest note, or its progress. */
export function latestNote(commission: Pick<CommissionView, "reason" | "result" | "progress"> & { notes: readonly { body: string }[] }): string | null {
  return commission.reason ?? commission.result ?? commission.notes.at(-1)?.body ?? commission.progress
}

/** Who does the work and where, as in "@builder on studio". */
export function assigneeOn(commission: Pick<CommissionView, "assignee_alias">, machine: string | null): string {
  const assignee = commission.assignee_alias ? `@${commission.assignee_alias}` : UNNAMED
  return machine === null ? assignee : `${assignee} on ${machine}`
}

/** The live view's fixed title, which says whose output it is and that it is untrusted. */
export function remoteTitle(commission: Pick<CommissionView, "id" | "assignee_alias">, machine: string | null): string {
  return [REMOTE, assigneeOn(commission, machine), commission.id, UNTRUSTED].join(" · ")
}

/** `items` by section, leaving out the empty ones, each with how many of
 * its kind wait beyond the list by `more`, as in "3 more". */
export function sections(items: InboxItem[], more: Partial<Record<ItemKind, number>> = {}): { kind: ItemKind; title: string; items: InboxItem[]; unlisted: string | null }[] {
  return SECTIONS.map((section) => {
    const count = more[section.kind] ?? 0
    return { ...section, items: items.filter((item) => item.kind === section.kind), unlisted: count > 0 ? `${count} more` : null }
  }).filter((section) => section.items.length > 0)
}

/** How many items of `kind` wait in all, as the hub's summary counts them. */
export function summaryCount(summary: InboxSummary, kind: ActionKind): number {
  return kind === "approval" ? summary.approvals.length : summary[kind]
}

/** Whether the owner acts on items of `kind`, so the hub's summary counts them. */
export function isActionKind(kind: ItemKind): kind is ActionKind {
  return (ACTION_KINDS as readonly ItemKind[]).includes(kind)
}

/** The identity of an item across lists. */
export function itemKey(item: Pick<InboxItem, "kind" | "row" | "agent" | "session" | "commission" | "work" | "budget">): string {
  if (item.commission) return `${item.kind}:${item.commission.id}`
  if (item.work) return `${item.kind}:${item.work.name}`
  if (item.budget) return `${item.kind}:${item.budget.space}`
  return item.row === null ? `${item.kind}:${item.agent}:${item.session ?? ""}` : `${item.kind}:${item.row}`
}
