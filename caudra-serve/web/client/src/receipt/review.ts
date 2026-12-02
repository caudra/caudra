import { branchRequests, type integrationsClient } from "@/integrations/client"
import { IntegrationError, type ChangeRequest, type Check } from "@/integrations/schema"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { SignedOut } from "@/store/shell"
import type { workbenchClient } from "@/workbench/client"
import type { GitStatus } from "@/workbench/schema"

export const RECEIPT_LABEL = "Turn receipt"
export const NOTES = {
  unknown: "Unknown",
  stale: "Stale",
  notRun: "Not run",
  reported: "Reported checks",
  checks: "Checks",
  noRemote: "No remote",
  remoteUnknown: "Remote unknown",
  branchUnknown: "Branch unknown",
  ambiguous: "Multiple pull request candidates",
  noPr: "No linked pull request",
  movedPr: "The pull request head moved",
  otherChecks: "Checks ran on a different commit",
  otherPr: "The pull request is at another commit",
  untested: "The forge did not identify the tested commit.",
  edits: "Checks do not cover uncommitted edits",
  moved: "The checkout moved. Refresh the receipt.",
  noHub: "This server does not offer code host integrations.",
  notConnected: "No code host is connected for this repository.",
  signedOut: "Sign in to the server again.",
  offline: "Could not reach the code host service.",
  retry: "Retry after",
  noLocation: "No file or line reported.",
  noLog: "No log link reported.",
  final: "Final reply",
  partial: "Partial output",
  loadingSession: "Loading session…",
  noReply: "No reply recorded.",
  files: "Files changed this turn",
  refresh: "Refresh receipt",
  loadingProjects: "Finding the session checkout…",
  unknownCheckout: "Checkout unknown",
  noCheckout: "No Git checkout listed for this session.",
  checkout: "Checkout at review",
  loadingCheckout: "Reading checkout…",
  detached: "Detached HEAD",
  noRevision: "Revision unknown",
  noUpstream: "No upstream",
  uncommitted: "Uncommitted files",
  working: "Read now from the working tree",
  none: "None",
  truncated: "More uncommitted files omitted.",
  pr: "Pull request",
  loadingPr: "Reading pull request…",
  loadingDiff: "Reading diff…",
  loadingChanges: "Reading changes…",
  noHunks: "No text hunks.",
  incomplete: "Some edits cannot be shown.",
  noChanges: "No recorded file changes.",
  missingChanges: "Some file changes are missing.",
  fix: "Draft a fix",
  askAboutChanges: "Ask about these changes",
} as const

type Forge = Pick<ReturnType<typeof integrationsClient>, "changeRequests" | "checks" | "detail">
type Git = Pick<ReturnType<typeof workbenchClient>, "refs" | "graph" | "status">

export async function readCheckout(git: Git) {
  const [refs, status] = await Promise.all([git.refs(), git.status()])
  const head = refs.current === null ? (await git.graph({ limit: 1 })).head : refs.branches.find(ref => ref.name === refs.current)?.target ?? null
  return { head, status, upstream: refs.upstream, branch: refs.current, remotes: refs.remote_names }
}

export type Checkout = Awaited<ReturnType<typeof readCheckout>>
export function dirty(status: GitStatus) {
  return status.truncated || [status.conflicts, status.staged, status.unstaged, status.untracked].some(files => files.length > 0)
}

export type Review = { request?: ChangeRequest; checks?: Check[]; note?: string; stale?: string }

function forgeFailure(error: unknown) {
  if (error instanceof SignedOut) return NOTES.signedOut
  if (error instanceof Refused && error.status === 404) return NOTES.noHub
  if (error instanceof IntegrationError) {
    const reason = error.reason === "not_connected" ? NOTES.notConnected : `${error.reason.replaceAll("_", " ")}: ${error.message}`
    return error.retry_at ? `${reason} · ${NOTES.retry} ${error.retry_at}` : reason
  }
  return error instanceof TypeError ? `${NOTES.offline} ${error.message}` : errorMessage(error)
}

export async function readReview(forge: Forge, local: Checkout): Promise<Review> {
  const { status, head, branch } = local
  if (!status.remote) return { note: local.remotes.length === 0 ? NOTES.noRemote : NOTES.remoteUnknown }
  if (!branch || status.branch !== branch) return { note: NOTES.branchUnknown }
  const repo = { host: status.remote.host, repo: status.remote.path }
  let request: ChangeRequest | undefined
  try {
    const page = await branchRequests(forge, repo, branch)
    const candidates = page.items.filter(pr => pr.head_ref === branch)
    const exact = candidates.filter(pr => pr.head_sha === head)
    const matching = exact.length ? exact : candidates
    if (page.next_cursor || matching.length > 1) return { note: NOTES.ambiguous }
    request = matching[0]
    if (!request) return { note: NOTES.noPr }
    const ref = { ...repo, number: request.number }
    const runs = await forge.checks(ref)
    const after = await forge.detail(ref)
    if (!runs.tested_sha) return { request: after, note: NOTES.untested }
    if (after.head_sha !== request.head_sha || after.head_ref !== branch) return { request: after, stale: NOTES.movedPr }
    if (runs.tested_sha !== after.head_sha) return { request: after, stale: NOTES.otherChecks }
    if (!head) return { request: after, note: NOTES.noRevision }
    const stale = head !== after.head_sha ? NOTES.otherPr : runs.items.length && dirty(status) ? NOTES.edits : undefined
    return { request: after, checks: runs.items, stale }
  } catch (error) {
    return { request, note: forgeFailure(error) }
  }
}

export function checksLabel(review: Review) {
  if (review.stale) return `${NOTES.stale} · ${review.stale}`
  if (!review.checks) return NOTES.unknown
  if (review.checks.length === 0) return review.request?.checks ? NOTES.unknown : NOTES.notRun
  return review.request?.checks ?? NOTES.reported
}

export function failedCheck(check: Check) {
  return check.conclusion === "failure" || check.conclusion === "timed_out" || check.conclusion === "action_required"
}

export function checkDraft(check: Check, revision: string) {
  return `Fix the failed check ${check.name} at ${revision}.\n${check.url ? `Log: ${check.url}` : NOTES.noLog}\n${NOTES.noLocation}${check.summary ? `\n${check.summary}` : ""}`
}
