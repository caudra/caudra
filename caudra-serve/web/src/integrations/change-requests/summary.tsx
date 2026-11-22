import { CheckCircleIcon, CircleDashedIcon, CircleDotIcon, GitMergeIcon, GitPullRequestClosedIcon, GitPullRequestDraftIcon, GitPullRequestIcon, MessageSquareWarningIcon, ThumbsUpIcon, UserRoundSearchIcon, XCircleIcon, type LucideIcon } from "lucide-react"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import type { ChangeRequest } from "@/integrations/schema"

type Pill = { tone: PillTone; icon: LucideIcon; label: string }

const STATES: Record<ChangeRequest["state"], Pill> = {
  open: { tone: "ok", icon: GitPullRequestIcon, label: "Open" },
  closed: { tone: "error", icon: GitPullRequestClosedIcon, label: "Closed" },
  merged: { tone: "busy", icon: GitMergeIcon, label: "Merged" },
}
const DRAFT: Pill = { tone: "muted", icon: GitPullRequestDraftIcon, label: "Draft" }
const CHECKS: Record<NonNullable<ChangeRequest["checks"]>, Pill> = {
  success: { tone: "ok", icon: CheckCircleIcon, label: "Checks passing" },
  failure: { tone: "error", icon: XCircleIcon, label: "Checks failing" },
  pending: { tone: "busy", icon: CircleDashedIcon, label: "Checks pending" },
  neutral: { tone: "muted", icon: CircleDotIcon, label: "Checks neutral" },
}
const REVIEWS: Record<NonNullable<ChangeRequest["review_decision"]>, Pill> = {
  approved: { tone: "ok", icon: ThumbsUpIcon, label: "Approved" },
  changes_requested: { tone: "warn", icon: MessageSquareWarningIcon, label: "Changes requested" },
  review_required: { tone: "muted", icon: UserRoundSearchIcon, label: "Review required" },
}

export function stateIcon(request: Pick<ChangeRequest, "state" | "draft">): LucideIcon {
  return request.state === "open" && request.draft ? DRAFT.icon : STATES[request.state].icon
}

/** A request's state, draft, checks and review as pills. A list leaves out `Open`, which most of its rows are. */
export function RequestPills({ request, open = true }: { request: Pick<ChangeRequest, "state" | "draft" | "checks" | "review_decision">; open?: boolean }) {
  const pills = [
    ...(open || request.state !== "open" ? [STATES[request.state]] : []),
    ...(request.draft && request.state === "open" ? [DRAFT] : []),
    ...(request.checks ? [CHECKS[request.checks]] : []),
    ...(request.review_decision ? [REVIEWS[request.review_decision]] : []),
  ]
  return <>{pills.map(pill => <StatusPill key={pill.label} size="sm" {...pill} />)}</>
}
