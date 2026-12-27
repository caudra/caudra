import type { LoginRisk, QuotaRisk } from "@/attention/quota"
import type { AppSummary } from "@/apps/api"
import type { SessionStall } from "@/events/stream"
import type { InboxSummary } from "@/inbox/api"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { needsUser, ROLL_UP, sessionAttention, type Attention } from "@/sessions/organization"
import type { AppState } from "@/store"

const REVIEW_KINDS = ["budget", "held", "commission", "work_review", "commission_failed"] as const
export type ReviewKind = typeof REVIEW_KINDS[number]
export type Priority = "waiting" | "failure" | "risk"
export type Issue = { key: string; count: number; priority: Priority } & (
  | { kind: "review"; review: ReviewKind }
  | { kind: "session"; id: string; reason: Attention; block: string | null; inbox: boolean; stall?: SessionStall }
  | { kind: "quota"; risk: QuotaRisk }
  | { kind: "login"; login: LoginRisk }
  | { kind: "app"; name: string; health: AppSummary["health"]; reason: AppSummary["reasons"][number] | undefined }
)

type SessionState = Pick<AppState, "statuses" | "sessions" | "unseenSessions" | "info" | "known" | "inboxSummary">

export function sessionIssues(state: SessionState): Issue[] {
  const approvals = new Map(state.inboxSummary?.approvals.map(item => [item.session, item]))
  const ids = new Set([...Object.keys(state.statuses), ...Object.keys(state.sessions), ...approvals.keys()])
  const rows: Extract<Issue, {kind: "session"}>[] = []
  for (const id of ids) {
    const status = state.statuses[id]
    if (status?.offline) continue
    const approval = approvals.get(id)
    const node = nodeOf(status ?? state.known[id])
    const owner = node === SELF_NODE ? state.info?.node_id ?? node : node
    const inbox = approval !== undefined && (approval.node === owner || approval.node === node || (!status && !state.known[id]))
    const pane = status?.state
    const block = pane && typeof pane === "object" ? pane.blocked : null
    const reason = sessionAttention(state, id) ?? (inbox && !status ? "input" : null)
    if (!reason || !needsUser(reason)) continue
    rows.push({ kind: "session", id, reason, block: block ?? (inbox ? approval.block : null), inbox,
      ...(reason === "provider" && status?.stall && { stall: status.stall }),
      key: `session:${inbox ? approval.node : owner}:${id}`, count: 1, priority: reason === "failed" ? "failure" : "waiting" })
  }
  return rows.sort((a, b) => ROLL_UP.indexOf(a.reason) - ROLL_UP.indexOf(b.reason) || a.key.localeCompare(b.key))
}

export function issues(sessions: Issue[], summary: InboxSummary | null, apps: AppSummary[] | null, risks: QuotaRisk[], logins: LoginRisk[]): Issue[] {
  const result = [...sessions]
  for (const review of REVIEW_KINDS) {
    const count = summary?.[review] ?? 0
    if (count) result.push({ kind: "review", key: review, review, count, priority: review === "commission_failed" ? "failure" : "waiting" })
  }
  for (const { name, health, reasons } of apps ?? []) {
    if (health === "ok" || health === "paused" || (health === "unknown" && !reasons.length)) continue
    result.push({ kind: "app", key: `app:${name}`, name, health, reason: reasons[0], count: 1, priority: health === "limited" ? "risk" : "failure" })
  }
  for (const risk of risks) result.push({ kind: "quota", key: `quota:${risk.key}`, risk, count: 1, priority: "risk" })
  for (const login of logins) result.push({ kind: "login", key: `login:${login.key}`, login, count: 1, priority: login.ended ? "failure" : "risk" })
  return result
}
